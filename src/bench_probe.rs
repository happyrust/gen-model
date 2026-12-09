//! 基准用的计时探针。设了环境变量 `AIOS_BENCH_TIMING=1` 才出声，不设时什么也不打印、不记账。
//! 两种用法：
//! - [`stage`]：粗粒度的一步。开始和结束各打一行，卡住时能从日志看出停在哪一步。

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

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

/// 把账本打出来并清空。一行一个步骤：次数、累计毫秒、单次最大毫秒。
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
