//! 进程读数用于观察任务边界。并发时只能解释进程趋势，不能归属到单个任务。
pub(crate) mod database;
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Default, Clone, Copy, Serialize)]
pub(crate) struct Memory {
    pub rss: usize,
    pub private: usize,
    pss: Option<usize>,
    private_dirty: Option<usize>,
}

#[cfg(target_os = "linux")]
pub(crate) fn native_memory() -> Memory {
    let mut m = Memory::default();
    if let Ok(data) = std::fs::read_to_string("/proc/self/smaps_rollup") {
        for line in data.lines() {
            let mut fields = line.split_whitespace();
            let key = fields.next();
            let Some(kb) = fields.next().and_then(|s| s.parse::<usize>().ok()) else {
                continue;
            };
            let bytes = kb.saturating_mul(1024);
            match key {
                Some("Rss:") => m.rss = bytes,
                Some("Pss:") => m.pss = Some(bytes),
                Some("Private_Dirty:") => {
                    m.private_dirty = Some(bytes);
                    m.private += bytes;
                }
                Some("Private_Clean:") => m.private += bytes,
                _ => (),
            }
        }
    }
    if m.rss == 0
        && let Ok(status) = std::fs::read_to_string("/proc/self/status")
    {
        m.rss = status
            .lines()
            .find_map(|l| {
                l.strip_prefix("VmRSS:")?
                    .split_whitespace()
                    .next()?
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or_default()
            * 1024;
    }
    m
}

#[cfg(target_os = "macos")]
pub(crate) fn native_memory() -> Memory {
    mac_memory(std::process::id())
}

#[cfg(target_os = "macos")]
fn mac_memory(pid: u32) -> Memory {
    // Darwin <sys/resource.h> rusage_info_v2, 固定的 V2 ABI。
    #[repr(C)]
    #[derive(Default)]
    struct Usage {
        uuid: [u8; 16],
        user: u64,
        system: u64,
        pkg_wakeups: u64,
        idle_wakeups: u64,
        pageins: u64,
        wired: u64,
        resident: u64,
        footprint: u64,
        start: u64,
        exit: u64,
        child_user: u64,
        child_system: u64,
        child_pkg: u64,
        child_idle: u64,
        child_pageins: u64,
        child_elapsed: u64,
        read: u64,
        written: u64,
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buf: *mut Usage) -> i32;
    }
    let mut info = Usage::default();
    // SAFETY: 指向本次调用独占且对齐的 V2 输出缓冲，系统不会保留指针。
    if unsafe { proc_pid_rusage(pid as i32, 2, &mut info) } != 0 {
        return Memory::default();
    }
    Memory {
        rss: info.resident as usize,
        private: info.footprint as usize,
        ..Default::default()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn native_memory() -> Memory {
    let (rss, private) = crate::process_diagnostics::process_memory();
    Memory {
        rss,
        private,
        ..Default::default()
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Default, Serialize, Clone)]
struct Heap {
    blocks_in_use: u32,
    size_in_use: usize,
    max_size_in_use: usize,
    size_allocated: usize,
}

#[cfg(target_os = "macos")]
fn heap() -> Heap {
    unsafe extern "C" {
        fn malloc_zone_statistics(zone: *mut std::ffi::c_void, stats: *mut Heap);
    }
    let mut stats = Heap::default();
    // Darwin 的空 zone 表示汇总所有 malloc 区。
    unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut stats) };
    stats
}

#[derive(Serialize, Clone)]
struct Sample {
    #[cfg(target_os = "macos")]
    heap: Heap,
    dbnum: u32,
    phase: &'static str,
    at_ms: i64,
    process: Memory,
    tree_entries: Option<usize>,
    root_cache_bytes: usize,
    registry_units: usize,
    writer_bytes: usize,
    input_dbnums: usize,
    element_cache_bytes: usize,
}

fn sample(dbnum: u32, phase: &'static str) -> Sample {
    let inputs = crate::model::source_inputs::generation_input_cache_footprint();
    let s = Sample {
        dbnum,
        phase,
        at_ms: chrono::Utc::now().timestamp_millis(),
        process: native_memory(),
        #[cfg(target_os = "macos")]
        heap: heap(),
        tree_entries: aios_core::room::room::GLOBAL_AABB_TREE
            .try_read()
            .ok()
            .map(|tree| tree.size()),
        root_cache_bytes: crate::model::root_set_cache::stats().approx_bytes,
        registry_units: crate::store_ops::task_registry::TaskRegistry::global()
            .retained_batch_units(),
        writer_bytes: crate::store_ops::persist_writer::queued_bytes(),
        input_dbnums: inputs.len(),
        element_cache_bytes: inputs.iter().map(|i| i.approx_bytes).sum(),
    };
    log::info!(
        "[dbnum-memory] {}",
        serde_json::to_string(&s).unwrap_or_default()
    );
    s
}

pub(crate) fn stage(dbnum: u32, phase: &'static str) {
    sample(dbnum, phase);
}

#[derive(Serialize, Clone)]
struct Report {
    begin: Sample,
    end: Sample,
    peak_rss: usize,
    delta_rss: i64,
    delta_private: i64,
}
static RECENT: Mutex<VecDeque<Report>> = Mutex::new(VecDeque::new());

/// 在外层批次或直连探针开始时创建，最后一份批次结果消费后再销毁。
#[must_use]
pub struct DbnumResourceScope {
    begin: Sample,
    peak: Arc<AtomicUsize>,
    sampler: tokio::task::JoinHandle<()>,
}

impl DbnumResourceScope {
    /// 需要在 Tokio 运行时内调用。
    pub fn start(dbnum: u32) -> Self {
        let begin = sample(dbnum, "task_begin");
        let peak = Arc::new(AtomicUsize::new(begin.process.rss));
        let watermark = peak.clone();
        let sampler = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                watermark.fetch_max(native_memory().rss, Ordering::Relaxed);
            }
        });
        Self {
            begin,
            peak,
            sampler,
        }
    }
}
impl Drop for DbnumResourceScope {
    fn drop(&mut self) {
        self.sampler.abort();
        let end = sample(self.begin.dbnum, "task_released");
        let report = Report {
            delta_rss: end.process.rss as i64 - self.begin.process.rss as i64,
            delta_private: end.process.private as i64 - self.begin.process.private as i64,
            peak_rss: self.peak.load(Ordering::Relaxed).max(end.process.rss),
            begin: self.begin.clone(),
            end,
        };
        let mut recent = RECENT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if recent.len() == 32 {
            recent.pop_front();
        }
        recent.push_back(report);
    }
}

pub(crate) fn recent() -> serde_json::Value {
    let reports = RECENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    serde_json::json!(reports)
}

static LIMIT: LazyLock<usize> = LazyLock::new(|| {
    std::env::var("AIOS_MEMORY_BUDGET_MB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(4096)
        .saturating_mul(1024 * 1024)
});
static ENFORCE: LazyLock<bool> =
    LazyLock::new(|| std::env::var("AIOS_MEMORY_ENFORCE").as_deref() == Ok("1"));

#[derive(Default)]
struct Pressure {
    level: usize,
    below: u8,
}
impl Pressure {
    const THRESHOLDS: [usize; 5] = [0, 65, 80, 90, 95];

    fn update(&mut self, pct: usize) {
        let thresholds = Self::THRESHOLDS;
        let target = thresholds.iter().rposition(|v| pct >= *v).unwrap_or(0);
        if target >= self.level {
            self.level = target;
            self.below = 0;
        } else if pct + 5 <= thresholds[self.level] {
            self.below += 1;
            if self.below >= 3 {
                self.level -= 1;
                self.below = 0;
            }
        } else {
            self.below = 0;
        }
    }
}

const STOP_DISPATCH_LEVEL: usize = 3;

/// 进程只有一个派发循环。notify_one 会保留排空队列与开始等待之间的恢复信号。
pub(crate) struct DispatchPressure {
    level: AtomicUsize,
    resumed: tokio::sync::Notify,
}

impl DispatchPressure {
    const fn new() -> Self {
        Self {
            level: AtomicUsize::new(0),
            resumed: tokio::sync::Notify::const_new(),
        }
    }

    fn publish(&self, level: usize, enforce: bool) {
        let old = self.level.swap(level, Ordering::Release);
        if enforce && old >= STOP_DISPATCH_LEVEL && level < STOP_DISPATCH_LEVEL {
            self.resumed.notify_one();
        }
    }

    fn level(&self) -> usize {
        self.level.load(Ordering::Acquire)
    }

    fn permits(&self, enforce: bool) -> bool {
        !enforce || self.level() < STOP_DISPATCH_LEVEL
    }

    pub(crate) async fn resumed(&self) {
        self.resumed.notified().await;
    }
}

pub(crate) static DISPATCH_PRESSURE: DispatchPressure = DispatchPressure::new();

pub(crate) fn workers(n: usize) -> usize {
    if *ENFORCE && DISPATCH_PRESSURE.level() >= 2 {
        n.div_ceil(2)
    } else {
        n
    }
}
pub(crate) fn budget() -> serde_json::Value {
    serde_json::json!({"limit_bytes":*LIMIT,"enforce":*ENFORCE,"level":DISPATCH_PRESSURE.level(),
        "surrealdb":database::health(),"queue":crate::store_ops::persist_writer::queue_stats(),"process":native_memory()})
}

pub(crate) fn start_monitor() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        if crate::options::model_generation_input_max_dbnums() == 0 {
            log::warn!("model_generation_input_max_dbnums=0，生成输入缓存未设置库数上限");
        }
        tokio::spawn(async {
            let mut state = Pressure::default();
            let mut critical = 0u64;
            loop {
                let m = native_memory();
                let bytes = if m.private > 0 { m.private } else { m.rss };
                let old = state.level;
                state.update(
                    bytes
                        .saturating_mul(100)
                        .checked_div(*LIMIT)
                        .unwrap_or_default(),
                );
                DISPATCH_PRESSURE.publish(state.level, *ENFORCE);
                if state.level == 4 {
                    critical += 1;
                } else {
                    critical = 0;
                }
                if critical == 60 {
                    log::warn!("memory_budget_exhausted bytes={bytes}");
                }
                if *ENFORCE && state.level > old {
                    tokio::task::spawn_blocking(|| {
                        crate::model::root_set_cache::trim();
                        crate::model::mesh_store::forget_canonical_plant_mesh_cache();
                        crate::model::mesh_store::invalidate_verified_mesh_cache();
                    })
                    .await
                    .ok();
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    });
}
pub(crate) fn may_dispatch() -> bool {
    start_monitor();
    DISPATCH_PRESSURE.permits(*ENFORCE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn dispatch_recovery_is_buffered_and_only_fires_on_an_enforced_reopening() {
        let gate = DispatchPressure::new();
        gate.publish(4, true);
        assert!(!gate.permits(true));
        assert!(gate.permits(false));
        gate.publish(3, true);
        assert!(!gate.permits(true));
        assert!(futures::poll!(Box::pin(gate.resumed())).is_pending());

        // 在 worker 等待之前恢复，也能立即取到一次通知。
        gate.publish(2, true);
        gate.publish(1, true);
        assert!(gate.permits(true));
        assert!(futures::poll!(Box::pin(gate.resumed())).is_ready());
        let mut waiting = Box::pin(gate.resumed());
        assert!(futures::poll!(&mut waiting).is_pending());
        gate.publish(4, false);
        gate.publish(0, false);
        assert!(futures::poll!(&mut waiting).is_pending());
        gate.publish(3, true);
        gate.publish(2, true);
        assert!(futures::poll!(&mut waiting).is_ready());
    }

    #[test]
    fn pressure_requires_three_consecutive_samples_below_margin() {
        let mut p = Pressure::default();
        p.update(95);
        assert_eq!(p.level, 4);
        for v in [90, 90, 91, 89, 89] {
            p.update(v);
        }
        assert_eq!(p.level, 4);
        p.update(90);
        assert_eq!(p.level, 3);
        for _ in 0..9 {
            p.update(59);
        }
        assert_eq!(p.level, 0);
    }
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn live_process_has_resident_pages() {
        assert!(native_memory().rss > 0);
    }
}
