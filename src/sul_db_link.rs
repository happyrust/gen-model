//! SUL_DB 的库连接状态：进程里只有一份，来自常驻探活（ADR-104，Spec 043）。
//!
//! 客户端断线后每秒重连、永不放弃，重连期间调用一律干等、不报错；断线期间交给它的请求，
//! 重连后照发，不管调用方还等不等。所以「库断了」等不到调用方自己报错：这里每
//! [`PROBE_EVERY`] 发一次 `RETURN 1;`，每次以 [`PROBE_TIMEOUT`] 为限，连续 [`DOWN_AFTER`]
//! 次没回判断开，一次回来判恢复。写入 lane、派发门、`/health` 都读这一份；单次调用的失败
//! 只进断连账本（[`crate::surreal_retry`]），不改这里的状态。
//!
//! 恢复之后要过 [`SETTLE`] 才算落定：断线期间排着的写入会在重连后执行，新任务得等它们落完。
//! 落定只从「断开 → 恢复」算起，进程刚起第一次探到不用等。
//!
//! 判断开之后，有界包装 [`on_link`] 与写入 lane 都给出 [`LinkLost`]；认它只用 [`is_link_lost`]。

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use aios_core::SUL_DB;
use chrono::{DateTime, Local};
use surrealdb::{Surreal, engine::any::Any};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};

use crate::options::StoreMode;

/// 探活间隔。
pub const PROBE_EVERY: Duration = Duration::from_secs(5);
/// 常驻探活一次的期限，过了就算这一次没回。要盖得住同机满负载时库自己卡的那几秒（T004 实测 2 – 4 秒）；
/// 短于 [`PROBE_EVERY`]：断着时每次都等满期限，长了判断开就跟着慢。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// `/health` 现场探活一次的期限。部署面板等 `/health` 5 秒，库断时整个 `/health` 得在那之前回来。
pub const LIVE_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// 连续几次没回判断开。
pub const DOWN_AFTER: u32 = 3;
/// 恢复后过多久放行新任务。不能短于写入 lane 单笔事务期限的上限：重连后才执行的迟到写入
/// 可能正是一笔大事务。
pub const SETTLE: Duration = Duration::from_secs(180);
/// `/health` 上留最近这么多次回了的探活耗时（每 [`PROBE_EVERY`] 一次，约一小时）。
const PROBE_TIMES_KEPT: usize = 720;
/// 回了的探活攒够这么多次（约一分钟）才判库往返慢不慢。
const SLOW_ROUND_TRIP_AFTER: usize = 12;
/// 留着的探活里**最快的一次**也到了这么久，就算库往返慢。看最快的一次而不看中位数：库忙的时候
/// 探活会排在大事务后面，中位数跟着抬高，那不是这里要报的事；而库进程没关 WebSocket 响应缓冲时，
/// 每一次往返都要多等一个定时器周期（Windows 上约 15.6 ms，Linux 上约 4.5 ms），再闲也快不下来。
/// 同机的库空查询往返在 0.2 ms 以内（`docs/model-publish-queue.md`「数据库响应延迟」）。
const SLOW_ROUND_TRIP: Duration = Duration::from_millis(2);

/// 一个时刻。判定与落定只看单调时钟，墙上时钟只给人看。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub mono: Instant,
    pub wall: DateTime<Local>,
}

impl Stamp {
    pub fn now() -> Self {
        Self {
            mono: Instant::now(),
            wall: Local::now(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// 刚启动、还没探到。不算连着。
    Unknown,
    Up,
    Down,
}

impl LinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

/// 库连接状态。只在进程里，重启从 [`LinkKind::Unknown`] 起。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkStatus {
    pub kind: LinkKind,
    /// 进入当前状态的时刻：断开是这一串没回的第一次，连着是第一次探到或恢复的那一次。
    pub since: Option<Stamp>,
    /// 连续没回的次数，回来一次就清零。
    pub misses: u32,
    /// 这一串连续没回的第一次。
    pub first_miss_at: Option<Stamp>,
    pub last_ok_at: Option<Stamp>,
    /// 最近一次「断开 → 恢复」；落定从它算起。
    pub recovered_at: Option<Stamp>,
    /// 最近一次没回的原因。
    pub last_miss: Option<String>,
}

impl LinkStatus {
    pub fn unknown() -> Self {
        Self {
            kind: LinkKind::Unknown,
            since: None,
            misses: 0,
            first_miss_at: None,
            last_ok_at: None,
            recovered_at: None,
            last_miss: None,
        }
    }

    /// 库在进程里（mem 形态）：永远连着。
    pub fn always_up() -> Self {
        let now = Stamp::now();
        Self {
            kind: LinkKind::Up,
            since: Some(now),
            last_ok_at: Some(now),
            ..Self::unknown()
        }
    }

    /// 连着，并且离最近一次恢复已过 `settle`。
    pub fn is_settled(&self, now: Instant, settle: Duration) -> bool {
        self.settle_remaining(now, settle)
            .is_some_and(|left| left.is_zero())
    }

    /// 离落定还差多久；不是连着时为 `None`——那要等的是状态变化，不是时间。
    fn settle_remaining(&self, now: Instant, settle: Duration) -> Option<Duration> {
        if self.kind != LinkKind::Up {
            return None;
        }
        Some(self.recovered_at.map_or(Duration::ZERO, |at| {
            settle.saturating_sub(now.saturating_duration_since(at.mono))
        }))
    }

    /// 派发门在等什么：连着并已落定是 `None`。
    pub fn wait_reason(&self, now: Instant, settle: Duration) -> Option<LinkWait> {
        match self.kind {
            LinkKind::Unknown => Some(LinkWait::Unknown),
            LinkKind::Down => Some(LinkWait::Down {
                since: self.since.map(|at| at.wall),
            }),
            LinkKind::Up => {
                let left = self.settle_remaining(now, settle)?;
                if left.is_zero() {
                    return None;
                }
                let recovered = self.recovered_at?;
                Some(LinkWait::Settling {
                    since: recovered.wall,
                    until: recovered.wall + chrono::Duration::seconds(settle.as_secs() as i64),
                })
            }
        }
    }
}

/// 派发门因库连接关着时在等什么（Spec 043 FR-020 – FR-022）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkWait {
    /// 进程刚起，探活还没回过。
    Unknown,
    /// 断着；`since` 是判断开那一串里第一次没回的时刻。
    Down { since: Option<DateTime<Local>> },
    /// 恢复了、还没落定：断线期间排着的写可能还在落，到 `until` 放行。
    Settling {
        since: DateTime<Local>,
        until: DateTime<Local>,
    },
}

impl LinkWait {
    /// 队列快照行上的 `waiting_on_link`：`reason` 是 `unknown` / `down` / `settling`；有时刻才写 `since`
    /// （断开的时刻，恢复中是恢复的时刻）与 `until`（落定放行的时刻）。
    pub fn view(&self) -> serde_json::Value {
        let (reason, since, until) = match *self {
            Self::Unknown => ("unknown", None, None),
            Self::Down { since } => ("down", since, None),
            Self::Settling { since, until } => ("settling", Some(since), Some(until)),
        };
        let mut view = serde_json::json!({ "reason": reason });
        if let Some(since) = since {
            view["since"] = serde_json::json!(since.to_rfc3339());
        }
        if let Some(until) = until {
            view["until"] = serde_json::json!(until.to_rfc3339());
        }
        view
    }
}

/// 入队回执与派发门日志里的那一句。
impl fmt::Display for LinkWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("库连接还没探到，连上后开工"),
            Self::Down { since: Some(since) } => write!(
                f,
                "库连接已断（自 {}），恢复后开工",
                since.format("%H:%M:%S")
            ),
            Self::Down { since: None } => f.write_str("库连接已断，恢复后开工"),
            Self::Settling { until, .. } => write!(
                f,
                "库连接刚恢复，{} 落定后开工",
                until.format("%H:%M:%S")
            ),
        }
    }
}

/// 一次探活没回。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeMiss {
    TimedOut(Duration),
    Failed(String),
}

impl fmt::Display for ProbeMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut(limit) => write!(f, "超过 {} 秒未响应", limit.as_secs()),
            Self::Failed(error) => f.write_str(error),
        }
    }
}

/// 库连接已断：断开信号比调用先到。调用方拿它判「不清库、直接失败」，文字进任务行与失败账。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkLost {
    /// 判断开的那一串里第一次没回的时刻。
    pub since: Option<DateTime<Local>>,
    pub misses: u32,
    /// 断在哪一步。
    pub what: String,
}

impl LinkLost {
    pub fn from_status(status: &LinkStatus, what: impl Into<String>) -> Self {
        Self {
            since: status.since.map(|at| at.wall),
            misses: status.misses,
            what: what.into(),
        }
    }
}

impl fmt::Display for LinkLost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.since {
            Some(since) => write!(
                f,
                "库连接已断（自 {}，探活连续 {} 次没回）：{}",
                since.format("%H:%M:%S"),
                self.misses,
                self.what
            ),
            None => write!(
                f,
                "库连接已断（探活连续 {} 次没回）：{}",
                self.misses, self.what
            ),
        }
    }
}

impl std::error::Error for LinkLost {}

/// 这条错误是不是「库连接已断」：顺着错误链找 [`LinkLost`]，包了几层上下文都认得。全仓只有这一处判别，
/// 不要对错误文字做匹配。
pub fn is_link_lost(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<LinkLost>().is_some())
}

/// 有界包装：调用与断开信号竞速，断开先到就返回 [`LinkLost`] 并记一行 error，已经断着就不发起调用。
/// 不加新的期限、不重试。
pub async fn on_link<T>(
    link: &LinkHandle,
    what: &str,
    call: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    tokio::select! {
        biased;
        () = link.until_down() => {
            let lost = LinkLost::from_status(&link.current(), what);
            log::error!("{lost}：不等这一步返回，直接失败");
            Err(anyhow::Error::new(lost))
        }
        result = call => result,
    }
}

/// 探一次：`RETURN 1;`，以 `within` 为限（常驻探活用 [`PROBE_TIMEOUT`]，`/health` 用 [`LIVE_PROBE_TIMEOUT`]）。
/// 库答了就算回来，语句结果不看。
pub async fn probe_once(db: &Surreal<Any>, within: Duration) -> Result<Duration, ProbeMiss> {
    let started = Instant::now();
    match tokio::time::timeout(within, db.query("RETURN 1;")).await {
        Ok(Ok(_)) => Ok(started.elapsed()),
        Ok(Err(error)) => Err(ProbeMiss::Failed(error.to_string())),
        Err(_) => Err(ProbeMiss::TimedOut(within)),
    }
}

/// 判定：上一状态加这一次探活的结果，得出新状态。
///
/// 连续 `down_after` 次没回才判断开，断开时刻记这一串的第一次；任何一次回来就判连着，
/// 从断开回来的那一次记为恢复。还没探到过时，没回不会把状态变成连着。
pub fn judge(
    prev: &LinkStatus,
    probe: &Result<Duration, ProbeMiss>,
    now: Stamp,
    down_after: u32,
) -> LinkStatus {
    let mut next = prev.clone();
    match probe {
        Ok(_) => {
            if prev.kind != LinkKind::Up {
                next.kind = LinkKind::Up;
                next.since = Some(now);
            }
            if prev.kind == LinkKind::Down {
                next.recovered_at = Some(now);
            }
            next.misses = 0;
            next.first_miss_at = None;
            next.last_ok_at = Some(now);
        }
        Err(miss) => {
            let first = prev.first_miss_at.unwrap_or(now);
            next.misses = prev.misses.saturating_add(1);
            next.first_miss_at = Some(first);
            next.last_miss = Some(miss.to_string());
            if next.misses >= down_after && prev.kind != LinkKind::Down {
                next.kind = LinkKind::Down;
                next.since = Some(first);
            }
        }
    }
    next
}

/// 状态变化各写一行日志；判断开那一下记进断连账本。
fn report_transition(prev: &LinkStatus, next: &LinkStatus, settle: Duration) {
    if prev.kind == next.kind {
        return;
    }
    match next.kind {
        LinkKind::Down => {
            let since = next.since.map_or_else(
                || "?".to_string(),
                |at| at.wall.format("%H:%M:%S").to_string(),
            );
            let reason = next.last_miss.as_deref().unwrap_or("?");
            let message = format!(
                "库连接已断：探活连续 {} 次没回（自 {since}），最近一次：{reason}",
                next.misses
            );
            log::warn!("{message}");
            eprintln!("{message}");
            crate::surreal_retry::record_sul_db_disconnect(&format!(
                "常驻探活 transport failed: {reason}"
            ));
        }
        LinkKind::Up if prev.kind == LinkKind::Down => {
            let down_for = match (prev.since, next.since) {
                (Some(from), Some(to)) => to.mono.saturating_duration_since(from.mono).as_secs(),
                _ => 0,
            };
            let message = format!(
                "库连接已恢复（断了约 {down_for} 秒），{} 秒后放行新任务",
                settle.as_secs()
            );
            log::info!("{message}");
            println!("{message}");
        }
        LinkKind::Up => log::info!("库连接：首次探活已回"),
        LinkKind::Unknown => {}
    }
}

/// 库往返慢，喊一声并说出最常见的原因。只是提醒，不进连接状态的判定。
fn report_slow_round_trip(fastest: Duration) {
    let message = format!(
        "*** 库往返慢：常驻探活攒了约一分钟，最快的一次往返也要 {:.1} ms（同机的库应在 1 ms 以内）。\
         多半是库进程没关 WebSocket 响应缓冲，每次问库都多等一个定时器周期：给库进程的启动环境加 \
         SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE=0 再重启库（docs/model-publish-queue.md「数据库响应延迟」）。\
         库在别的机器上、网络往返本来就这么久的话不用理 ***",
        fastest.as_secs_f64() * 1000.0
    );
    log::warn!("{message}");
    println!("{message}");
}

/// 常驻探活的耗时：回了的留最近 [`PROBE_TIMES_KEPT`] 次，没回的只计数。只给人看、不进判定，
/// 拿它核对 [`PROBE_TIMEOUT`] 与 [`DOWN_AFTER`] 留的余量。
#[derive(Debug, Default)]
struct ProbeTimes {
    answered: VecDeque<Duration>,
    missed: u64,
    /// 「库往返慢」已经喊过了：只喊一次，之后看 `/health` 的 `probe_ms.slow`。
    slow_reported: bool,
}

impl ProbeTimes {
    fn record(&mut self, probe: &Result<Duration, ProbeMiss>) {
        match probe {
            Ok(took) => {
                if self.answered.len() == PROBE_TIMES_KEPT {
                    self.answered.pop_front();
                }
                self.answered.push_back(*took);
            }
            Err(_) => self.missed += 1,
        }
    }

    /// 库往返慢不慢：留着的够 [`SLOW_ROUND_TRIP_AFTER`] 次、其中最快的一次也到了 [`SLOW_ROUND_TRIP`]，
    /// 给出那最快的一次；否则 `None`。
    fn slow_round_trip(&self) -> Option<Duration> {
        if self.answered.len() < SLOW_ROUND_TRIP_AFTER {
            return None;
        }
        self.answered
            .iter()
            .copied()
            .min()
            .filter(|fastest| *fastest >= SLOW_ROUND_TRIP)
    }

    /// 第一次判成「库往返慢」时给出最快的那一次，之后不再给：日志里只喊一声。
    fn take_slow_report(&mut self) -> Option<Duration> {
        if self.slow_reported {
            return None;
        }
        let fastest = self.slow_round_trip()?;
        self.slow_reported = true;
        Some(fastest)
    }

    /// 毫秒、一位小数：留着的几次的中位、p99、最大与最近一次；`missed` 从进程起来算。
    /// `slow` 是「库往返慢」（[`Self::slow_round_trip`]）。
    fn view(&self) -> serde_json::Value {
        let ms = |took: Duration| (took.as_secs_f64() * 10_000.0).round() / 10.0;
        let mut sorted: Vec<Duration> = self.answered.iter().copied().collect();
        sorted.sort_unstable();
        let rank = |q: f64| {
            let n = sorted.len();
            (n > 0).then(|| ms(sorted[((q * n as f64).ceil() as usize).clamp(1, n) - 1]))
        };
        serde_json::json!({
            "count": sorted.len(),
            "p50": rank(0.5),
            "p99": rank(0.99),
            "max": sorted.last().copied().map(ms),
            "last": self.answered.back().copied().map(ms),
            "missed": self.missed,
            "slow": self.slow_round_trip().is_some(),
        })
    }
}

async fn run_probe(tx: watch::Sender<LinkStatus>, times: Arc<Mutex<ProbeTimes>>) {
    let mut ticker = tokio::time::interval(PROBE_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let probe = probe_once(&SUL_DB, PROBE_TIMEOUT).await;
        let slow = {
            let mut times = times.lock().unwrap_or_else(PoisonError::into_inner);
            times.record(&probe);
            times.take_slow_report()
        };
        if let Some(fastest) = slow {
            report_slow_round_trip(fastest);
        }
        let prev = tx.borrow().clone();
        let next = judge(&prev, &probe, Stamp::now(), DOWN_AFTER);
        report_transition(&prev, &next, SETTLE);
        tx.send_replace(next);
    }
}

/// 只有落盘形态要探：mem 形态库就在进程里，断不了。
fn needs_probe(mode: StoreMode) -> bool {
    mode.is_durable()
}

/// 读库连接状态的句柄。写入 lane、派发门、有界包装都收它、不直接读进程那一份，
/// 测试才翻得动状态。
#[derive(Debug, Clone)]
pub struct LinkHandle {
    rx: watch::Receiver<LinkStatus>,
    settle: Duration,
    times: Arc<Mutex<ProbeTimes>>,
}

impl LinkHandle {
    /// 进程那一份。第一次调用时才起常驻探活。
    pub fn process() -> Self {
        static PROCESS: OnceLock<LinkHandle> = OnceLock::new();
        PROCESS.get_or_init(start_process_link).clone()
    }

    /// 状态永远不变的句柄：发送端当场丢掉，读得到最后的值，等变化永远等不到。
    fn fixed(status: LinkStatus) -> Self {
        let (_, rx) = watch::channel(status);
        Self {
            rx,
            settle: SETTLE,
            times: Arc::default(),
        }
    }

    pub fn current(&self) -> LinkStatus {
        self.rx.borrow().clone()
    }

    pub fn is_settled(&self) -> bool {
        self.current().is_settled(Instant::now(), self.settle)
    }

    /// 派发门在等什么（[`LinkStatus::wait_reason`]）：连着并已落定是 `None`。
    pub fn wait_reason(&self) -> Option<LinkWait> {
        self.current().wait_reason(Instant::now(), self.settle)
    }

    /// 判断开就就绪，已经断着就立刻就绪。状态不会再变的句柄上永不就绪。
    pub async fn until_down(&self) {
        let mut rx = self.rx.clone();
        let closed = rx
            .wait_for(|status| status.kind == LinkKind::Down)
            .await
            .is_err();
        if closed {
            std::future::pending::<()>().await;
        }
    }

    /// 连着并且已落定时就绪。
    pub async fn until_settled(&self) {
        let mut rx = self.rx.clone();
        loop {
            let left = rx
                .borrow_and_update()
                .settle_remaining(Instant::now(), self.settle);
            match left {
                Some(left) if left.is_zero() => return,
                Some(left) => {
                    tokio::select! {
                        () = tokio::time::sleep(left) => {}
                        changed = rx.changed() => {
                            if changed.is_err() {
                                tokio::time::sleep(left).await;
                            }
                        }
                    }
                }
                None => {
                    if rx.changed().await.is_err() {
                        std::future::pending::<()>().await;
                    }
                }
            }
        }
    }

    /// `/health` 的 `sul_db.link` 一格，和库连接算不算降级：常驻探活判断开才算。还没探到时由那一次
    /// 现场探活说，恢复后还没落定只在 `settled` 上说。两样取自同一份状态，一次应答里对得上。
    /// `probe_ms` 是常驻探活最近的耗时（见 `ProbeTimes`）。
    pub fn health_view(&self) -> (serde_json::Value, bool) {
        let status = self.current();
        let probe_ms = self
            .times
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .view();
        let view = serde_json::json!({
            "state": status.kind.as_str(),
            "since": status.since.map(|at| at.wall.to_rfc3339()),
            "misses": status.misses,
            "last_ok_at": status.last_ok_at.map(|at| at.wall.to_rfc3339()),
            "settled": status.is_settled(Instant::now(), self.settle),
            "probe_ms": probe_ms,
        });
        (view, status.kind == LinkKind::Down)
    }

    /// 测试用：永远连着。
    #[cfg(test)]
    pub(crate) fn steady() -> Self {
        Self::fixed(LinkStatus::always_up())
    }

    /// 测试用：状态由返回的 [`ManualLink`] 手动翻。
    #[cfg(test)]
    pub(crate) fn manual(settle: Duration) -> (Self, ManualLink) {
        let (tx, rx) = watch::channel(LinkStatus::unknown());
        let link = Self {
            rx,
            settle,
            times: Arc::default(),
        };
        (link, ManualLink { tx })
    }
}

/// 单测不碰进程那一份库：永远连着。
#[cfg(test)]
fn start_process_link() -> LinkHandle {
    LinkHandle::steady()
}

/// 探活跑在自己的线程与运行时上：不跟第一个调用方的运行时同生死，也不挑调用方是不是异步上下文。
#[cfg(not(test))]
fn start_process_link() -> LinkHandle {
    if !needs_probe(crate::options::store_mode()) {
        return LinkHandle::fixed(LinkStatus::always_up());
    }
    let (tx, rx) = watch::channel(LinkStatus::unknown());
    let times = Arc::<Mutex<ProbeTimes>>::default();
    let recorder = Arc::clone(&times);
    let started = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| {
            std::thread::Builder::new()
                .name("sul-db-link".to_string())
                .spawn(move || runtime.block_on(run_probe(tx, recorder)))
                .map_err(anyhow::Error::from)
        });
    match started {
        Ok(_) => LinkHandle {
            rx,
            settle: SETTLE,
            times,
        },
        Err(error) => {
            log::error!("库连接探活起不来，按连着处理（断开时不会提前失败）：{error:#}");
            LinkHandle::fixed(LinkStatus::always_up())
        }
    }
}

#[cfg(test)]
pub(crate) struct ManualLink {
    tx: watch::Sender<LinkStatus>,
}

#[cfg(test)]
impl ManualLink {
    pub(crate) fn set(&self, status: LinkStatus) {
        self.tx.send_replace(status);
    }

    /// 首次探到：连着，不用落定。
    pub(crate) fn up(&self) {
        self.set(LinkStatus::always_up());
    }

    pub(crate) fn down(&self) {
        let now = Stamp::now();
        self.set(LinkStatus {
            kind: LinkKind::Down,
            since: Some(now),
            misses: DOWN_AFTER,
            first_miss_at: Some(now),
            ..LinkStatus::unknown()
        });
    }

    /// 刚从断开恢复：落定从此刻算起。
    pub(crate) fn recovered(&self) {
        let now = Stamp::now();
        self.set(LinkStatus {
            kind: LinkKind::Up,
            since: Some(now),
            last_ok_at: Some(now),
            recovered_at: Some(now),
            ..LinkStatus::unknown()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Stamp, secs: u64) -> Stamp {
        Stamp {
            mono: base.mono + Duration::from_secs(secs),
            wall: base.wall + chrono::Duration::seconds(secs as i64),
        }
    }

    fn ok() -> Result<Duration, ProbeMiss> {
        Ok(Duration::from_millis(3))
    }

    fn miss() -> Result<Duration, ProbeMiss> {
        Err(ProbeMiss::TimedOut(PROBE_TIMEOUT))
    }

    /// 从 `from` 起依次喂探活结果（第几秒、结果），返回每一步之后的状态。
    fn feed(
        base: Stamp,
        from: LinkStatus,
        probes: &[(u64, Result<Duration, ProbeMiss>)],
    ) -> Vec<LinkStatus> {
        let mut status = from;
        probes
            .iter()
            .map(|(secs, probe)| {
                status = judge(&status, probe, at(base, *secs), DOWN_AFTER);
                status.clone()
            })
            .collect()
    }

    #[test]
    fn down_takes_three_misses_in_a_row_and_dates_from_the_first() {
        let base = Stamp::now();
        let steps = feed(
            base,
            LinkStatus::unknown(),
            &[(0, ok()), (5, miss()), (10, miss()), (15, miss())],
        );
        assert_eq!(steps[0].kind, LinkKind::Up);
        assert_eq!(steps[2].kind, LinkKind::Up, "两次没回还算连着");
        assert_eq!(steps[2].misses, 2);
        assert_eq!(steps[3].kind, LinkKind::Down);
        assert_eq!(steps[3].misses, 3);
        assert_eq!(steps[3].since, Some(at(base, 5)));
    }

    #[test]
    fn one_answer_brings_it_back_and_counts_as_a_recovery() {
        let base = Stamp::now();
        let steps = feed(
            base,
            LinkStatus::unknown(),
            &[
                (0, ok()),
                (5, miss()),
                (10, miss()),
                (15, miss()),
                (20, miss()),
                (25, ok()),
            ],
        );
        assert_eq!(
            steps[4].since,
            Some(at(base, 5)),
            "断着时继续没回，断开时刻不往后挪"
        );
        let back = &steps[5];
        assert_eq!(back.kind, LinkKind::Up);
        assert_eq!(back.misses, 0);
        assert_eq!(back.first_miss_at, None);
        assert_eq!(back.since, Some(at(base, 25)));
        assert_eq!(back.recovered_at, Some(at(base, 25)));
        assert_eq!(back.last_ok_at, Some(at(base, 25)));
    }

    #[test]
    fn misses_short_of_the_threshold_are_not_a_recovery() {
        let base = Stamp::now();
        let steps = feed(
            base,
            LinkStatus::unknown(),
            &[(0, ok()), (5, miss()), (10, miss()), (15, ok())],
        );
        let last = &steps[3];
        assert_eq!(last.kind, LinkKind::Up);
        assert_eq!(last.since, Some(at(base, 0)));
        assert_eq!(last.recovered_at, None);
        assert!(last.is_settled(at(base, 15).mono, SETTLE));
    }

    #[test]
    fn unknown_is_neither_connected_nor_settled() {
        let base = Stamp::now();
        assert!(!LinkStatus::unknown().is_settled(base.mono, SETTLE));

        let steps = feed(base, LinkStatus::unknown(), &[(0, miss()), (5, miss())]);
        assert_eq!(steps[1].kind, LinkKind::Unknown);
        assert!(!steps[1].is_settled(at(base, 5).mono, SETTLE));

        let steps = feed(
            base,
            LinkStatus::unknown(),
            &[(0, miss()), (5, miss()), (10, miss())],
        );
        assert_eq!(
            steps[2].kind,
            LinkKind::Down,
            "还没探到过，连续没回也照样判断开"
        );
        assert_eq!(steps[2].since, Some(base));
    }

    #[test]
    fn first_answer_after_start_needs_no_settle() {
        let base = Stamp::now();
        let steps = feed(base, LinkStatus::unknown(), &[(0, ok())]);
        assert_eq!(steps[0].recovered_at, None);
        assert!(steps[0].is_settled(base.mono, SETTLE));
    }

    #[test]
    fn settle_counts_from_the_last_recovery() {
        let base = Stamp::now();
        let steps = feed(
            base,
            LinkStatus::unknown(),
            &[
                (0, ok()),
                (5, miss()),
                (10, miss()),
                (15, miss()),
                (20, ok()),
                (25, miss()),
                (30, miss()),
                (35, miss()),
                (40, ok()),
            ],
        );
        let first_back = &steps[4];
        assert!(!first_back.is_settled(at(base, 20 + 179).mono, SETTLE));
        assert!(first_back.is_settled(at(base, 20 + 180).mono, SETTLE));

        let last_back = &steps[8];
        assert_eq!(last_back.recovered_at, Some(at(base, 40)));
        assert!(
            !last_back.is_settled(at(base, 20 + 180).mono, SETTLE),
            "落定从最后一次恢复算，不从第一次"
        );
        assert!(last_back.is_settled(at(base, 40 + 180).mono, SETTLE));
    }

    #[test]
    fn the_gate_waits_while_unknown_down_or_settling() {
        let base = Stamp::now();
        assert_eq!(
            LinkStatus::unknown().wait_reason(base.mono, SETTLE),
            Some(LinkWait::Unknown)
        );
        let steps = feed(
            base,
            LinkStatus::unknown(),
            &[(0, ok()), (5, miss()), (10, miss()), (15, miss()), (20, ok())],
        );
        assert_eq!(steps[0].wait_reason(base.mono, SETTLE), None, "首次探到不用落定");
        assert_eq!(
            steps[2].wait_reason(at(base, 10).mono, SETTLE),
            None,
            "两次没回还算连着"
        );
        assert_eq!(
            steps[3].wait_reason(at(base, 15).mono, SETTLE),
            Some(LinkWait::Down {
                since: Some(at(base, 5).wall)
            })
        );
        assert_eq!(
            steps[4].wait_reason(at(base, 20 + 179).mono, SETTLE),
            Some(LinkWait::Settling {
                since: at(base, 20).wall,
                until: at(base, 20 + 180).wall,
            })
        );
        assert_eq!(steps[4].wait_reason(at(base, 20 + 180).mono, SETTLE), None);
    }

    #[test]
    fn the_wait_reads_out_for_receipts_and_queue_rows() {
        let base = Stamp::now();
        let clock = |at: Stamp| at.wall.format("%H:%M:%S").to_string();
        let down = LinkWait::Down {
            since: Some(base.wall),
        };
        assert_eq!(
            down.to_string(),
            format!("库连接已断（自 {}），恢复后开工", clock(base))
        );
        assert_eq!(
            down.view(),
            serde_json::json!({ "reason": "down", "since": base.wall.to_rfc3339() })
        );

        let settled_at = at(base, 180);
        let settling = LinkWait::Settling {
            since: base.wall,
            until: settled_at.wall,
        };
        assert_eq!(
            settling.to_string(),
            format!("库连接刚恢复，{} 落定后开工", clock(settled_at))
        );
        assert_eq!(
            settling.view(),
            serde_json::json!({
                "reason": "settling",
                "since": base.wall.to_rfc3339(),
                "until": settled_at.wall.to_rfc3339(),
            })
        );

        assert_eq!(LinkWait::Unknown.to_string(), "库连接还没探到，连上后开工");
        assert_eq!(
            LinkWait::Unknown.view(),
            serde_json::json!({ "reason": "unknown" })
        );
    }

    #[test]
    fn settle_covers_the_longest_writer_transaction() {
        assert!(SETTLE >= crate::data_interface::persist_writer::transaction_timeout(usize::MAX));
    }

    #[test]
    fn a_probe_ends_before_the_next_one_is_due() {
        assert!(PROBE_TIMEOUT < PROBE_EVERY);
    }

    #[test]
    fn only_durable_stores_are_probed() {
        assert!(!needs_probe(StoreMode::Mem));
        assert!(needs_probe(StoreMode::RocksDb));
    }

    #[test]
    fn miss_texts_match_the_health_probe_wording() {
        assert_eq!(
            ProbeMiss::TimedOut(LIVE_PROBE_TIMEOUT).to_string(),
            "超过 2 秒未响应"
        );
        assert_eq!(
            ProbeMiss::TimedOut(PROBE_TIMEOUT).to_string(),
            "超过 4 秒未响应"
        );
        assert_eq!(
            ProbeMiss::Failed("connection reset".to_string()).to_string(),
            "connection reset"
        );
    }

    #[tokio::test]
    async fn probe_once_answers_on_an_in_memory_store() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem://");
        db.use_ns("probe").use_db("probe").await.expect("ns/db");
        assert!(probe_once(&db, PROBE_TIMEOUT).await.is_ok());
    }

    async fn let_tasks_run() {
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn until_down_wakes_on_the_flip_and_is_ready_while_down() {
        let (link, manual) = LinkHandle::manual(SETTLE);
        manual.up();
        let waiter = tokio::spawn({
            let link = link.clone();
            async move { link.until_down().await }
        });
        let_tasks_run().await;
        assert!(!waiter.is_finished());

        manual.down();
        let_tasks_run().await;
        assert!(waiter.is_finished());
        tokio::time::timeout(Duration::from_millis(1), link.until_down())
            .await
            .expect("已经断着就立刻就绪");
    }

    #[tokio::test(start_paused = true)]
    async fn until_settled_waits_out_the_settle_time_after_a_recovery() {
        let (link, manual) = LinkHandle::manual(SETTLE);
        manual.down();
        let waiter = tokio::spawn({
            let link = link.clone();
            async move { link.until_settled().await }
        });
        let_tasks_run().await;
        assert!(!waiter.is_finished(), "断着不放行");

        manual.recovered();
        tokio::time::advance(SETTLE - Duration::from_secs(1)).await;
        let_tasks_run().await;
        assert!(!waiter.is_finished(), "落定之前不放行");

        tokio::time::advance(Duration::from_secs(2)).await;
        let_tasks_run().await;
        assert!(waiter.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn a_handle_says_what_the_gate_waits_for() {
        let (link, manual) = LinkHandle::manual(SETTLE);
        assert_eq!(link.wait_reason(), Some(LinkWait::Unknown));
        manual.down();
        assert!(matches!(
            link.wait_reason(),
            Some(LinkWait::Down { since: Some(_) })
        ));
        manual.recovered();
        assert!(matches!(
            link.wait_reason(),
            Some(LinkWait::Settling { .. })
        ));
        tokio::time::advance(SETTLE).await;
        assert_eq!(link.wait_reason(), None);
        assert_eq!(LinkHandle::steady().wait_reason(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fixed_handle_is_settled_and_never_goes_down() {
        let link = LinkHandle::fixed(LinkStatus::always_up());
        assert_eq!(link.current().kind, LinkKind::Up);
        assert!(link.is_settled());
        tokio::time::timeout(Duration::from_millis(1), link.until_settled())
            .await
            .expect("mem 形态不用等");
        assert!(
            tokio::time::timeout(Duration::from_secs(60), link.until_down())
                .await
                .is_err()
        );
    }

    #[test]
    fn probe_times_keep_the_recent_answers_and_count_misses() {
        let mut times = ProbeTimes::default();
        let view = times.view();
        assert_eq!(view["count"], 0);
        assert!(view["p50"].is_null() && view["max"].is_null() && view["last"].is_null());

        for ms in [4, 1, 3, 2] {
            times.record(&Ok(Duration::from_millis(ms)));
        }
        times.record(&miss());
        times.record(&Ok(Duration::from_micros(1_240)));
        let view = times.view();
        assert_eq!(view["count"], 5);
        assert_eq!(view["p50"], 2.0);
        assert_eq!(view["p99"], 4.0);
        assert_eq!(view["max"], 4.0);
        assert_eq!(view["last"], 1.2);
        assert_eq!(view["missed"], 1);

        for _ in 0..PROBE_TIMES_KEPT {
            times.record(&Ok(Duration::from_millis(7)));
        }
        let view = times.view();
        assert_eq!(view["count"], PROBE_TIMES_KEPT);
        assert_eq!(view["max"], 7.0, "早先那几次已被挤出去");
    }

    /// 库往返慢看的是留着的探活里最快的一次：库进程没关响应缓冲时每次都多等一个定时器周期，
    /// 再闲也到不了 2 ms 以内；库只是忙的时候总有几次是快的，不报。攒够次数才判，只喊一次。
    #[test]
    fn a_floor_of_two_milliseconds_is_reported_once_as_a_slow_round_trip() {
        let mut buffered = ProbeTimes::default();
        for _ in 0..SLOW_ROUND_TRIP_AFTER - 1 {
            buffered.record(&Ok(Duration::from_micros(15_600)));
        }
        assert_eq!(buffered.take_slow_report(), None, "次数不够不判");
        assert_eq!(buffered.view()["slow"], false);
        buffered.record(&miss());
        assert_eq!(buffered.take_slow_report(), None, "没回的不算次数");
        buffered.record(&Ok(Duration::from_micros(15_400)));
        assert_eq!(
            buffered.take_slow_report(),
            Some(Duration::from_micros(15_400)),
            "给出的是最快的那一次"
        );
        assert_eq!(buffered.take_slow_report(), None, "只喊一次");
        assert_eq!(buffered.view()["slow"], true);
        buffered.record(&Ok(Duration::from_micros(120)));
        assert_eq!(buffered.view()["slow"], false, "有一次快的就不是每次都慢");

        let mut busy = ProbeTimes::default();
        for round in 0..SLOW_ROUND_TRIP_AFTER * 2 {
            let took = if round % 4 == 0 { 180 } else { 900_000 };
            busy.record(&Ok(Duration::from_micros(took)));
        }
        assert_eq!(
            busy.take_slow_report(),
            None,
            "库忙时中位数高、最快的一次不高"
        );
        assert_eq!(busy.view()["slow"], false);
    }

    #[tokio::test(start_paused = true)]
    async fn health_view_carries_the_link_fields() {
        let (link, manual) = LinkHandle::manual(SETTLE);
        manual.set(judge(
            &LinkStatus::unknown(),
            &miss(),
            Stamp::now(),
            DOWN_AFTER,
        ));
        let (view, down) = link.health_view();
        assert_eq!(view["state"], "unknown");
        assert_eq!(view["misses"], 1);
        assert_eq!(view["settled"], false);
        assert!(view["since"].is_null());
        assert_eq!(view["probe_ms"]["count"], 0);
        assert!(!down, "还没探到不算降级，由现场探活说");

        manual.down();
        let (view, down) = link.health_view();
        assert_eq!(view["state"], "down");
        assert_eq!(view["misses"], DOWN_AFTER);
        assert!(view["since"].is_string());
        assert!(down, "判断开就是降级");

        manual.recovered();
        let (view, down) = link.health_view();
        assert_eq!(view["state"], "up");
        assert_eq!(view["misses"], 0);
        assert_eq!(view["settled"], false);
        assert!(view["since"].is_string());
        assert!(view["last_ok_at"].is_string());
        assert!(!down, "恢复后没落定不算降级，只在 settled 上说");

        tokio::time::advance(SETTLE).await;
        assert_eq!(link.health_view().0["settled"], true);
    }

    #[tokio::test(start_paused = true)]
    async fn on_link_gives_up_as_soon_as_the_link_drops() {
        let (link, manual) = LinkHandle::manual(SETTLE);
        manual.up();
        let call = tokio::spawn({
            let link = link.clone();
            async move {
                on_link(
                    &link,
                    "整库初始化",
                    std::future::pending::<anyhow::Result<()>>(),
                )
                .await
            }
        });
        let_tasks_run().await;
        assert!(!call.is_finished(), "连着就一直等调用本身");

        manual.down();
        let error = call.await.unwrap().expect_err("断开就返回");
        assert!(is_link_lost(&error));
        let text = error.to_string();
        assert!(text.starts_with("库连接已断（自 "), "{text}");
        assert!(text.ends_with("探活连续 3 次没回）：整库初始化"), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn on_link_does_not_start_the_call_while_down() {
        let (link, manual) = LinkHandle::manual(SETTLE);
        manual.down();
        let started = std::sync::atomic::AtomicBool::new(false);
        let error = on_link(&link, "核对计数", async {
            started.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        })
        .await
        .expect_err("已经断着");
        assert!(is_link_lost(&error));
        assert!(!started.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn on_link_passes_the_result_through_while_connected() {
        let link = LinkHandle::steady();
        assert_eq!(
            on_link(&link, "x", async { Ok::<_, anyhow::Error>(7) })
                .await
                .unwrap(),
            7
        );
        let error = on_link(&link, "x", async {
            Err::<(), _>(anyhow::anyhow!("statement failed"))
        })
        .await
        .unwrap_err();
        assert!(!is_link_lost(&error));
        assert_eq!(error.to_string(), "statement failed");
    }

    #[test]
    fn is_link_lost_sees_through_context_and_ignores_look_alike_text() {
        let lost = LinkLost {
            since: None,
            misses: 3,
            what: "整库初始化".to_string(),
        };
        let wrapped = anyhow::Error::new(lost)
            .context("dbnum=7")
            .context("批次 12");
        assert!(is_link_lost(&wrapped));
        assert!(!is_link_lost(&anyhow::anyhow!(
            "库连接已断（探活连续 3 次没回）：只是文字"
        )));
    }

    #[test]
    fn the_process_handle_in_unit_tests_never_probes() {
        let link = LinkHandle::process();
        assert_eq!(link.current().kind, LinkKind::Up);
        assert!(link.is_settled());
    }
}
