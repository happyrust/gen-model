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
static DELAYS: AtomicU64 = AtomicU64::new(0);
static DEFERRED: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<Option<Snapshot>> = Mutex::new(None);
static READY: Mutex<Option<Instant>> = Mutex::new(None);

#[derive(serde::Serialize, Clone, Copy)]
struct Snapshot {
    pid: u32,
    phase: &'static str,
    limit_bytes: usize,
    observed_bytes: Option<usize>,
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
        let startup = mb("AIOS_SURREAL_STARTUP_MB", 8192).min(hard);
        let steady = mb("AIOS_SURREAL_STEADY_MB", 2048).min(startup);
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
    let mut pressure = Pressure::default();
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
                    let bytes = {
                        let m = super::mac_memory(pid);
                        m.rss.max(m.private)
                    };
                    #[cfg(not(target_os = "macos"))]
                    let bytes = p.memory() as usize;
                    (p.start_time(), bytes)
                });
            (system, reading)
        })
        .await;
        let Ok((returned, reading)) = sampled else {
            LEVEL.store(0, Relaxed);
            *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            break;
        };
        system = returned;
        let observed = reading.and_then(|(started, bytes)| {
            (*birth.get_or_insert(started) == started && bytes > 0).then_some(bytes)
        });
        let elapsed = READY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|t| t.elapsed());
        let (phase, limit) = limits.current(elapsed);
        match observed {
            Some(bytes) => {
                peak = peak.max(bytes);
                pressure.update(bytes.saturating_mul(100) / limit);
            }
            None => pressure = Pressure::default(),
        }
        let level = pressure.level;
        LEVEL.store(level, Relaxed);
        let transition = (phase, level, observed.is_some());
        if previous != Some(transition) {
            log::info!(
                "surreal_memory pid={pid} phase={phase} bytes={observed:?} limit={limit} level={level}"
            );
            previous = Some(transition);
        }
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Snapshot {
            pid,
            phase,
            limit_bytes: limit,
            observed_bytes: observed,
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

pub(crate) async fn pace_write() {
    let ms = delay(LEVEL.load(Relaxed));
    if ms > 0 {
        DELAYS.fetch_add(1, Relaxed);
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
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
        "paced_writes": DELAYS.load(Relaxed),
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
}
