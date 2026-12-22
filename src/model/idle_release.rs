//! 算完就释放：生成闲下来之后，把生成用的内存还回去（方案 2026-12-01 的 D2 / D3）。
//! # 为什么
//! 2026-11-30 实测（服务形态，AMS 7997 最大的 SITE 重新生成一次）：进程 1163 MB → 1816 MB，其中元素缓存
//! 自上一次释放以来有生成用过输入（[`note_generation_use`]），并且已经连着 [`IDLE_RELEASE_SECONDS_ENV`]
//! 这么久（缺省 [`DEFAULT_IDLE_RELEASE_SECONDS`] 秒）没有再用、没有人攥着 [`hold`]（页面上的范围生成）、几何闸上
//! 3. 让分配器把空出来的页还给系统（[`return_freed_memory_to_system`]）。
//! 写 `AIOS_MODEL_IDLE_RELEASE_SECONDS=0` 关掉，就与没有这个模块时逐位相同。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

/// 环境变量名：生成闲多少秒之后释放。`0` = 不释放。
pub const IDLE_RELEASE_SECONDS_ENV: &str = "AIOS_MODEL_IDLE_RELEASE_SECONDS";

/// 缺省闲 30 秒就放。方案的验收线是「算完 60 秒内回到生成前的 1.15 倍以内」，留一半余量；
pub const DEFAULT_IDLE_RELEASE_SECONDS: u64 = 30;

/// 环境变量名：释放时 overlay 收到多少根。`0` = 不动 overlay，缺省 2000 根。
pub const IDLE_OVERLAY_ROOTS_ENV: &str = "AIOS_MODEL_IDLE_OVERLAY_ROOTS";

/// 环境变量名：释放时连目录闭包缓存（`model_domain::cata_closure` 的全局解析缓存）的条目一起放。
/// 缺省不放，与没有这个开关时逐位相同。
pub const IDLE_RELEASE_CLOSURE_CACHE_ENV: &str = "AIOS_MODEL_IDLE_RELEASE_CLOSURE_CACHE";

/// 多久看一眼。
const TICK: Duration = Duration::from_secs(1);

/// 取值规则：`1` / `true` / `yes` / `on`（不分大小写）→ 放；其余（含没设）→ 不放。
fn idle_release_closure_cache_from(raw: Option<&str>) -> bool {
    raw.map(str::trim).is_some_and(|raw| {
        ["1", "true", "yes", "on"]
            .iter()
            .any(|on| raw.eq_ignore_ascii_case(on))
    })
}

/// 取值规则：没设、空白、认不出的值 → 缺省；`0` → 不释放。
fn idle_seconds_from(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_RELEASE_SECONDS)
}

/// 取值规则：没设、空白、认不出的值 → 2000 根，显式 `0` → 不动 overlay。
fn idle_overlay_roots_from(raw: Option<&str>) -> usize {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<usize>().ok())
        .unwrap_or(2000)
}

/// `(闲多少秒放, overlay 收到多少根)`。进程启动后读一次。
fn configured() -> (u64, usize) {
    static CONFIGURED: OnceLock<(u64, usize)> = OnceLock::new();
    *CONFIGURED.get_or_init(|| {
        (
            idle_seconds_from(std::env::var(IDLE_RELEASE_SECONDS_ENV).ok().as_deref()),
            idle_overlay_roots_from(std::env::var(IDLE_OVERLAY_ROOTS_ENV).ok().as_deref()),
        )
    })
}

/// 释放时放不放目录闭包缓存。进程启动后读一次。
fn configured_closure_cache() -> bool {
    static CONFIGURED: OnceLock<bool> = OnceLock::new();
    *CONFIGURED.get_or_init(|| {
        idle_release_closure_cache_from(std::env::var(IDLE_RELEASE_CLOSURE_CACHE_ENV).ok().as_deref())
    })
}

/// 目录闭包缓存放掉了多少（放之前量的；条数与程序自己记账的字节数，不是 RSS）。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct ClosureCacheReleased {
    pub entries: usize,
    pub bytes: usize,
}

/// 一次释放放掉了什么（`/health.model_cache.idle_release.last`）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IdleRelease {
    /// 释放的时刻（UTC，RFC 3339）。
    pub at: String,
    /// 释放之前已经闲了多久。
    pub idle_ms: u64,
    /// 放掉了几份生成输入（一库一份）。
    pub generation_inputs: usize,
    /// 这几份的元素缓存里有多少条解析记录、估算多少字节（放之前量的）。
    pub element_cache_entries: usize,
    pub element_cache_bytes: usize,
    /// overlay 逐出了几根（没让动就是 0）。
    pub overlay_roots_evicted: usize,
    /// 目录闭包缓存放掉了多少；开关没开时是 `None`，也不出现在 JSON 里（与没有这个开关时逐位相同）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closure_cache: Option<ClosureCacheReleased>,
    /// 进程私有内存：放之前、放之后（MB；平台读不到时是 0）。
    pub commit_before_mb: u64,
    pub commit_after_mb: u64,
    /// 这一段（上一次释放之后到这一次释放）见到的最高私有内存（MB，每秒采一次）。
    pub peak_commit_mb: u64,
    /// 释放本身用了多久。
    pub elapsed_ms: u64,
}

/// `/health.model_cache.idle_release`。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct IdleReleaseSnapshot {
    /// 闲多少秒放；`0` = 关着。
    pub idle_seconds: u64,
    /// 释放时 overlay 收到多少根；`0` = 不动。
    pub overlay_roots: usize,
    /// 释放时连目录闭包缓存一起放（`AIOS_MODEL_IDLE_RELEASE_CLOSURE_CACHE`）；关着时不出现在 JSON 里。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub closure_cache: bool,
    /// 自上一次释放以来有没有生成用过输入：`true` = 闲够了就会放。
    pub armed: bool,
    /// 自上一次释放以来见到的最高私有内存（MB，每秒采一次；没在记的时候是 0）。
    pub peak_commit_mb: u64,
    /// 进程起来以来放过几次。
    pub releases_total: u64,
    /// 最近一次释放。
    pub last: Option<IdleRelease>,
}

/// 看时间用的那本账。纯状态机：时刻、忙闲、内存读数都由调用方给，单测不用等真的钟。
#[derive(Debug, Default)]
struct Watch {
    /// 自上一次释放以来，最近一次有生成用到输入的时刻。`None` = 没有过，没有东西可放。
    last_use: Option<Instant>,
    /// 最近一次看见「还在忙」的时刻。
    last_busy: Option<Instant>,
    /// 自上一次释放以来见到的最高私有内存（字节）。
    peak_commit: usize,
    releases: u64,
    last: Option<IdleRelease>,
}

impl Watch {
    fn note_use(&mut self, now: Instant) {
        self.last_use = Some(now);
    }

    /// 看一眼。回 `Some((闲了多久, 这一段的峰值))` = 现在该放，同时把「有东西可放」的记号摘掉——
    fn tick(
        &mut self,
        now: Instant,
        busy: bool,
        commit: usize,
        idle_for: Duration,
    ) -> Option<(Duration, usize)> {
        let last_use = self.last_use?;
        self.peak_commit = self.peak_commit.max(commit);
        if busy {
            self.last_busy = Some(now);
            return None;
        }
        let quiet_since = self.last_busy.map_or(last_use, |busy| busy.max(last_use));
        let idle = now.saturating_duration_since(quiet_since);
        if idle < idle_for {
            return None;
        }
        self.last_use = None;
        self.last_busy = None;
        Some((idle, std::mem::take(&mut self.peak_commit)))
    }

    fn record(&mut self, release: IdleRelease) {
        self.releases += 1;
        self.last = Some(release);
    }
}

fn watch() -> MutexGuard<'static, Watch> {
    static WATCH: OnceLock<Mutex<Watch>> = OnceLock::new();
    WATCH
        .get_or_init(|| Mutex::new(Watch::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 此刻有几段活攥着 [`hold`]。
static HOLDS: AtomicUsize = AtomicUsize::new(0);

/// [`hold`] 的凭证：攥着期间不释放，丢掉即归还。
pub(crate) struct ActivityHold(());

/// 一段要用生成输入的活开工了，但中途有一长段既不过几何闸、也没有根在等落库：攥着返回值期间不释放。
pub(crate) fn hold() -> ActivityHold {
    HOLDS.fetch_add(1, Ordering::AcqRel);
    ActivityHold(())
}

impl Drop for ActivityHold {
    fn drop(&mut self) {
        HOLDS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 有生成用到了生成输入：记下时刻，看时间的任务没起就起。每次生成开头调一次，只有一把短锁。
pub(crate) fn note_generation_use() {
    if configured().0 == 0 {
        return;
    }
    watch().note_use(Instant::now());
    ensure_watcher();
}

/// 看时间的任务没在跑就起一个。当下不在运行时里（同步的工具路径）就先不起，下一次从运行时里调到再起；
fn ensure_watcher() {
    static WATCHER: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);
    let mut slot = WATCHER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.as_ref().is_some_and(|task| !task.is_finished()) {
        return;
    }
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        *slot = Some(runtime.spawn(watch_loop()));
    }
}

async fn watch_loop() {
    let (idle_seconds, overlay_roots) = configured();
    let release_closure_cache = configured_closure_cache();
    let idle_for = Duration::from_secs(idle_seconds);
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if watch().last_use.is_none() {
            continue;
        }
        let busy = busy_now();
        let commit = commit_bytes();
        let due = watch().tick(Instant::now(), busy, commit, idle_for);
        let Some((idle, peak_commit)) = due else {
            continue;
        };
        let released = tokio::task::spawn_blocking(move || {
            release(idle, peak_commit, overlay_roots, release_closure_cache)
        })
        .await;
        match released {
            Ok(release) => {
                let closure_note = release.closure_cache.map_or_else(String::new, |closure| {
                    format!(
                        "；目录闭包缓存放掉 {} 条，记账 {} 字节（约 {} MB）",
                        closure.entries,
                        closure.bytes,
                        closure.bytes >> 20
                    )
                });
                println!(
                    "[model-idle-release] 生成闲了 {:.0} 秒：放掉生成输入 {} 份（元素缓存 {} 条，约 {} MB），\
                     overlay 逐出 {} 根；进程私有内存 {} → {} MB（这一段的峰值 {} MB），耗时 {} ms{}",
                    release.idle_ms as f64 / 1000.0,
                    release.generation_inputs,
                    release.element_cache_entries,
                    release.element_cache_bytes >> 20,
                    release.overlay_roots_evicted,
                    release.commit_before_mb,
                    release.commit_after_mb,
                    release.peak_commit_mb,
                    release.elapsed_ms,
                    closure_note,
                );
                watch().record(release);
            }
            Err(error) => log::warn!("model idle release did not finish: {error}"),
        }
    }
}

/// 还有没有在用生成内存的活：攥着 [`hold`] 的，几何闸上在算或在等的，正在跑的数据批次任务，写后台还等着
/// （7997 的输入，约 690 MB 的元素缓存；初始化自己还握着它，内存没有降下来）。
fn busy_now() -> bool {
    if HOLDS.load(Ordering::Acquire) > 0 {
        return true;
    }
    let gate = crate::store_ops::concurrency::snapshot();
    if gate.active > 0 || gate.waiting > 0 {
        return true;
    }
    if crate::store_ops::task_registry::TaskRegistry::global().has_running_data_batch() {
        return true;
    }
    let write_behind = crate::model::write_behind::snapshot();
    write_behind.pending_unique_roots > write_behind.blocked_roots
}

/// 进程私有内存（字节）；平台读不到时是 0。
fn commit_bytes() -> usize {
    crate::process_diagnostics::process_memory().1
}

fn release(
    idle: Duration,
    peak_commit: usize,
    overlay_roots: usize,
    release_closure_cache: bool,
) -> IdleRelease {
    let started = Instant::now();
    let commit_before = commit_bytes();
    let inputs = crate::model::source_inputs::forget_all_generation_inputs();
    let _canonical_cleared = crate::model::mesh_store::forget_canonical_plant_mesh_cache();
    let _verified_cleared = crate::model::mesh_store::invalidate_verified_mesh_cache();
    let overlay_roots_evicted = if overlay_roots > 0 && crate::options::store_mode().is_durable() {
        crate::model::memory_store::ModelMemoryStore::global()
            .enforce_root_limit(overlay_roots, crate::options::room_membership())
            .evicted
    } else {
        0
    };
    let closure_cache = release_closure_cache.then(|| {
        let (entries, bytes) = crate::model_domain::cata_closure::release_closure_cache_entries();
        ClosureCacheReleased { entries, bytes }
    });
    return_freed_memory_to_system();
    let commit_after = commit_bytes();
    crate::memory_accounting::stage(0,"idle_released");
    IdleRelease {
        at: chrono::Utc::now().to_rfc3339(),
        idle_ms: idle.as_millis() as u64,
        generation_inputs: inputs.inputs,
        element_cache_entries: inputs.parsed_entries,
        element_cache_bytes: inputs.approx_bytes,
        overlay_roots_evicted,
        closure_cache,
        commit_before_mb: (commit_before >> 20) as u64,
        commit_after_mb: (commit_after >> 20) as u64,
        peak_commit_mb: (peak_commit.max(commit_before) >> 20) as u64,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

/// 让分配器把空出来的页还给系统。
#[cfg(windows)]
fn return_freed_memory_to_system() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessHeap() -> *mut core::ffi::c_void;
        fn HeapCompact(heap: *mut core::ffi::c_void, flags: u32) -> usize;
    }
    // SAFETY: 进程默认堆的句柄在进程存活期间一直有效；`HeapCompact` 只整理系统自己的堆结构，
    // flags = 0（照常加锁），不碰本进程的任何 Rust 对象。
    unsafe {
        HeapCompact(GetProcessHeap(), 0);
    }
}

#[cfg(not(windows))]
fn return_freed_memory_to_system() {}

/// `/health.model_cache.idle_release` 的读数。
pub fn snapshot() -> IdleReleaseSnapshot {
    let (idle_seconds, overlay_roots) = configured();
    let watch = watch();
    IdleReleaseSnapshot {
        idle_seconds,
        overlay_roots,
        closure_cache: configured_closure_cache(),
        armed: watch.last_use.is_some(),
        peak_commit_mb: (watch.peak_commit >> 20) as u64,
        releases_total: watch.releases,
        last: watch.last.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_release_defaults_to_thirty_seconds_and_leaves_the_overlay_alone() {
        assert_eq!(IDLE_RELEASE_SECONDS_ENV, "AIOS_MODEL_IDLE_RELEASE_SECONDS");
        assert_eq!(IDLE_OVERLAY_ROOTS_ENV, "AIOS_MODEL_IDLE_OVERLAY_ROOTS");
        for unset in [None, Some(""), Some("  "), Some("soon"), Some("-5")] {
            assert_eq!(idle_seconds_from(unset), 30, "{unset:?}");
            assert_eq!(idle_overlay_roots_from(unset), 2000, "{unset:?}");
        }
        assert_eq!(idle_seconds_from(Some("0")), 0, "0 = 不释放");
        assert_eq!(idle_seconds_from(Some(" 120 ")), 120);
        assert_eq!(idle_overlay_roots_from(Some("0")), 0);
        assert_eq!(idle_overlay_roots_from(Some("4096")), 4096);
    }

    #[test]
    fn the_closure_cache_switch_is_off_unless_asked_and_off_leaves_health_unchanged() {
        assert_eq!(IDLE_RELEASE_CLOSURE_CACHE_ENV, "AIOS_MODEL_IDLE_RELEASE_CLOSURE_CACHE");
        for off in [None, Some(""), Some(" "), Some("0"), Some("false"), Some("off"), Some("2")] {
            assert!(!idle_release_closure_cache_from(off), "{off:?}");
        }
        for on in [Some("1"), Some(" true "), Some("YES"), Some("On")] {
            assert!(idle_release_closure_cache_from(on), "{on:?}");
        }

        // 关着：读数与 a3e5329a 的字段集逐个相同，新字段不出现。
        let release = IdleRelease {
            at: "t".into(),
            idle_ms: 1,
            generation_inputs: 1,
            element_cache_entries: 2,
            element_cache_bytes: 3,
            overlay_roots_evicted: 0,
            closure_cache: None,
            commit_before_mb: 4,
            commit_after_mb: 5,
            peak_commit_mb: 6,
            elapsed_ms: 7,
        };
        let keys = |value: serde_json::Value| -> Vec<String> {
            value.as_object().expect("object").keys().cloned().collect()
        };
        let mut off = keys(serde_json::to_value(&release).unwrap());
        off.sort();
        let mut baseline: Vec<String> = [
            "at", "idle_ms", "generation_inputs", "element_cache_entries", "element_cache_bytes",
            "overlay_roots_evicted", "commit_before_mb", "commit_after_mb", "peak_commit_mb", "elapsed_ms",
        ]
        .map(String::from)
        .to_vec();
        baseline.sort();
        assert_eq!(off, baseline);
        let snapshot = IdleReleaseSnapshot {
            idle_seconds: 30,
            overlay_roots: 0,
            closure_cache: false,
            armed: false,
            peak_commit_mb: 0,
            releases_total: 0,
            last: None,
        };
        let mut snap = keys(serde_json::to_value(&snapshot).unwrap());
        snap.sort();
        assert_eq!(
            snap,
            ["armed", "idle_seconds", "last", "overlay_roots", "peak_commit_mb", "releases_total"]
        );

        // 开着：条数与记账字节数都在。
        let on = serde_json::to_value(IdleRelease {
            closure_cache: Some(ClosureCacheReleased { entries: 8, bytes: 9 }),
            ..release
        })
        .unwrap();
        assert_eq!(on["closure_cache"], serde_json::json!({ "entries": 8, "bytes": 9 }));
        let on = serde_json::to_value(IdleReleaseSnapshot { closure_cache: true, ..snapshot }).unwrap();
        assert_eq!(on["closure_cache"], serde_json::json!(true));
    }

    #[test]
    fn the_closure_cache_is_only_touched_when_the_switch_is_on() {
        let this = include_str!("idle_release.rs").replace("\r\n", "\n");
        let release = this
            .split_once("\nfn release(")
            .expect("release")
            .1
            .split_once("\n}\n")
            .expect("release end").0;
        assert!(
            release.contains("release_closure_cache.then(|| {"),
            "闭包缓存只在开关开着时放：{release}"
        );
        assert_eq!(release.matches("release_closure_cache_entries()").count(), 1);
    }

    #[test]
    fn nothing_is_released_until_a_generation_has_used_an_input() {
        let start = Instant::now();
        let mut watch = Watch::default();
        let later = start + Duration::from_secs(3600);
        assert_eq!(
            watch.tick(later, false, 5 << 20, Duration::from_secs(30)),
            None
        );
        assert_eq!(watch.peak_commit, 0);
    }

    #[test]
    fn the_release_fires_once_after_the_last_use_and_the_last_busy_tick_are_both_old_enough() {
        let idle_for = Duration::from_secs(30);
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut watch = Watch::default();
        watch.note_use(at(0));

        assert_eq!(watch.tick(at(10), true, 900 << 20, idle_for), None);
        assert_eq!(watch.tick(at(40), true, 1800 << 20, idle_for), None);
        assert_eq!(watch.tick(at(69), false, 1700 << 20, idle_for), None);
        watch.note_use(at(69));
        assert_eq!(watch.tick(at(98), false, 1700 << 20, idle_for), None);
        assert_eq!(
            watch.tick(at(99), false, 1600 << 20, idle_for),
            Some((Duration::from_secs(30), 1800 << 20))
        );
        assert_eq!(watch.tick(at(500), false, 1200 << 20, idle_for), None);
        assert_eq!(watch.peak_commit, 0);

        watch.note_use(at(600));
        assert_eq!(watch.tick(at(629), false, 1300 << 20, idle_for), None);
        assert_eq!(
            watch.tick(at(630), false, 1250 << 20, idle_for),
            Some((Duration::from_secs(30), 1300 << 20))
        );
    }

    #[test]
    fn a_hold_counts_as_busy_until_it_is_dropped() {
        let before = HOLDS.load(Ordering::Acquire);
        let first = hold();
        let second = hold();
        assert_eq!(HOLDS.load(Ordering::Acquire), before + 2);
        drop(first);
        assert_eq!(HOLDS.load(Ordering::Acquire), before + 1);
        drop(second);
        assert_eq!(HOLDS.load(Ordering::Acquire), before);

        let on_demand = include_str!("../runtime_exec/on_demand_model.rs").replace("\r\n", "\n");
        let scope = on_demand
            .split_once("\n    async fn regenerate_scope(")
            .expect("regenerate_scope").1;
        let held = scope
            .find("let _generating = crate::model::idle_release::hold();")
            .expect("范围生成攥着凭证");
        let clear = scope.find("self.clear_model_scope(").expect("先删");
        assert!(held < clear);
    }

    #[test]
    fn every_generation_notes_its_use_and_the_release_drops_before_it_compacts() {
        let service = include_str!("service/input_cache.rs").replace("\r\n", "\n");
        let lookup = service
            .split_once("fn generation_input(\n")
            .expect("generation_input")
            .1
            .split_once("\n}\n")
            .expect("generation_input end").0;
        let noted = lookup
            .find("crate::model::idle_release::note_generation_use();")
            .expect("取生成输入先记一笔");
        let cached = lookup
            .find("lookup_current_cached(cache, &key,")
            .expect("查缓存");
        assert!(noted < cached, "{lookup}");

        let this = include_str!("idle_release.rs").replace("\r\n", "\n");
        let release = this
            .split_once("\nfn release(")
            .expect("release")
            .1
            .split_once("\n}\n")
            .expect("release end").0;
        let forget = release
            .find("forget_all_generation_inputs()")
            .expect("放掉生成输入");
        let overlay = release.find(".enforce_root_limit(").expect("收 overlay");
        let compact = release
            .find("return_freed_memory_to_system();")
            .expect("退页");
        assert!(forget < overlay && overlay < compact, "{release}");
        assert!(
            release.contains("overlay_roots > 0 && crate::options::store_mode().is_durable()"),
            "不让动、或者 overlay 是唯一一份（内嵌库）时不收"
        );
        let busy = this
            .split_once("\nfn busy_now() -> bool {")
            .expect("busy_now")
            .1
            .split_once("\n}\n")
            .expect("busy_now end").0;
        for asked in [
            "HOLDS.load(Ordering::Acquire) > 0",
            "gate.active > 0 || gate.waiting > 0",
            "TaskRegistry::global().has_running_data_batch()",
            "write_behind.pending_unique_roots > write_behind.blocked_roots",
        ] {
            assert!(busy.contains(asked), "{asked}");
        }
    }
}
