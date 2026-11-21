//! 服务守护（规范 045）：stack 管的服务被外部关掉（记录还在、进程没了）时自动起回来，我们自己停的不起。
//!
//! 这里是判定、它的配置和存盘；接进代理在 `server.rs`。判定不读文件、不交任务，只看喂给它的样本和时刻：
//! [`Watchdog::observe`] 说这一轮该做什么，调用方做完用 [`Watchdog::started`]、[`Watchdog::not_submitted`]、
//! [`Watchdog::finished`] 回话。时刻都由调用方给，测试不用真等。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use deploy_dash_proto as proto;
use proto::{ReasonCode, SvcName, SvcState};
use serde::{Deserialize, Serialize};

use crate::state::dependencies;

/// 面板上留最近几次自动重启（也存盘）。
pub const RECENT_MAX: usize = 20;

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

/// 判定看的一个服务，取自快照里的服务状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SvcView {
    pub svc: SvcName,
    pub enabled: bool,
    pub state: SvcState,
    pub reason: ReasonCode,
    /// 没有进程是 0。
    pub pid: u32,
}

impl SvcView {
    /// 记录还在、进程没了（规范 F3），只有这种守护才管。面板和命令行停服务会删记录，那是 `stopped`。
    pub fn gone(&self) -> bool {
        self.enabled && self.state == SvcState::Bad && self.reason == ReasonCode::NotRunning
    }
}

/// 一份样本：一份快照里判定要看的东西。
#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub services: Vec<SvcView>,
    /// 这个站点还没结束的任务，谁交的都算。
    pub active_job: Option<u64>,
}

/// 现在：算间隔用单调时钟，记录里写墙上时间。
#[derive(Clone, Debug)]
pub struct Now {
    pub mono: Instant,
    pub wall: String,
}

/// 这一轮要做的事。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// 交一个「启动单个服务」任务；交上了回 [`Watchdog::started`]，没交成回 [`Watchdog::not_submitted`]。
    Restart { svc: SvcName, pid: Option<u32>, why: String },
    /// 它依赖的服务停着（人停的），不起它，提醒一次（规范 US-8）。
    Remind { svc: SvcName, why: String },
    /// 窗口里的次数到顶了，从现在起暂停：要存盘、发警告。
    Pause { svc: SvcName, why: String },
}

/// 一个服务在守护眼里的状态（规范附录 B）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// 没事，或者不归守护管。
    #[default]
    Idle,
    /// 看到进程不在，还没连续够次数。
    Suspect,
    /// 要起，在等：依赖、别的任务、退避，或者正在交任务。
    Waiting,
    /// 它依赖的服务停着，不起。
    Blocked,
    /// 守护交的任务在起它。
    Restarting,
    /// 窗口里次数到顶，等人处理。
    Paused,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Suspect => "suspect",
            Phase::Waiting => "waiting",
            Phase::Blocked => "blocked",
            Phase::Restarting => "restarting",
            Phase::Paused => "paused",
        }
    }
}

/// 一次自动重启的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// 任务还没结束。
    #[default]
    Running,
    Ok,
    Failed,
    /// 不知道：代理中途重启过，或者是新版本写的取值。
    #[serde(other)]
    Unknown,
}

/// 一次自动重启（规范附录 A 的 `last`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub at: String,
    pub service: SvcName,
    /// 被关掉的那个进程号；守护没见过它有进程就是空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub job_id: u64,
    #[serde(default)]
    pub result: Outcome,
    #[serde(default)]
    pub result_text: String,
}

/// 暂停：从什么时候、为什么。存盘，代理重启以后还是暂停（规范 Q7）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub since: String,
    pub why: String,
}

/// 一个服务在面板上的样子（规范附录 A 的 `services[]`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvcStatus {
    pub service: SvcName,
    pub phase: Phase,
    /// 为什么是这个状态，给人看；没什么好说的是空。
    pub reason: String,
    pub restarts_in_window: u32,
    pub paused: Option<Paused>,
    pub last: Option<Record>,
}

/// 一个站点的守护在面板上的样子。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub enabled: bool,
    pub services: Vec<SvcStatus>,
    pub recent: Vec<Record>,
}

/// 一个服务的账。
#[derive(Clone, Debug, Default)]
struct Book {
    phase: Phase,
    why: String,
    /// 连续几份样本是「进程不在」。
    seen: u32,
    /// 上次看到它有进程时的进程号（计划 P7）。
    last_pid: Option<u32>,
    /// 窗口里每次交任务的时刻（计划 P5：按交的算，不管成没成）。
    starts: VecDeque<Instant>,
    /// 守护交的上一个任务结束的时刻，退避从这里算。
    last_end: Option<Instant>,
    /// 上一次没起来：退避一到就再交，不用重新连续看几次（计划 P4）。
    retry: bool,
    /// 这一回被挡住的提醒已经发过。
    reminded: bool,
    paused: Option<Paused>,
}

impl Book {
    fn set(&mut self, phase: Phase, why: impl Into<String>) {
        self.phase = phase;
        self.why = why.into();
    }

    fn prune(&mut self, now: Instant, window: Duration) {
        while self.starts.front().is_some_and(|t| now.saturating_duration_since(*t) >= window) {
            self.starts.pop_front();
        }
    }
}

/// 一个站点的守护。
#[derive(Debug)]
pub struct Watchdog {
    cfg: WatchdogConfig,
    enabled: bool,
    books: [Book; 4],
    /// 发了 `Restart`、调用方还没回话的服务。
    submitting: Option<SvcName>,
    /// 守护交的、还没结束的任务。
    pending: Option<(SvcName, u64)>,
    recent: VecDeque<Record>,
    /// 要存盘的东西变了（开关、暂停、记录）。
    dirty: bool,
}

impl Watchdog {
    pub fn new(cfg: WatchdogConfig) -> Self {
        Watchdog {
            enabled: cfg.enabled,
            books: Default::default(),
            submitting: None,
            pending: None,
            recent: VecDeque::new(),
            dirty: false,
            cfg,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// 看一份样本，说这一轮要做什么。一轮最多一个 `Restart`，按起的顺序先起前面的。
    pub fn observe(&mut self, sample: &Sample, now: &Now) -> Vec<Action> {
        for v in &sample.services {
            if let Some(i) = v.svc.index().filter(|_| v.pid != 0) {
                self.books[i].last_pid = Some(v.pid);
            }
        }
        let mut out = Vec::new();
        if !self.enabled {
            self.calm();
            return out;
        }
        let mut chose = self.submitting.is_some();
        for (i, svc) in SvcName::ALL.into_iter().enumerate() {
            let view = sample.services.iter().find(|s| s.svc == svc);
            let gone = view.is_some_and(SvcView::gone);
            let ok = view.is_some_and(|v| v.state == SvcState::Ok);
            let ours = self.pending.filter(|p| p.0 == svc).map(|p| p.1);
            let b = &mut self.books[i];
            if !gone {
                b.seen = 0;
                b.retry = false;
                b.reminded = false;
                if ok && b.paused.take().is_some() {
                    b.starts.clear();
                    self.dirty = true;
                }
                match (ours, b.paused.as_ref().map(|p| p.why.clone())) {
                    (Some(id), _) => b.set(Phase::Restarting, format!("任务 #{id} 在起它")),
                    (None, Some(why)) => b.set(Phase::Paused, why),
                    (None, None) => b.set(Phase::Idle, ""),
                }
                continue;
            }
            if let Some(id) = ours {
                b.set(Phase::Restarting, format!("任务 #{id} 在起它"));
                continue;
            }
            if self.submitting == Some(svc) {
                b.set(Phase::Waiting, "正在交启动任务");
                continue;
            }
            if let Some(why) = b.paused.as_ref().map(|p| p.why.clone()) {
                b.set(Phase::Paused, why);
                continue;
            }
            b.seen = b.seen.saturating_add(1);
            if b.seen < self.cfg.confirm_samples && !b.retry {
                b.set(Phase::Suspect, format!("进程不在（连续第 {} 次）", b.seen));
                continue;
            }
            match gate(svc, &sample.services) {
                Gate::Clear => b.reminded = false,
                Gate::Wait(why) => {
                    b.reminded = false;
                    b.set(Phase::Waiting, why);
                    continue;
                }
                Gate::Blocked(dep) => {
                    let why = format!("{}停着，不自动重启{}", dep.title(), svc.title());
                    if !b.reminded {
                        b.reminded = true;
                        out.push(Action::Remind { svc, why: why.clone() });
                    }
                    b.set(Phase::Blocked, why);
                    continue;
                }
            }
            if let Some(id) = sample.active_job {
                b.set(Phase::Waiting, format!("任务 #{id} 在跑，等它结束"));
                continue;
            }
            if chose {
                b.set(Phase::Waiting, "一次只起一个，先起前面的");
                continue;
            }
            b.prune(now.mono, self.cfg.window);
            if b.starts.len() >= self.cfg.max_restarts as usize {
                let why = format!("{} 分钟里自动重启了 {} 次还是不行", self.cfg.window.as_secs() / 60, b.starts.len());
                b.paused = Some(Paused { since: now.wall.clone(), why: why.clone() });
                b.set(Phase::Paused, why.clone());
                self.dirty = true;
                out.push(Action::Pause { svc, why });
                continue;
            }
            if let Some(end) = b.last_end {
                let ready = end + self.cfg.backoff_for(b.starts.len());
                if now.mono < ready {
                    let left = (ready - now.mono).as_secs_f64().ceil() as u64;
                    b.set(Phase::Waiting, format!("退避：还要等 {left} 秒"));
                    continue;
                }
            }
            chose = true;
            self.submitting = Some(svc);
            b.set(Phase::Waiting, "正在交启动任务");
            let pid = b.last_pid;
            let why = match pid {
                Some(p) => format!("进程 {p} 不在了"),
                None => "进程不在了".to_string(),
            };
            out.push(Action::Restart { svc, pid, why });
        }
        out
    }

    /// `Restart` 的任务交上了。
    pub fn started(&mut self, svc: SvcName, job_id: u64, pid: Option<u32>, now: &Now) {
        let Some(i) = svc.index() else { return };
        if self.submitting == Some(svc) {
            self.submitting = None;
        }
        self.pending = Some((svc, job_id));
        let b = &mut self.books[i];
        b.starts.push_back(now.mono);
        b.set(Phase::Restarting, format!("任务 #{job_id} 在起它"));
        self.push_record(Record { at: now.wall.clone(), service: svc, pid, job_id, result: Outcome::Running, result_text: String::new() });
    }

    /// `Restart` 没交成（锁被占着、别的任务先进去了）：这一轮不算交过，下一份样本再试，不重新数。
    pub fn not_submitted(&mut self, svc: SvcName, why: &str) {
        if self.submitting == Some(svc) {
            self.submitting = None;
        }
        if let Some(i) = svc.index() {
            self.books[i].set(Phase::Waiting, why);
        }
    }

    /// 一个任务结束了。是守护交的就记下结果，返回它起的是哪个服务；不是返回 `None`。
    pub fn finished(&mut self, job_id: u64, ok: bool, text: &str, now: &Now) -> Option<SvcName> {
        let (svc, id) = self.pending?;
        if id != job_id {
            return None;
        }
        self.pending = None;
        let b = &mut self.books[svc.index()?];
        b.last_end = Some(now.mono);
        b.seen = 0;
        b.retry = !ok;
        if ok {
            b.set(Phase::Idle, "");
        } else {
            b.set(Phase::Waiting, format!("上次没起来：{text}"));
        }
        if let Some(r) = self.recent.iter_mut().rev().find(|r| r.job_id == job_id) {
            r.result = if ok { Outcome::Ok } else { Outcome::Failed };
            r.result_text = text.to_string();
        }
        self.dirty = true;
        Some(svc)
    }

    /// 面板上点开关。关了再开把暂停都清掉（规范 Q5）。
    pub fn set_enabled(&mut self, on: bool) {
        if on && !self.enabled {
            for b in &mut self.books {
                b.paused = None;
                b.starts.clear();
            }
        }
        self.enabled = on;
        self.dirty = true;
        if !on {
            self.calm();
        }
    }

    /// 面板上按「恢复」：清掉暂停和窗口里的次数，从头数。原来没暂停返回 false。
    pub fn resume(&mut self, svc: SvcName) -> bool {
        let Some(i) = svc.index() else { return false };
        let b = &mut self.books[i];
        if b.paused.take().is_none() {
            return false;
        }
        b.starts.clear();
        b.seen = 0;
        b.retry = false;
        b.set(Phase::Idle, "");
        self.dirty = true;
        true
    }

    /// 面板上看的样子。`now` 用来数窗口里的次数。
    pub fn view(&self, now: Instant) -> View {
        let services = SvcName::ALL
            .into_iter()
            .zip(&self.books)
            .map(|(svc, b)| SvcStatus {
                service: svc,
                phase: b.phase,
                reason: b.why.clone(),
                restarts_in_window: b.starts.iter().filter(|t| now.saturating_duration_since(**t) < self.cfg.window).count() as u32,
                paused: b.paused.clone(),
                last: self.recent.iter().rev().find(|r| r.service == svc).cloned(),
            })
            .collect();
        View { enabled: self.enabled, services, recent: self.recent.iter().cloned().collect() }
    }

    /// 要存盘的东西变过没有（问一次清一次）。
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// 开关关着：都回 `idle`，次数从头数。
    fn calm(&mut self) {
        for b in &mut self.books {
            b.seen = 0;
            b.retry = false;
            b.reminded = false;
            b.set(Phase::Idle, "");
        }
    }

    fn push_record(&mut self, r: Record) {
        self.recent.push_back(r);
        while self.recent.len() > RECENT_MAX {
            self.recent.pop_front();
        }
        self.dirty = true;
    }
}

enum Gate {
    Clear,
    Wait(String),
    Blocked(SvcName),
}

/// 它依赖的服务好了没有（计划 P6）：没启用、停用（远端库）、正常的算好了；也是进程不在的先起它；
/// 停着的是人停的，不起；别的（在起、在等、检查不过）等它。
fn gate(svc: SvcName, all: &[SvcView]) -> Gate {
    for &dep in dependencies(svc) {
        let Some(d) = all.iter().find(|s| s.svc == dep) else { continue };
        if !d.enabled || matches!(d.state, SvcState::Ok | SvcState::Disabled) {
            continue;
        }
        if d.gone() {
            return Gate::Wait(format!("先起{}", dep.title()));
        }
        if d.state == SvcState::Stopped {
            return Gate::Blocked(dep);
        }
        return Gate::Wait(format!("等{}好", dep.title()));
    }
    Gate::Clear
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Clock(Instant);

    impl Clock {
        fn at(&self, secs: u64) -> Now {
            Now { mono: self.0 + Duration::from_secs(secs), wall: format!("t+{secs}") }
        }
    }

    fn clock() -> Clock {
        Clock(Instant::now())
    }

    /// 四个服务都好，进程号 101–104。
    fn healthy() -> Vec<SvcView> {
        SvcName::ALL.into_iter().zip(101u32..).map(|(svc, pid)| SvcView { svc, enabled: true, state: SvcState::Ok, reason: ReasonCode::None, pid }).collect()
    }

    fn with(mut all: Vec<SvcView>, svc: SvcName, state: SvcState, reason: ReasonCode) -> Vec<SvcView> {
        for v in all.iter_mut().filter(|v| v.svc == svc) {
            v.state = state;
            v.reason = reason;
            if state != SvcState::Ok {
                v.pid = 0;
            }
        }
        all
    }

    fn gone(all: Vec<SvcView>, svc: SvcName) -> Vec<SvcView> {
        with(all, svc, SvcState::Bad, ReasonCode::NotRunning)
    }

    fn sample(services: Vec<SvcView>) -> Sample {
        Sample { services, active_job: None }
    }

    fn wd() -> Watchdog {
        Watchdog::new(WatchdogConfig::default())
    }

    /// 确认 1 次、窗口里最多 1 次、不退避：省得一个用例喂几十份样本。
    fn quick() -> WatchdogConfig {
        WatchdogConfig { confirm_samples: 1, max_restarts: 1, backoff: vec![Duration::ZERO], ..WatchdogConfig::default() }
    }

    fn phase(w: &Watchdog, svc: SvcName, at: &Now) -> Phase {
        w.view(at.mono).services[svc.index().unwrap()].phase
    }

    fn reason(w: &Watchdog, svc: SvcName, at: &Now) -> String {
        w.view(at.mono).services[svc.index().unwrap()].reason.clone()
    }

    fn restarts(actions: &[Action]) -> Vec<SvcName> {
        actions
            .iter()
            .filter_map(|a| match a {
                Action::Restart { svc, .. } => Some(*svc),
                _ => None,
            })
            .collect()
    }

    /// 起一次没起来，再要起就暂停（用 `quick` 的配置）。
    fn drive_into_pause(w: &mut Watchdog, svc: SvcName, s: &Sample, c: &Clock) {
        assert_eq!(restarts(&w.observe(s, &c.at(0))), vec![svc]);
        w.started(svc, 1, None, &c.at(0));
        w.finished(1, false, "退出码 1", &c.at(1));
        let acts = w.observe(s, &c.at(2));
        assert!(matches!(acts.as_slice(), [Action::Pause { .. }]), "{acts:?}");
    }

    #[test]
    fn acts_after_three_samples_in_a_row_and_a_good_sample_starts_the_count_over() {
        let c = clock();
        let mut w = wd();
        assert!(w.observe(&sample(healthy()), &c.at(0)).is_empty());
        let down = sample(gone(healthy(), SvcName::RsServer));
        assert!(w.observe(&down, &c.at(2)).is_empty());
        assert!(w.observe(&down, &c.at(4)).is_empty());
        assert_eq!(phase(&w, SvcName::RsServer, &c.at(4)), Phase::Suspect);
        assert!(w.observe(&sample(healthy()), &c.at(6)).is_empty(), "中间好了一次：从头数");
        assert_eq!(phase(&w, SvcName::RsServer, &c.at(6)), Phase::Idle);
        assert!(w.observe(&down, &c.at(8)).is_empty());
        assert!(w.observe(&down, &c.at(10)).is_empty());
        let acts = w.observe(&down, &c.at(12));
        assert_eq!(acts, vec![Action::Restart { svc: SvcName::RsServer, pid: Some(103), why: "进程 103 不在了".into() }]);
        assert_eq!(phase(&w, SvcName::RsServer, &c.at(12)), Phase::Waiting, "交上以前算在等");
        assert_eq!((Phase::Suspect.as_str(), Phase::Restarting.as_str(), Phase::Paused.as_str()), ("suspect", "restarting", "paused"));
    }

    #[test]
    fn stopped_disabled_and_other_bad_states_are_left_alone() {
        let c = clock();
        let cases = [
            (SvcState::Stopped, ReasonCode::None),
            (SvcState::Disabled, ReasonCode::None),
            (SvcState::Bad, ReasonCode::HealthFailed),
            (SvcState::Bad, ReasonCode::PortTaken),
            (SvcState::Bad, ReasonCode::DbDisconnected),
            (SvcState::Bad, ReasonCode::Unreadable),
            (SvcState::Waiting, ReasonCode::WaitingStorageVersion),
            (SvcState::Unknown, ReasonCode::Unknown),
        ];
        for (state, code) in cases {
            let mut w = wd();
            let s = sample(with(healthy(), SvcName::Frontend, state, code));
            for t in 0..6 {
                assert!(w.observe(&s, &c.at(t * 2)).is_empty(), "{state:?} {code:?}");
            }
            assert_eq!(phase(&w, SvcName::Frontend, &c.at(12)), Phase::Idle, "{state:?} {code:?}");
        }
        let mut w = wd();
        let mut s = sample(gone(healthy(), SvcName::Frontend));
        s.services[3].enabled = false;
        for t in 0..6 {
            assert!(w.observe(&s, &c.at(t * 2)).is_empty(), "没启用的服务不管");
        }
    }

    #[test]
    fn waits_while_any_job_runs_and_shows_restarting_while_its_own_job_runs() {
        let c = clock();
        let mut w = wd();
        let mut down = sample(gone(healthy(), SvcName::RsServer));
        down.active_job = Some(7);
        for t in 0..5 {
            assert!(w.observe(&down, &c.at(t * 2)).is_empty());
        }
        assert_eq!((phase(&w, SvcName::RsServer, &c.at(8)), reason(&w, SvcName::RsServer, &c.at(8)).as_str()), (Phase::Waiting, "任务 #7 在跑，等它结束"));
        down.active_job = None;
        assert_eq!(restarts(&w.observe(&down, &c.at(10))), vec![SvcName::RsServer], "任务一结束就起");
        w.started(SvcName::RsServer, 8, Some(103), &c.at(10));
        down.active_job = Some(8);
        for t in 6..10 {
            assert!(w.observe(&down, &c.at(t * 2)).is_empty());
        }
        assert_eq!(phase(&w, SvcName::RsServer, &c.at(18)), Phase::Restarting);
    }

    #[test]
    fn a_restart_that_could_not_be_submitted_is_tried_again_on_the_next_sample() {
        let c = clock();
        let mut w = wd();
        let down = sample(gone(healthy(), SvcName::Backend));
        w.observe(&down, &c.at(0));
        w.observe(&down, &c.at(2));
        assert_eq!(restarts(&w.observe(&down, &c.at(4))), vec![SvcName::Backend]);
        assert!(w.observe(&down, &c.at(5)).is_empty(), "还没回话：不重复交");
        w.not_submitted(SvcName::Backend, "命令行在起停（stack.lock 占着）");
        assert_eq!(reason(&w, SvcName::Backend, &c.at(5)), "命令行在起停（stack.lock 占着）");
        assert_eq!(restarts(&w.observe(&down, &c.at(6))), vec![SvcName::Backend], "下一份样本就再交，不重新数");
    }

    #[test]
    fn nothing_happens_while_switched_off() {
        let c = clock();
        let mut w = Watchdog::new(WatchdogConfig { enabled: false, ..WatchdogConfig::default() });
        let down = sample(gone(healthy(), SvcName::Frontend));
        for t in 0..10 {
            assert!(w.observe(&down, &c.at(t * 2)).is_empty());
        }
        assert!(w.view(c.at(20).mono).services.iter().all(|s| s.phase == Phase::Idle));
        w.set_enabled(true);
        for t in 10..12 {
            assert!(w.observe(&down, &c.at(t * 2)).is_empty(), "打开以后从头数");
        }
        assert_eq!(restarts(&w.observe(&down, &c.at(24))), vec![SvcName::Frontend]);
    }

    #[test]
    fn one_restart_per_round_earlier_services_first() {
        let c = clock();
        let mut w = wd();
        let down = sample(gone(gone(healthy(), SvcName::RsServer), SvcName::Frontend));
        w.observe(&down, &c.at(0));
        w.observe(&down, &c.at(2));
        assert_eq!(restarts(&w.observe(&down, &c.at(4))), vec![SvcName::RsServer]);
        assert_eq!(phase(&w, SvcName::Frontend, &c.at(4)), Phase::Waiting);
        w.started(SvcName::RsServer, 1, Some(103), &c.at(4));
        let mut running = down.clone();
        running.active_job = Some(1);
        assert!(w.observe(&running, &c.at(6)).is_empty());
        assert_eq!(w.finished(1, true, "已起好", &c.at(8)), Some(SvcName::RsServer));
        let rs_back = sample(gone(healthy(), SvcName::Frontend));
        assert_eq!(restarts(&w.observe(&rs_back, &c.at(10))), vec![SvcName::Frontend]);
    }

    #[test]
    fn backs_off_zero_thirty_and_one_twenty_seconds_then_pauses_on_the_fourth_need() {
        let c = clock();
        let mut w = wd();
        let down = sample(gone(healthy(), SvcName::RsServer));
        let (mut submitted, mut paused_at, mut open, mut job) = (Vec::new(), None, None, 0);
        for t in (0..=400).step_by(2) {
            let now = c.at(t);
            if let Some(j) = open.take() {
                w.finished(j, false, "退出码 1", &now);
            }
            for a in w.observe(&down, &now) {
                match a {
                    Action::Restart { svc, pid, .. } => {
                        job += 1;
                        submitted.push(t);
                        w.started(svc, job, pid, &now);
                        open = Some(job);
                    }
                    Action::Pause { .. } => paused_at = Some(t),
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(submitted, vec![4, 36, 158], "第一次连续看到 3 次就交；之后离上一次结束（6、38 秒）正好 30、120 秒");
        assert_eq!(paused_at, Some(160), "第 4 次该交时暂停");
        let v = w.view(c.at(400).mono);
        let rs = &v.services[2];
        assert_eq!((rs.phase, rs.restarts_in_window), (Phase::Paused, 3));
        assert_eq!(rs.paused.as_ref().map(|p| (p.since.as_str(), p.why.as_str())), Some(("t+160", "10 分钟里自动重启了 3 次还是不行")));
        let last = rs.last.clone().unwrap();
        assert_eq!((last.job_id, last.result, last.result_text.as_str()), (3, Outcome::Failed, "退出码 1"));
        assert_eq!(v.recent.len(), 3);
    }

    #[test]
    fn a_successful_restart_goes_back_to_idle_and_the_next_crash_is_confirmed_again() {
        let c = clock();
        let mut w = wd();
        let down = sample(gone(healthy(), SvcName::Frontend));
        w.observe(&down, &c.at(0));
        w.observe(&down, &c.at(2));
        assert_eq!(restarts(&w.observe(&down, &c.at(4))), vec![SvcName::Frontend]);
        w.started(SvcName::Frontend, 1, Some(104), &c.at(4));
        assert_eq!(w.finished(9, true, "已完成", &c.at(6)), None, "别人的任务不算");
        assert_eq!(w.finished(1, true, "已起好", &c.at(8)), Some(SvcName::Frontend));
        assert_eq!(w.finished(1, true, "已起好", &c.at(8)), None, "只认一次");
        assert!(w.observe(&sample(healthy()), &c.at(10)).is_empty());
        assert_eq!(phase(&w, SvcName::Frontend, &c.at(10)), Phase::Idle);
        assert!(w.observe(&down, &c.at(20)).is_empty(), "又挂了：照样连续看 3 次");
        assert!(w.observe(&down, &c.at(22)).is_empty());
        assert!(w.observe(&down, &c.at(24)).is_empty(), "离上次结束还不到 30 秒");
        assert_eq!(reason(&w, SvcName::Frontend, &c.at(24)), "退避：还要等 14 秒");
        assert_eq!(restarts(&w.observe(&down, &c.at(38))), vec![SvcName::Frontend]);
        let v = w.view(c.at(38).mono);
        assert_eq!(v.services[3].restarts_in_window, 1);
        let last = v.services[3].last.clone().unwrap();
        assert_eq!((last.at.as_str(), last.job_id, last.pid, last.result), ("t+4", 1, Some(104), Outcome::Ok));
    }

    #[test]
    fn a_pause_ends_when_the_service_is_ok_again_on_resume_or_when_the_switch_goes_off_and_on() {
        let c = clock();
        let down = sample(gone(healthy(), SvcName::RsServer));

        let mut w = Watchdog::new(quick());
        drive_into_pause(&mut w, SvcName::RsServer, &down, &c);
        assert!(w.take_dirty());
        for t in 3..8 {
            assert!(w.observe(&down, &c.at(t)).is_empty(), "暂停了不起");
        }
        assert!(!w.take_dirty(), "暂停着没有新东西要存");
        w.observe(&sample(healthy()), &c.at(9));
        assert_eq!(w.view(c.at(9).mono).services[2].paused, None, "有人把它起好了：不再暂停");
        assert!(w.take_dirty());
        assert_eq!(restarts(&w.observe(&down, &c.at(10))), vec![SvcName::RsServer], "次数也清了");

        let mut w = Watchdog::new(quick());
        drive_into_pause(&mut w, SvcName::RsServer, &down, &c);
        assert!(!w.resume(SvcName::Frontend), "没暂停的按恢复不算");
        assert!(w.resume(SvcName::RsServer));
        assert_eq!(phase(&w, SvcName::RsServer, &c.at(3)), Phase::Idle);
        assert_eq!(restarts(&w.observe(&down, &c.at(3))), vec![SvcName::RsServer]);

        let mut w = Watchdog::new(quick());
        drive_into_pause(&mut w, SvcName::RsServer, &down, &c);
        w.set_enabled(false);
        assert!(w.observe(&down, &c.at(3)).is_empty());
        w.set_enabled(true);
        assert_eq!(w.view(c.at(4).mono).services[2].paused, None);
        assert_eq!(restarts(&w.observe(&down, &c.at(4))), vec![SvcName::RsServer]);
    }

    #[test]
    fn the_database_goes_first_and_the_backend_follows_once_it_is_back() {
        let c = clock();
        let mut w = wd();
        let both = sample(gone(gone(healthy(), SvcName::Database), SvcName::Backend));
        w.observe(&both, &c.at(0));
        w.observe(&both, &c.at(2));
        assert_eq!(restarts(&w.observe(&both, &c.at(4))), vec![SvcName::Database]);
        assert_eq!((phase(&w, SvcName::Backend, &c.at(4)), reason(&w, SvcName::Backend, &c.at(4)).as_str()), (Phase::Waiting, "先起数据库"));
        w.started(SvcName::Database, 1, Some(101), &c.at(4));
        let mut running = both.clone();
        running.active_job = Some(1);
        assert!(w.observe(&running, &c.at(6)).is_empty());
        w.finished(1, true, "已起好", &c.at(8));
        let db_back = sample(gone(healthy(), SvcName::Backend));
        assert_eq!(restarts(&w.observe(&db_back, &c.at(10))), vec![SvcName::Backend], "数据库好了马上起后端，不用再数");
    }

    #[test]
    fn a_stopped_dependency_blocks_with_one_reminder_until_it_changes() {
        let c = clock();
        let mut w = wd();
        let blocked = sample(gone(with(healthy(), SvcName::Database, SvcState::Stopped, ReasonCode::None), SvcName::Backend));
        let mut reminders = Vec::new();
        for t in 0..10 {
            for a in w.observe(&blocked, &c.at(t * 2)) {
                match a {
                    Action::Remind { svc, why } => reminders.push((svc, why)),
                    other => panic!("{other:?}"),
                }
            }
        }
        assert_eq!(reminders, vec![(SvcName::Backend, "数据库停着，不自动重启后端".to_string())]);
        assert_eq!(phase(&w, SvcName::Backend, &c.at(18)), Phase::Blocked);
        let db_starting = sample(gone(with(healthy(), SvcName::Database, SvcState::Waiting, ReasonCode::None), SvcName::Backend));
        assert!(w.observe(&db_starting, &c.at(20)).is_empty());
        assert_eq!((phase(&w, SvcName::Backend, &c.at(20)), reason(&w, SvcName::Backend, &c.at(20)).as_str()), (Phase::Waiting, "等数据库好"));
        assert!(matches!(w.observe(&blocked, &c.at(22)).as_slice(), [Action::Remind { .. }]), "依赖变过以后又停着：再提醒一次");
    }

    #[test]
    fn a_disabled_or_external_dependency_counts_as_ready() {
        let c = clock();
        let mut not_ours = healthy();
        not_ours[0].enabled = false;
        not_ours[0].state = SvcState::Stopped;
        for db in [with(healthy(), SvcName::Database, SvcState::Disabled, ReasonCode::None), not_ours] {
            let mut w = wd();
            let s = sample(gone(db, SvcName::Backend));
            w.observe(&s, &c.at(0));
            w.observe(&s, &c.at(2));
            assert_eq!(restarts(&w.observe(&s, &c.at(4))), vec![SvcName::Backend]);
        }
    }

    #[test]
    fn the_restart_names_the_last_pid_seen_or_none() {
        let c = clock();
        let mut w = wd();
        let mut up = healthy();
        up[2].pid = 4321;
        w.observe(&sample(up), &c.at(0));
        let down = sample(gone(healthy(), SvcName::RsServer));
        w.observe(&down, &c.at(2));
        w.observe(&down, &c.at(4));
        assert_eq!(w.observe(&down, &c.at(6)), vec![Action::Restart { svc: SvcName::RsServer, pid: Some(4321), why: "进程 4321 不在了".into() }]);

        let mut fresh = wd();
        fresh.observe(&down, &c.at(0));
        fresh.observe(&down, &c.at(2));
        assert_eq!(
            fresh.observe(&down, &c.at(4)),
            vec![Action::Restart { svc: SvcName::RsServer, pid: None, why: "进程不在了".into() }],
            "代理起来时它就已经不在了"
        );
    }
}
