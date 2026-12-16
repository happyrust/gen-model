//! 对显式绑定的本地 SurrealDB 进程施加生产端背压。读数失效时放行，避免阻断恢复。
use super::Pressure;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessesToUpdate, System};

const MIB: usize = 1024 * 1024;
static LEVEL: AtomicUsize = AtomicUsize::new(0);
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<Option<Snapshot>> = Mutex::new(None);
static READY: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(serde::Serialize, Clone, Copy)]
struct Snapshot {
    pid: u32,
    phase: &'static str,
    limit_bytes: usize,
    rss_bytes: Option<usize>,
    footprint_bytes: Option<usize>,
    observed_bytes: Option<usize>,
    level_seconds: u64,
    below_threshold_samples: u8,
    peak_bytes: usize,
    level: usize,
    write_delay_ms: u64,
}

#[derive(Clone, Copy)]
struct Limits {
    startup: usize,
    steady: usize,
}
impl Limits {
    fn load() -> Self {
        fn mb(key: &str, fallback: usize) -> usize {
            std::env::var(key)
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|v| *v > 0)
                .unwrap_or(fallback)
        }
        let hard = mb("AIOS_SURREAL_HARD_LIMIT_MB", usize::MAX);
        Self::bounded(
            mb("AIOS_SURREAL_STARTUP_MB", 8192),
            mb("AIOS_SURREAL_STEADY_MB", 2048),
            hard,
        )
    }
    fn bounded(startup: usize, steady: usize, hard: usize) -> Self {
        let startup = startup.min(hard);
        let steady = steady.min(startup);
        Self {
            startup: startup.saturating_mul(MIB),
            steady: steady.saturating_mul(MIB),
        }
    }
    fn current(self, elapsed: Option<Duration>) -> (&'static str, usize) {
        match elapsed.map(|d| d.as_secs()) {
            None => ("startup", self.startup),
            Some(s) if s < 60 && self.startup > self.steady => (
                "cooldown",
                self.startup - ((self.startup - self.steady) / 60) * s as usize,
            ),
            _ => ("steady", self.steady),
        }
    }
}

// 原有快速恢复条件优先。若长期停在回差区，每 30 个连续低于入档线的
// 样本最多退一级。回到入档线立即取消计数，绝不在超预算时降档。
#[derive(Default)]
struct Feedback {
    pressure: Pressure,
    below: u8,
}
impl Feedback {
    fn update(&mut self, bytes: usize, limit: usize) {
        let pct = (bytes as u128 * 100 / limit as u128) as usize;
        let prior = self.pressure.level;
        self.pressure.update(pct);
        if self.pressure.level != prior || pct >= Pressure::THRESHOLDS[prior] {
            self.below = 0;
        } else {
            self.below += 1;
            if self.below == 30 {
                self.pressure.level -= 1;
                self.pressure.below = 0;
                self.below = 0;
            }
        }
    }
}

pub(crate) fn ready() {
    READY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Instant::now);
}

pub(crate) fn start() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let Some(pid) = std::env::var("AIOS_SURREAL_PID")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|p| *p > 0 && *p != std::process::id())
        else {
            return;
        };
        if !crate::options::store_mode().is_durable() {
            return;
        }
        let limits = Limits::load();
        tokio::spawn(monitor(pid, limits));
    });
}

async fn monitor(pid: u32, limits: Limits) {
    let mut system = System::new();
    let mut birth = None;
    let mut feedback = Feedback::default();
    let mut changed = Instant::now();
    let mut peak = 0;
    let mut previous = None;
    loop {
        let sampled = tokio::task::spawn_blocking(move || {
            let id = Pid::from_u32(pid);
            let found = system.refresh_processes(ProcessesToUpdate::Some(&[id]), true);
            let reading = system
                .process(id)
                .filter(|p| {
                    found == 1
                        && p.name()
                            .to_string_lossy()
                            .to_ascii_lowercase()
                            .starts_with("surreal")
                })
                .map(|p| {
                    #[cfg(target_os = "macos")]
                    let (rss, footprint) = {
                        let m = super::mac_memory(pid);
                        (m.rss, (m.private > 0).then_some(m.private))
                    };
                    #[cfg(not(target_os = "macos"))]
                    let (rss, footprint) = (p.memory() as usize, None::<usize>);
                    (p.start_time(), rss, footprint)
                });
            (system, reading)
        })
        .await;
        let Ok((returned, reading)) = sampled else {
            LEVEL.store(0, Relaxed);
            crate::surreal_retry::set_write_pace_ms(0);
            *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            break;
        };
        system = returned;
        let valid = reading.filter(|&(started, rss, foot)| {
            *birth.get_or_insert(started) == started && (rss > 0 || foot.is_some())
        });
        let observed = valid.map(|(_, rss, foot)| rss.max(foot.unwrap_or_default()));
        let elapsed = READY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed());
        let (phase, limit) = limits.current(elapsed);
        match observed {
            Some(bytes) => {
                peak = peak.max(bytes);
                feedback.update(bytes, limit);
            }
            None => feedback = Feedback::default(),
        }
        let level = feedback.pressure.level;
        LEVEL.store(level, Relaxed);
        crate::surreal_retry::set_write_pace_ms(delay(level));
        let transition = (phase, level, observed.is_some());
        if previous != Some(transition) {
            changed = Instant::now();
            log::info!(
                "surreal_memory pid={pid} phase={phase} bytes={observed:?} limit={limit} level={level}"
            );
            previous = Some(transition);
        }
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Snapshot {
            pid,
            phase,
            limit_bytes: limit,
            rss_bytes: valid.map(|(_, rss, _)| rss),
            footprint_bytes: valid.and_then(|(_, _, foot)| foot),
            observed_bytes: observed,
            level_seconds: changed.elapsed().as_secs(),
            below_threshold_samples: feedback.below,
            peak_bytes: peak,
            level,
            write_delay_ms: delay(level),
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn delay(level: usize) -> u64 {
    [0, 2, 10, 40, 100][level]
}

// 在 next_dispatch 之前检查，不冻结尚不能运行的任务。高压时保留一个慢速探测机会。
fn permits(level: usize, active: usize, slots: usize, since: Duration) -> bool {
    match level {
        0 => true,
        1 => active < slots.div_ceil(2),
        2 => active == 0,
        _ => active == 0 && since >= Duration::from_secs(if level == 3 { 2 } else { 10 }),
    }
}
static LAST: Mutex<Option<Instant>> = Mutex::new(None);
pub(crate) fn admits(active: usize, slots: usize) -> bool {
    let level = LEVEL.load(Relaxed);
    if level == 0 {
        return true;
    }
    let ok = permits(
        level,
        active,
        slots,
        LAST.lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(Duration::MAX, |t| t.elapsed()),
    );
    if !ok {
        DEFERRED.fetch_add(1, Relaxed);
    }
    ok
}
pub(crate) fn dispatched() {
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}
pub(crate) fn health() -> serde_json::Value {
    serde_json::json!({
        "sample": *STATE.lock().unwrap_or_else(|e| e.into_inner()),
        "paced_writes": crate::surreal_retry::paced_writes(),
        "deferred_dispatches": DEFERRED.load(Relaxed),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn budget_cools_only_after_startup() {
        let l = Limits {
            startup: 8192 * MIB,
            steady: 2048 * MIB,
        };
        assert_eq!(l.current(None), ("startup", 8192 * MIB));
        assert_eq!(
            l.current(Some(Duration::from_secs(60))),
            ("steady", 2048 * MIB)
        );
        let t = l.current(Some(Duration::from_secs(30))).1;
        assert!(t.abs_diff(5120 * MIB) < MIB);
    }
    #[test]
    fn pressure_limits_new_jobs_and_keeps_a_recovery_path() {
        assert!(permits(0, 3, 4, Duration::ZERO));
        assert!(!permits(1, 2, 4, Duration::ZERO));
        assert!(!permits(2, 1, 4, Duration::ZERO));
        assert!(!permits(4, 0, 4, Duration::from_secs(9)));
        assert!(permits(4, 0, 4, Duration::from_secs(10)));
        assert!(!permits(4, 1, 4, Duration::from_secs(60)));
        assert_eq!(delay(0), 0);
        assert!(delay(4) > delay(1));
    }

    #[test]
    fn lower_hard_limit_also_caps_initialization() {
        let l = Limits::bounded(8192, 2048, 1536);
        assert_eq!(l.current(None), ("startup", 1536 * MIB));
        assert_eq!(l.current(Some(Duration::ZERO)), ("steady", 1536 * MIB));
    }
    #[test]
    fn plateau_recovers_without_relaxing_at_the_entry_threshold() {
        let mut f = Feedback::default();
        f.update(2072, 2048);
        for _ in 0..29 {
            f.update(1933, 2048);
        }
        assert_eq!(f.pressure.level, 4);
        f.update(1946, 2048);
        assert_eq!(f.below, 0);
        for _ in 0..30 {
            f.update(1933, 2048);
        }
        assert_eq!(f.pressure.level, 3);
        for _ in 0..90 {
            f.update(1933, 2048);
        }
        assert_eq!(f.pressure.level, 3);
        for _ in 0..9 {
            f.update(1024, 2048);
        }
        assert_eq!(f.pressure.level, 0);
    }
    #[test]
    fn sustained_overload_never_releases() {
        let mut f = Feedback::default();
        for _ in 0..120 {
            f.update(2050, 2048);
        }
        assert_eq!(f.pressure.level, 4);
        assert_eq!(f.below, 0);
    }
}
