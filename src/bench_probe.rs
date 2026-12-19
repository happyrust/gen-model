//! 基准用的计时探针。设了环境变量 `AIOS_BENCH_TIMING=1` 才出声，不设时什么也不打印、不记账。
//! 两种用法：
//! - [`stage`]：粗粒度的一步。开始和结束各打一行，卡住时能从日志看出停在哪一步。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 细步单次超过这么久就立刻单独报一行。
const SLOW_SPAN_MS: u128 = 1_000;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("AIOS_BENCH_TIMING")
            .map(|value| value == "1")
            .unwrap_or(false)
    })
}

/// 账本：步骤名 → (次数, 累计微秒, 单次最大微秒)。
fn ledger() -> &'static Mutex<BTreeMap<&'static str, (u64, u128, u128)>> {
    static LEDGER: OnceLock<Mutex<BTreeMap<&'static str, (u64, u128, u128)>>> = OnceLock::new();
    LEDGER.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn record(step: &'static str, micros: u128) {
    let mut guard = ledger().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let entry = guard.entry(step).or_insert((0, 0, 0));
    entry.0 += 1;
    entry.1 += micros;
    entry.2 = entry.2.max(micros);
}

/// 一步的计时守卫：离开作用域（含 `?` 提前返回）时记账。
pub struct Span {
    step: &'static str,
    started: Option<Instant>,
    announce: bool,
}

impl Drop for Span {
    fn drop(&mut self) {
        let Some(started) = self.started else {
            return;
        };
        let micros = started.elapsed().as_micros();
        record(self.step, micros);
        if self.announce {
            println!("[bench-probe] end   {} ms={:.1}", self.step, micros as f64 / 1000.0);
        } else if micros / 1000 >= SLOW_SPAN_MS {
            println!("[bench-probe] slow  {} ms={:.1}", self.step, micros as f64 / 1000.0);
        }
    }
}

/// 细步：只累加，慢的另报。
pub fn span(step: &'static str) -> Span {
    Span { step, started: enabled().then(Instant::now), announce: false, }
}

/// 粗步：开始、结束各打一行，同时累加。
pub fn stage(step: &'static str) -> Span {
    let on = enabled();
    if on {
        println!("[bench-probe] begin {step}");
    }
    Span { step, started: on.then(Instant::now), announce: on, }
}

/// 把一段在别处量好的用时记进账本（探针关着时不记）。给已经自己掐了表的地方用，不必再套一层守卫。
pub fn add(step: &'static str, micros: u128) {
    if enabled() {
        record(step, micros);
    }
}

/// 随手打一行说明（数量、进度）。闭包只在探针开着时才求值。
pub fn note(text: impl FnOnce() -> String) {
    if enabled() {
        println!("[bench-probe] note  {}", text());
    }
}

/// 每个 2 倍区间分 8 档：第 i 档收 (2^((i-1)/8), 2^(i/8)] 纳秒，最后一档兜住更长的。
const HIST_BINS: usize = 8 * 48;

/// 无锁计时直方图，给高频、多线程的细步用：账本那把全局锁放在这种地方，本身就会制造争用。
/// 可以直接放进 `static`。第一次记录时登记，[`dump`] 连同账本一起打出并清零。
pub struct Histogram {
    step: &'static str,
    registered: AtomicBool,
    count: AtomicU64,
    total_nanos: AtomicU64,
    max_nanos: AtomicU64,
    bins: [AtomicU64; HIST_BINS],
}

impl Histogram {
    pub const fn new(step: &'static str) -> Self {
        Self {
            step,
            registered: AtomicBool::new(false),
            count: AtomicU64::new(0),
            total_nanos: AtomicU64::new(0),
            max_nanos: AtomicU64::new(0),
            bins: [const { AtomicU64::new(0) }; HIST_BINS],
        }
    }

    /// 记一次用时（探针关着时不记）。
    pub fn record(&'static self, elapsed: Duration) {
        if !enabled() {
            return;
        }
        if !self.registered.swap(true, Ordering::AcqRel) {
            histograms()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(self);
        }
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total_nanos.fetch_add(nanos, Ordering::Relaxed);
        self.max_nanos.fetch_max(nanos, Ordering::Relaxed);
        self.bins[hist_bin(nanos)].fetch_add(1, Ordering::Relaxed);
    }

    fn take(&self) -> (u64, u64, u64, Vec<u64>) {
        let bins = self
            .bins
            .iter()
            .map(|bin| bin.swap(0, Ordering::Relaxed))
            .collect();
        (
            self.count.swap(0, Ordering::Relaxed),
            self.total_nanos.swap(0, Ordering::Relaxed),
            self.max_nanos.swap(0, Ordering::Relaxed),
            bins,
        )
    }
}

fn histograms() -> &'static Mutex<Vec<&'static Histogram>> {
    static HISTOGRAMS: OnceLock<Mutex<Vec<&'static Histogram>>> = OnceLock::new();
    HISTOGRAMS.get_or_init(|| Mutex::new(Vec::new()))
}

fn hist_bin(nanos: u64) -> usize {
    if nanos <= 1 {
        return 0;
    }
    ((nanos as f64).log2() * 8.0)
        .ceil()
        .min((HIST_BINS - 1) as f64) as usize
}

/// 按档的上界估分位数，只会偏大。
fn quantile_ms(bins: &[u64], q: f64) -> f64 {
    let total: u64 = bins.iter().sum();
    let rank = ((total as f64 * q).ceil() as u64).max(1);
    let mut seen = 0;
    for (bin, count) in bins.iter().enumerate() {
        seen += count;
        if seen >= rank {
            return 2f64.powf(bin as f64 / 8.0) / 1e6;
        }
    }
    0.0
}

/// 把账本打出来并清空。一行一个步骤：次数、累计毫秒、单次最大毫秒。
/// [`Histogram`] 的步骤另多打一行 `hist`：按档上界估的 p50/p99。
pub fn dump(tag: &str) {
    if !enabled() {
        return;
    }
    let taken = std::mem::take(&mut *ledger().lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    println!("[bench-probe] dump  {tag} steps={}", taken.len());
    for (step, (count, micros, max)) in taken {
        println!(
            "[bench-probe] row   {tag} step={step} count={count} total_ms={:.1} max_ms={:.1}",
            micros as f64 / 1000.0,
            max as f64 / 1000.0
        );
    }
    let registered = histograms()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    for histogram in registered {
        let (count, total, max, bins) = histogram.take();
        if count == 0 {
            continue;
        }
        println!(
            "[bench-probe] row   {tag} step={} count={count} total_ms={:.1} max_ms={:.1}",
            histogram.step,
            total as f64 / 1e6,
            max as f64 / 1e6
        );
        println!(
            "[bench-probe] hist  {tag} step={} count={count} p50_ms={:.4} p99_ms={:.4}",
            histogram.step,
            quantile_ms(&bins, 0.5),
            quantile_ms(&bins, 0.99)
        );
    }
}

/// 启动步骤耗时的人类可读渲染："0.42s" / "3m07.3s" / "1h23m45s"。
pub(crate) fn fmt_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.2}s")
    } else if secs < 3600.0 {
        format!("{}m{:04.1}s", (secs / 60.0) as u64, secs % 60.0)
    } else {
        format!(
            "{}h{}m{:.0}s",
            (secs / 3600.0) as u64,
            ((secs % 3600.0) / 60.0) as u64,
            secs % 60.0
        )
    }
}

#[cfg(test)]
mod histogram_tests {
    use super::*;

    #[test]
    fn histogram_quantiles_bound_samples_from_above() {
        let mut bins = vec![0u64; HIST_BINS];
        for nanos in [500u64, 900_000, 950_000, 1_000_000, 2_000_000] {
            bins[hist_bin(nanos)] += 1;
        }
        let step = 2f64.powf(1.0 / 8.0);
        let p50 = quantile_ms(&bins, 0.5);
        assert!((0.95..=0.95 * step + 1e-9).contains(&p50), "{p50}");
        let p99 = quantile_ms(&bins, 0.99);
        assert!((2.0..=2.0 * step + 1e-9).contains(&p99), "{p99}");
        assert_eq!(quantile_ms(&vec![0u64; HIST_BINS], 0.99), 0.0);
        assert_eq!(hist_bin(0), 0);
        assert_eq!(hist_bin(1 << 20), 160);
        assert_eq!(hist_bin(u64::MAX), HIST_BINS - 1);
    }
}
