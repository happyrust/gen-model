//! 一轮重扫的结论攒成一整块，只在它与上一块不同时才打。
//!
//! 稳态下 `PollWatcher` 每 30s 触发一次重扫，而重扫的结论——哪些库被项目优先级
//! 遮蔽、哪些被监听限定挡在外面、CATA 依赖清单是第几版——只要现场没人动文件就
//! 逐字不变。照直打的结果是每小时 840 行完全相同的话：真正的变化淹在自己的回声
//! 里，日志文件也涨得没道理。
//!
//! 所以这里把「一轮的结论」当成一个整体：内容变了就整块打出来（连同耗时），
//! 没变就一个字不打。为了不让沉默看起来像看门狗死了，每 [`DIGEST_EVERY`] 轮
//! 静默会出一行摘要，说清这段时间共重复了多少轮。
//!
//! 攒不到（没人开轮，比如手动路径直接调进来）就原样直打——退化后的行为与本模块
//! 引入前逐字相同，这是刻意的：任何一条走不到 `begin`/`finish` 的路径都不该因此
//! 丢日志。

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// 连续多少轮结论无变化才出一行摘要。30s 一轮 × 60 ≈ 半小时。
const DIGEST_EVERY: u64 = 60;

#[derive(Default)]
struct LastPrinted {
    /// `None` = 这个 origin 还没打过任何一块，首轮无条件打印。
    fingerprint: Option<u64>,
    /// 自上次真正打印以来，结论逐字相同的轮数。
    repeats: u64,
}

#[derive(Default)]
struct SweepLog {
    open: HashMap<String, Vec<String>>,
    active_order: Vec<String>,
    seen: HashMap<String, LastPrinted>,
}

fn state() -> &'static Mutex<SweepLog> {
    static STATE: OnceLock<Mutex<SweepLog>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}

fn lock() -> std::sync::MutexGuard<'static, SweepLog> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn leading_origin_tag(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let (tag, _) = rest.split_once("] ")?;
    (!tag.is_empty() && !tag.contains(']')).then_some(tag)
}

/// 开一轮。按 `origin` 分槽，允许 `watch` 与 `scope-refresh` 等并发轮次同时开着而不互相覆写。
pub fn begin(origin: &str) {
    let mut log = lock();
    log.open.insert(origin.to_string(), Vec::new());
    log.active_order.retain(|item| item != origin);
    log.active_order.push(origin.to_string());
}

/// 记一条本轮结论。若行首 `[<origin>] ` 对应一个已开的轮次，直接归入该轮；
/// 否则归入最近开的一个轮次；全无开轮就直接打（见模块文档的退化约定）。
pub fn note(line: String) {
    let mut log = lock();
    if let Some(tag) = leading_origin_tag(&line)
        && log.open.contains_key(tag)
    {
        if let Some(lines) = log.open.get_mut(tag) {
            lines.push(line);
        }
        return;
    }
    if let Some(active) = log.active_order.last().cloned()
        && let Some(lines) = log.open.get_mut(&active)
    {
        lines.push(line);
        return;
    }
    drop(log);
    println!("{line}");
}

/// 收一轮：与上一轮比对，变了就整块打出来，没变就攒着。
///
/// `elapsed` 只在真打的时候用得上——它每轮都不一样，因此不参与指纹，否则永远
/// 判「有变化」。
pub fn finish(origin: &str, elapsed: Duration) {
    let mut log = lock();
    let Some(lines) = log.open.remove(origin) else {
        return;
    };
    log.active_order.retain(|item| item != origin);

    let mut hasher = DefaultHasher::new();
    lines.hash(&mut hasher);
    let fingerprint = hasher.finish();

    let seen = log.seen.entry(origin.to_string()).or_default();
    if seen.fingerprint == Some(fingerprint) {
        seen.repeats += 1;
        let repeats = seen.repeats;
        drop(log);
        if repeats % DIGEST_EVERY == 0 {
            println!(
                "[{origin}] 连续 {repeats} 轮重扫结论无变化（最近一轮 {:.2}s）；\
                 上一次打印的那一块仍然成立，看门狗在跑。",
                elapsed.as_secs_f32()
            );
        }
        return;
    }

    let skipped = seen.repeats;
    seen.fingerprint = Some(fingerprint);
    seen.repeats = 0;
    drop(log);

    if skipped > 0 {
        println!("[{origin}] 重扫结论有变化（此前 {skipped} 轮与上一块逐字相同，未打印）：");
    }
    for line in lines {
        println!("{line}");
    }
    println!(
        "[{origin}] 重扫（重建队列）总耗时: {} 秒",
        elapsed.as_secs_f32()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_gate() -> std::sync::MutexGuard<'static, ()> {
        static GATE: OnceLock<Mutex<()>> = OnceLock::new();
        GATE.get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn the_round_buffer_collapses_repeats_without_ever_swallowing_a_stray_line() {
        let _gate = test_gate();
        let origin = "unit-sweep-log";
        {
            let mut log = lock();
            log.open.remove(origin);
            log.active_order.retain(|item| item != origin);
            log.seen.remove(origin);
        }

        // 没开轮 = 直接打，不进缓冲区。这是所有未走 begin/finish 的调用方的兜底。
        note("散装一行".to_string());
        assert!(!lock().open.contains_key(origin), "没开轮的行不该被攒起来");

        // 开了轮就只攒不打。
        begin(origin);
        note("甲".to_string());
        note("乙".to_string());
        assert_eq!(
            lock().open.get(origin).expect("轮还开着"),
            &vec!["甲".to_string(), "乙".to_string()]
        );
        finish(origin, Duration::from_millis(10));
        let first = lock().seen[origin].fingerprint;
        assert!(first.is_some(), "首轮必须打印并记下指纹");
        assert_eq!(lock().seen[origin].repeats, 0);

        // 逐字相同的一轮只记账。
        begin(origin);
        note("甲".to_string());
        note("乙".to_string());
        finish(origin, Duration::from_millis(10));
        assert_eq!(lock().seen[origin].repeats, 1, "相同的一轮不该再打印");
        assert_eq!(lock().seen[origin].fingerprint, first);

        // 换一块内容立刻恢复打印，重复计数归零。
        begin(origin);
        note("丙".to_string());
        finish(origin, Duration::from_millis(10));
        let log = lock();
        let seen = &log.seen[origin];
        assert_eq!(seen.repeats, 0, "变化过后重新开始计数");
        assert_ne!(seen.fingerprint, first);
    }

    #[test]
    fn concurrent_origins_stay_isolated_and_do_not_overwrite_each_other() {
        let _gate = test_gate();
        let watch = "watch-unit";
        let scope_refresh = "scope-refresh-unit";
        {
            let mut log = lock();
            for origin in [watch, scope_refresh] {
                log.open.remove(origin);
                log.active_order.retain(|item| item != origin);
                log.seen.remove(origin);
            }
        }

        begin(watch);
        note(format!("[{watch}] watch line 1"));
        begin(scope_refresh);
        note(format!("[{scope_refresh}] refresh line 1"));
        note(format!("[{watch}] watch line 2"));
        note(format!("[{scope_refresh}] refresh line 2"));

        {
            let log = lock();
            assert_eq!(
                log.open.get(watch),
                Some(&vec![
                    format!("[{watch}] watch line 1"),
                    format!("[{watch}] watch line 2"),
                ])
            );
            assert_eq!(
                log.open.get(scope_refresh),
                Some(&vec![
                    format!("[{scope_refresh}] refresh line 1"),
                    format!("[{scope_refresh}] refresh line 2"),
                ])
            );
        }

        finish(scope_refresh, Duration::from_millis(5));
        {
            let log = lock();
            assert!(!log.open.contains_key(scope_refresh));
            assert!(log.seen[scope_refresh].fingerprint.is_some());
            assert!(
                log.open.contains_key(watch),
                "finishing scope-refresh must not discard open watch round"
            );
        }

        finish(watch, Duration::from_millis(7));
        {
            let log = lock();
            assert!(!log.open.contains_key(watch));
            assert!(log.seen[watch].fingerprint.is_some());
            assert_ne!(log.seen[watch].fingerprint, log.seen[scope_refresh].fingerprint);
        }

        // Repeat identical content on watch only: repeats increment independently.
        begin(watch);
        note(format!("[{watch}] watch line 1"));
        note(format!("[{watch}] watch line 2"));
        finish(watch, Duration::from_millis(7));
        let log = lock();
        assert_eq!(log.seen[watch].repeats, 1);
        assert_eq!(log.seen[scope_refresh].repeats, 0);
    }
}
