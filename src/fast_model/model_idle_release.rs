//! 算完就释放：生成闲下来之后，把生成用的内存还回去（方案 2026-12-01 的 D2 / D3）。
//!
//! # 为什么
//!
//! 生成一遍之后进程里留着三样东西：生成输入缓存（每库一份 `DbSet`，连同它的池级元素缓存和整库索引）、
//! 进程内模型投影 overlay、分配器手里空出来却没还给系统的页。ADR-082 / ADR-084 给前两样各设了**上限**
//! （元素数、库数、根数），管的是「最多长到多大」；没有任何一处管「不用了什么时候放」。
//!
//! 2026-11-30 实测（服务形态，AMS 7997 最大的 SITE 重新生成一次）：进程 1163 MB → 1816 MB，其中元素缓存
//! 15.7 MB → 479 MB，overlay 1.9 MB → 52.8 MB；之后空闲两个多小时，私有内存还是 1781 MB。
//!
//! # 做什么
//!
//! 自上一次释放以来有生成用过输入（[`note_generation_use`]），并且已经连着 [`IDLE_RELEASE_SECONDS_ENV`]
//! 这么久（缺省 [`DEFAULT_IDLE_RELEASE_SECONDS`] 秒）没有再用、没有人攥着 [`hold`]（页面上的范围生成）、几何闸上
//! 没有在算的也没有在等的、没有数据批次任务在跑（初始化 / 增量 / ModelOnly）、写后台没有待落库的根，就释放一次：
//!
//! 1. 生成输入缓存整份放掉（`e3d_model_service::forget_all_generation_inputs`）。还握着它的调用方照旧用完；
//!    下一次生成从文件重开（产物逐字不变，与 ADR-084 按库数逐出同一口径）。
//! 2. 内核运算复用记着的结果全部放掉（`e3d_model::csg::forget_memo`；它自己的上限是 50 万个三角形，约 100 MB）。
//!    之后的运算照常现算、现记，产物不变。
//! 3. overlay 收到 [`IDLE_OVERLAY_ROOTS_ENV`] 根（缺省 `0` = 不动）。只逐已经落库、与回执逐字相符的根
//!    （`ModelMemoryStore::enforce_root_limit`，与 d-149 那道闸同一个候选集），逐出之后页面读它走库上冷读。
//!    缺省不动：overlay 是页面看模型快的原因，一根约 14 KB，量级比元素缓存小一个数量级。
//! 4. 让分配器把空出来的页还给系统（[`return_freed_memory_to_system`]）。
//!
//! # 与 ADR-082 / ADR-084 的关系
//!
//! 那两份决定当时不做「每窗收尾无条件释放」：连着的数据窗口每次都要重开文件、重新读元素。这里按**空闲时间**放，
//! 连着的窗口够不到这条线；真闲下来之后的第一次生成要重新读一遍元素，这是换回那几百 MB 的代价。
//! 写 `AIOS_MODEL_IDLE_RELEASE_SECONDS=0` 关掉，就与没有这个模块时逐位相同。
//!
//! # 谁在看时间
//!
//! 一个常驻的小任务（[`ensure_watcher`]，第一次有生成用到输入时才起），每秒看一眼：没有东西可放就什么都不读；
//! 有，就读一次几何闸与写后台的账、记一次进程私有内存（给 `/health` 的峰值那一格）。释放本身在阻塞线程上做——
//! 放掉几十万条元素缓存是成百毫秒的活，不占运行时的线程。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

/// 环境变量名：生成闲多少秒之后释放。`0` = 不释放。
pub const IDLE_RELEASE_SECONDS_ENV: &str = "AIOS_MODEL_IDLE_RELEASE_SECONDS";

/// 缺省闲 30 秒就放。方案的验收线是「算完 60 秒内回到生成前的 1.15 倍以内」，留一半余量；
/// 数据窗口连着来的时候两窗之间到不了 30 秒，够不到这条线。
pub const DEFAULT_IDLE_RELEASE_SECONDS: u64 = 30;

/// 环境变量名：释放时 overlay 收到多少根。`0`（缺省）= 不动 overlay。
pub const IDLE_OVERLAY_ROOTS_ENV: &str = "AIOS_MODEL_IDLE_OVERLAY_ROOTS";

/// 多久看一眼。
const TICK: Duration = Duration::from_secs(1);

/// 取值规则：没设、空白、认不出的值 → 缺省；`0` → 不释放。
fn idle_seconds_from(raw: Option<&str>) -> u64 {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_RELEASE_SECONDS)
}

/// 取值规则：没设、空白、认不出的值、`0` → 不动 overlay。
fn idle_overlay_roots_from(raw: Option<&str>) -> usize {
    raw.map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<usize>().ok())
        .unwrap_or(0)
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
    /// 内核运算复用（e3d-model `csg::memo`）放掉了几个记着的结果、合计多少个三角形（放之前量的）。
    pub csg_memo_results: usize,
    pub csg_memo_triangles: usize,
    /// overlay 逐出了几根（没让动就是 0）。
    pub overlay_roots_evicted: usize,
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
    /// 下一次有生成用到输入才重新挂上。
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
///
/// 页面上对一个范围强制重新生成就是这样：先删要二十多秒，这期间上一次生成用过的输入看起来已经闲了；
/// 没有这枚凭证，输入会在先删的中途被放掉（2026-12-01 实测发生过），紧接着的生成又得从文件重开一份。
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
/// 起它的那个运行时收了，任务跟着没了，下一次调到会重起。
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
        let released =
            tokio::task::spawn_blocking(move || release(idle, peak_commit, overlay_roots)).await;
        match released {
            Ok(release) => {
                println!(
                    "[model-idle-release] 生成闲了 {:.0} 秒：放掉生成输入 {} 份（元素缓存 {} 条，约 {} MB），\
                     overlay 逐出 {} 根；进程私有内存 {} → {} MB（这一段的峰值 {} MB），耗时 {} ms",
                    release.idle_ms as f64 / 1000.0,
                    release.generation_inputs,
                    release.element_cache_entries,
                    release.element_cache_bytes >> 20,
                    release.overlay_roots_evicted,
                    release.commit_before_mb,
                    release.commit_after_mb,
                    release.peak_commit_mb,
                    release.elapsed_ms,
                );
                watch().record(release);
            }
            Err(error) => log::warn!("model idle release did not finish: {error}"),
        }
    }
}

/// 还有没有在用生成内存的活：攥着 [`hold`] 的，几何闸上在算或在等的，正在跑的数据批次任务，写后台还等着
/// 落库的根（卡死不再重试的不算，它们等的是人，不该让内存一直陪着）。
///
/// 数据批次任务（初始化 / 增量 / ModelOnly）要单独问：它的写入走自己的写道，不过几何闸、也不进写后台，
/// 两段生成之间可以闲上几十秒。2026-12-01 实测，没有这一条时整库初始化中途被当成空闲、放过一次
/// （7997 的输入，约 690 MB 的元素缓存；初始化自己还握着它，内存没有降下来）。
fn busy_now() -> bool {
    if HOLDS.load(Ordering::Acquire) > 0 {
        return true;
    }
    let gate = crate::fast_model::concurrency::snapshot();
    if gate.active > 0 || gate.waiting > 0 {
        return true;
    }
    if crate::data_interface::task_registry::TaskRegistry::global().has_running_data_batch() {
        return true;
    }
    let write_behind = crate::fast_model::model_write_behind::snapshot();
    write_behind.pending_unique_roots > write_behind.blocked_roots
}

/// 进程私有内存（字节）；平台读不到时是 0。
fn commit_bytes() -> usize {
    crate::process_diagnostics::process_memory().1
}

fn release(idle: Duration, peak_commit: usize, overlay_roots: usize) -> IdleRelease {
    let started = Instant::now();
    let commit_before = commit_bytes();
    let inputs = crate::fast_model::e3d_model_service::forget_all_generation_inputs();
    let csg_memo = e3d_model::csg::memo_stats();
    e3d_model::csg::forget_memo();
    let overlay_roots_evicted = if overlay_roots > 0 && crate::options::store_mode().is_durable() {
        crate::fast_model::model_memory_store::ModelMemoryStore::global()
            .enforce_root_limit(overlay_roots, crate::options::room_membership())
            .evicted
    } else {
        0
    };
    return_freed_memory_to_system();
    let commit_after = commit_bytes();
    IdleRelease {
        at: chrono::Utc::now().to_rfc3339(),
        idle_ms: idle.as_millis() as u64,
        generation_inputs: inputs.inputs,
        element_cache_entries: inputs.parsed_entries,
        element_cache_bytes: inputs.approx_bytes,
        csg_memo_results: csg_memo.kept,
        csg_memo_triangles: csg_memo.kept_triangles,
        overlay_roots_evicted,
        commit_before_mb: (commit_before >> 20) as u64,
        commit_after_mb: (commit_after >> 20) as u64,
        peak_commit_mb: (peak_commit.max(commit_before) >> 20) as u64,
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

/// 让分配器把空出来的页还给系统。
///
/// Windows 上 Rust 的全局分配器（`System`）与 C 运行库的 `malloc` 都落在进程默认堆上：`HeapCompact` 把相邻的
/// 空闲块并起来、把整段空着的区域退还。别的平台眼下不做（这个服务只在 Windows 上部署）。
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
pub(crate) fn snapshot() -> IdleReleaseSnapshot {
    let (idle_seconds, overlay_roots) = configured();
    let watch = watch();
    IdleReleaseSnapshot {
        idle_seconds,
        overlay_roots,
        armed: watch.last_use.is_some(),
        peak_commit_mb: (watch.peak_commit >> 20) as u64,
        releases_total: watch.releases,
        last: watch.last.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 开关的取值：没设、空白、认不出 → 缺省 30 秒；`0` 关掉。overlay 那一个缺省不动。
    #[test]
    fn idle_release_defaults_to_thirty_seconds_and_leaves_the_overlay_alone() {
        assert_eq!(IDLE_RELEASE_SECONDS_ENV, "AIOS_MODEL_IDLE_RELEASE_SECONDS");
        assert_eq!(IDLE_OVERLAY_ROOTS_ENV, "AIOS_MODEL_IDLE_OVERLAY_ROOTS");
        for unset in [None, Some(""), Some("  "), Some("soon"), Some("-5")] {
            assert_eq!(idle_seconds_from(unset), 30, "{unset:?}");
            assert_eq!(idle_overlay_roots_from(unset), 0, "{unset:?}");
        }
        assert_eq!(idle_seconds_from(Some("0")), 0, "0 = 不释放");
        assert_eq!(idle_seconds_from(Some(" 120 ")), 120);
        assert_eq!(idle_overlay_roots_from(Some("4096")), 4096);
    }

    /// 没有生成用过输入就没有东西可放：看多少眼都不放，也不记内存。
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

    /// 闲够了才放，放一次：从最后一次用到输入、最后一次看见在忙，两者较晚的那一刻算起；
    /// 放过之后要再有生成用到输入才会再放。
    #[test]
    fn the_release_fires_once_after_the_last_use_and_the_last_busy_tick_are_both_old_enough() {
        let idle_for = Duration::from_secs(30);
        let start = Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut watch = Watch::default();
        watch.note_use(at(0));

        // 还在算：不放，并且把钟往后拨到最后一次看见在忙的时刻。
        assert_eq!(watch.tick(at(10), true, 900 << 20, idle_for), None);
        assert_eq!(watch.tick(at(40), true, 1800 << 20, idle_for), None);
        // 不忙了，但离最后一次看见在忙还不到 30 秒。
        assert_eq!(watch.tick(at(69), false, 1700 << 20, idle_for), None);
        // 闲的中途又有生成用到输入：钟从它重新算。
        watch.note_use(at(69));
        assert_eq!(watch.tick(at(98), false, 1700 << 20, idle_for), None);
        // 够了：放，带出这一段见到的最高读数。
        assert_eq!(
            watch.tick(at(99), false, 1600 << 20, idle_for),
            Some((Duration::from_secs(30), 1800 << 20))
        );
        // 放过了：记号摘掉，峰值清零，再看不放。
        assert_eq!(watch.tick(at(500), false, 1200 << 20, idle_for), None);
        assert_eq!(watch.peak_commit, 0);

        // 再有生成用到输入，才重新挂上。
        watch.note_use(at(600));
        assert_eq!(watch.tick(at(629), false, 1300 << 20, idle_for), None);
        assert_eq!(
            watch.tick(at(630), false, 1250 << 20, idle_for),
            Some((Duration::from_secs(30), 1300 << 20))
        );
    }

    /// 凭证攥着的时候算忙，丢掉就不算了；可以同时有几枚。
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

        // 页面上的范围生成从进门到出门都攥着：凭证拿在先删之前。
        let on_demand = include_str!("../data_interface/on_demand_model.rs").replace("\r\n", "\n");
        let scope = on_demand
            .split_once("\n    async fn regenerate_scope(")
            .expect("regenerate_scope")
            .1;
        let held = scope
            .find("let _generating = crate::fast_model::model_idle_release::hold();")
            .expect("范围生成攥着凭证");
        let clear = scope.find("self.clear_model_scope(").expect("先删");
        assert!(held < clear);
    }

    /// 源码钉：每次取生成输入都先记一笔「用到了」（命中缓存也算——保护的正是「最近在生成」这份热度）；
    /// 释放走的是整份放掉生成输入、放掉内核运算复用记着的结果、按给定根数收 overlay、再让分配器退页这四步，
    /// 次序不能反（先退页再放缓存，等于没退）。
    #[test]
    fn every_generation_notes_its_use_and_the_release_drops_before_it_compacts() {
        let service = include_str!("e3d_model_service.rs").replace("\r\n", "\n");
        let lookup = service
            .split_once("\nfn generation_input(\n")
            .expect("generation_input")
            .1
            .split_once("\n}\n")
            .expect("generation_input end")
            .0;
        let noted = lookup
            .find("crate::fast_model::model_idle_release::note_generation_use();")
            .expect("取生成输入先记一笔");
        let cached = lookup.find(".get_touch(&key)").expect("查缓存");
        assert!(noted < cached, "{lookup}");

        let this = include_str!("model_idle_release.rs").replace("\r\n", "\n");
        let release = this
            .split_once("\nfn release(")
            .expect("release")
            .1
            .split_once("\n}\n")
            .expect("release end")
            .0;
        let forget = release
            .find("forget_all_generation_inputs()")
            .expect("放掉生成输入");
        let memo = release
            .find("e3d_model::csg::forget_memo();")
            .expect("放掉内核运算复用");
        let overlay = release.find(".enforce_root_limit(").expect("收 overlay");
        let compact = release
            .find("return_freed_memory_to_system();")
            .expect("退页");
        assert!(
            forget < memo && memo < overlay && overlay < compact,
            "{release}"
        );
        assert!(
            release.contains("overlay_roots > 0 && crate::options::store_mode().is_durable()"),
            "不让动、或者 overlay 是唯一一份（内嵌库）时不收"
        );

        // 忙不忙要问四处：攥着凭证的、几何闸、数据批次任务、写后台。少问数据批次任务，整库初始化中途就会被放一次；
        // 少问凭证，页面上强制重新生成的先删中途就会被放一次。
        let busy = this
            .split_once("\nfn busy_now() -> bool {")
            .expect("busy_now")
            .1
            .split_once("\n}\n")
            .expect("busy_now end")
            .0;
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
