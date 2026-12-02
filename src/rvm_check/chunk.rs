//! 基准分块导出、按块交接与导出失败熔断（GitHub #125）。
//!
//! 按 ZONE 核对时一个库有上千个单元。以前全部压在一次 E3D 会话里导：会话没走完（超时、崩溃、登录失败）时
//! 缺基准的单元逐个补导，每个 1–2 次登录、没有熔断，上千个单元就是一场登录风暴，E3D 每次登录还会给打开的库
//! 追加一条会话记录；完成标记要到会话结束才看得到，生成也要等整库会话结束才能开始。
//!
//! 这里只管「怎么分、什么时候停、什么时候补」，不碰 E3D：会话与单个补导由 [`ChunkExporter`] 实现
//! （批量命令里是 E3D TTY，测试里是假的）。规则：
//!
//! - 每块若干个单元一次会话，余数单独成最后一块；一块失败只影响这一块。
//! - 每块会话结束就把这一块的结论交出去（[`export_in_chunks`] 的 `hand_off`），第一块落盘后生成即可开始。
//! - 熔断：一块会话没登录成功、超时、或一个完成标记都没有，这一块全部记为没有基准并写明原因，不逐个补导；
//!   同一库连续 [`BREAK_AFTER`] 块失败，余下的块不再开会话，直接记同样的原因。
//! - 单个补导只在本块会话正常、且本块缺的不超过 [`RETRY_LIMIT`] 个时才做。
//! - 续跑时盘上已经完整的单元（[`ChunkExporter::complete_on_disk`]）直接复用，不进任何一块。

use std::time::{Duration, Instant};

/// 一块会话正常、但有单元没落出来时，本块最多单独补导几个；缺得更多就整批记缺，不逐个补。
pub const RETRY_LIMIT: usize = 3;
/// 同一库连续几块失败就停：余下的块不再开会话。
pub const BREAK_AFTER: usize = 2;

/// 一块会话的结局，由导出器从会话证据里摘出来。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChunkSession {
    /// 会话没起来（驱动报错）时的说明；起来了是 `None`。
    pub error: Option<String>,
    /// 进了 E3D 命令循环（登录成功）。
    pub logged_in: bool,
    pub timed_out: bool,
    /// 与交给 [`ChunkExporter::export_chunk`] 的单元一一对应：有这个单元的完成标记、文件也落盘了。
    pub done: Vec<bool>,
    pub elapsed: Duration,
}

impl ChunkSession {
    /// 熔断判据：这一块整块算失败的原因；会话正常时为 `None`。
    pub fn failure(&self) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(format!("会话没有启动：{error}"));
        }
        if !self.logged_in {
            return Some("会话没有登录成功".to_string());
        }
        if self.timed_out {
            return Some("会话超时".to_string());
        }
        if !self.done.iter().any(|done| *done) {
            return Some("会话里一个完成标记都没有".to_string());
        }
        None
    }
}

/// 一个库的导出手段：一块一次会话、单个补导、盘上是否已有完整的基准。单元用调用方的下标表示。
pub trait ChunkExporter {
    /// 续跑时这个单元的基准已经完整在盘上（上一轮某块会话确认过的）。
    fn complete_on_disk(&self, unit: usize) -> bool;
    /// 第 `chunk`（从 0 数）/ `chunks` 块：一次会话导出 `units`。
    fn export_chunk(&mut self, chunk: usize, chunks: usize, units: &[usize]) -> ChunkSession;
    /// 单独补导一个单元，成功时给出导出方式（`refno` / `name`）。不许先删盘上已有的完整文件。
    fn export_one(&mut self, unit: usize) -> Result<String, String>;
}

/// 一个单元的导出结论。`seconds` 是它摊到的会话耗时（补导的再加上补导本身）。
#[derive(Clone, Debug, PartialEq)]
pub enum UnitExport {
    /// 续跑复用盘上已有的完整基准。
    Reused,
    /// 本块会话里导出来了。
    Exported { seconds: f64 },
    /// 本块会话里没落出，单独补导成功。
    Retried { by: String, seconds: f64 },
    /// 没有基准，`reason` 写明原因。
    Missing { reason: String, seconds: f64 },
}

/// 一个库导完的账：块数、会话数、每块耗时，验收与控制台都看它。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChunkStats {
    pub chunks: usize,
    pub sessions: usize,
    pub failed_chunks: usize,
    /// 熔断后没开会话、直接记缺的块数。
    pub skipped_chunks: usize,
    pub retries: usize,
    pub reused: usize,
    pub chunk_seconds: Vec<f64>,
}

/// 按块切分，余数单独成最后一块。`chunk_size` 为 0 时整库一块（不分块的老行为）。
pub fn split(units: &[usize], chunk_size: usize) -> Vec<&[usize]> {
    if units.is_empty() {
        return Vec::new();
    }
    let size = if chunk_size == 0 {
        units.len()
    } else {
        chunk_size
    };
    units.chunks(size).collect()
}

/// 把一个库的单元分块导出，每块会话结束就把这一块每个单元的结论交给 `hand_off`。
pub fn export_in_chunks(
    units: &[usize],
    chunk_size: usize,
    exporter: &mut impl ChunkExporter,
    mut hand_off: impl FnMut(usize, UnitExport),
) -> ChunkStats {
    let mut stats = ChunkStats::default();
    let (reused, todo): (Vec<usize>, Vec<usize>) = units
        .iter()
        .copied()
        .partition(|&unit| exporter.complete_on_disk(unit));
    for &unit in &reused {
        hand_off(unit, UnitExport::Reused);
    }
    stats.reused = reused.len();

    let chunks = split(&todo, chunk_size);
    stats.chunks = chunks.len();
    let mut consecutive_failures = 0;
    let mut broken: Option<String> = None;
    for (at, chunk) in chunks.iter().enumerate() {
        if let Some(reason) = &broken {
            stats.skipped_chunks += 1;
            for &unit in *chunk {
                hand_off(
                    unit,
                    UnitExport::Missing {
                        reason: reason.clone(),
                        seconds: 0.0,
                    },
                );
            }
            continue;
        }
        let session = exporter.export_chunk(at, chunks.len(), chunk);
        stats.sessions += 1;
        stats.chunk_seconds.push(session.elapsed.as_secs_f64());
        let shares = super::batch::session_shares(session.elapsed, chunk.len());
        let label = format!("第 {}/{} 块", at + 1, chunks.len());

        if let Some(failure) = session.failure() {
            consecutive_failures += 1;
            stats.failed_chunks += 1;
            let reason = format!("{label}导出失败（{failure}），整块记为没有基准，不逐个补导");
            for (&unit, seconds) in chunk.iter().zip(shares) {
                hand_off(
                    unit,
                    UnitExport::Missing {
                        reason: reason.clone(),
                        seconds,
                    },
                );
            }
            if consecutive_failures >= BREAK_AFTER {
                broken = Some(format!(
                    "同一库连续 {BREAK_AFTER} 块导出失败（{label}：{failure}），余下的块不再导出"
                ));
            }
            continue;
        }
        consecutive_failures = 0;

        let done = |offset: usize| session.done.get(offset).copied().unwrap_or(false);
        let missing = (0..chunk.len()).filter(|&offset| !done(offset)).count();
        let retry = missing <= RETRY_LIMIT;
        // 先交出导出来的（和不补的），补导放最后：生成不必等补导。
        let mut to_retry = Vec::new();
        for (offset, (&unit, seconds)) in chunk.iter().zip(shares).enumerate() {
            if done(offset) {
                hand_off(unit, UnitExport::Exported { seconds });
            } else if retry {
                to_retry.push((unit, seconds));
            } else {
                hand_off(
                    unit,
                    UnitExport::Missing {
                        reason: format!(
                            "{label}会话里没落出（本块缺 {missing} 个，超过补导上限 {RETRY_LIMIT}），不逐个补导"
                        ),
                        seconds,
                    },
                );
            }
        }
        for (unit, share) in to_retry {
            stats.retries += 1;
            let started = Instant::now();
            let outcome = exporter.export_one(unit);
            let seconds = share + started.elapsed().as_secs_f64();
            hand_off(
                unit,
                match outcome {
                    Ok(by) => UnitExport::Retried { by, seconds },
                    Err(message) => UnitExport::Missing {
                        reason: format!("{label}会话里没落出，单独补导也失败：{message}"),
                        seconds,
                    },
                },
            );
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// 假的导出器：登录成不成、哪些单元导得出来、盘上已有哪些，全由测试定；登录次数与调用顺序记下来。
    #[derive(Default)]
    struct FakeExporter {
        login_fails: bool,
        timed_out: bool,
        /// 会话里导不出来的单元（会话本身正常）。
        session_misses: BTreeSet<usize>,
        /// 单独补导也导不出来的单元。
        retry_fails: BTreeSet<usize>,
        on_disk: BTreeSet<usize>,
        logins: usize,
        events: Vec<String>,
    }

    impl ChunkExporter for FakeExporter {
        fn complete_on_disk(&self, unit: usize) -> bool {
            self.on_disk.contains(&unit)
        }
        fn export_chunk(&mut self, chunk: usize, _chunks: usize, units: &[usize]) -> ChunkSession {
            self.logins += 1;
            self.events.push(format!("session {chunk}"));
            ChunkSession {
                error: None,
                logged_in: !self.login_fails,
                timed_out: self.timed_out,
                done: units
                    .iter()
                    .map(|unit| !self.login_fails && !self.session_misses.contains(unit))
                    .collect(),
                elapsed: Duration::from_millis(100 * units.len() as u64),
            }
        }
        fn export_one(&mut self, unit: usize) -> Result<String, String> {
            // 单独补导最坏要两次登录：按 refno 一次，退回按名字再一次。
            self.logins += 2;
            self.events.push(format!("retry {unit}"));
            if self.login_fails || self.retry_fails.contains(&unit) {
                Err("按 refno 和按名称导出都没有落出文件".to_string())
            } else {
                Ok("refno".to_string())
            }
        }
    }

    fn run(units: usize, chunk_size: usize, exporter: &mut FakeExporter) -> (ChunkStats, Vec<(usize, UnitExport)>) {
        let all: Vec<usize> = (0..units).collect();
        let mut outcomes = Vec::new();
        let stats = export_in_chunks(&all, chunk_size, exporter, |unit, outcome| {
            outcomes.push((unit, outcome))
        });
        (stats, outcomes)
    }

    fn reason(outcome: &UnitExport) -> &str {
        match outcome {
            UnitExport::Missing { reason, .. } => reason,
            other => panic!("应当记缺，实际 {other:?}"),
        }
    }

    /// 分块含余数：10 个单元每块 4 个 → 4、4、2；0 表示整库一块；没有单元就没有块。
    #[test]
    fn units_are_split_into_chunks_with_the_remainder_last() {
        let units: Vec<usize> = (0..10).collect();
        let sizes: Vec<usize> = split(&units, 4).iter().map(|chunk| chunk.len()).collect();
        assert_eq!(sizes, vec![4, 4, 2]);
        assert_eq!(split(&units, 5).len(), 2);
        assert_eq!(split(&units, 0), vec![&units[..]]);
        assert_eq!(split(&units, 20), vec![&units[..]]);
        assert!(split(&[], 4).is_empty());

        let mut exporter = FakeExporter::default();
        let (stats, outcomes) = run(10, 4, &mut exporter);
        assert_eq!((stats.chunks, stats.sessions), (3, 3));
        assert_eq!(stats.chunk_seconds, vec![0.4, 0.4, 0.2]);
        assert_eq!(outcomes.len(), 10);
        assert!(outcomes.iter().all(|(_, outcome)| matches!(outcome, UnitExport::Exported { .. })));
        // 会话耗时摊给本块每个单元，各份之和等于会话耗时。
        let total: f64 = outcomes
            .iter()
            .map(|(_, outcome)| match outcome {
                UnitExport::Exported { seconds } => *seconds,
                _ => 0.0,
            })
            .sum();
        assert!((total - 1.0).abs() < 1e-9, "{total}");
    }

    /// 熔断：登录失败的一块整块记缺、写明原因、不逐个补导；连续两块失败后余下的块不再开会话。
    /// 人为制造登录失败时，登录次数不超过「块数 + 补导上限」。
    #[test]
    fn login_failures_trip_the_breaker_instead_of_retrying_unit_by_unit() {
        let mut exporter = FakeExporter {
            login_fails: true,
            ..FakeExporter::default()
        };
        let (stats, outcomes) = run(1062, 100, &mut exporter);
        assert_eq!(stats.chunks, 11);
        assert_eq!(stats.sessions, BREAK_AFTER);
        assert_eq!(stats.failed_chunks, BREAK_AFTER);
        assert_eq!(stats.skipped_chunks, 11 - BREAK_AFTER);
        assert_eq!(stats.retries, 0);
        assert!(
            exporter.logins <= stats.chunks + RETRY_LIMIT,
            "登录 {} 次，超过块数 {} + 补导上限 {RETRY_LIMIT}",
            exporter.logins,
            stats.chunks
        );
        assert!(
            !exporter.events.iter().any(|event| event.starts_with("retry")),
            "不许逐单元补导: {:?}",
            exporter.events
        );
        assert_eq!(outcomes.len(), 1062, "每个单元都有结论，工人不会挂死");
        assert!(reason(&outcomes[0].1).contains("第 1/11 块导出失败（会话没有登录成功）"));
        assert!(reason(&outcomes[150].1).contains("第 2/11 块导出失败"));
        assert!(
            reason(&outcomes[1061].1).contains("同一库连续 2 块导出失败")
                && reason(&outcomes[1061].1).contains("余下的块不再导出"),
            "{:?}",
            outcomes[1061]
        );
    }

    /// 熔断判据的另外两条：超时、一个完成标记都没有，都按整块失败算；只失败一块、下一块正常时计数清零，不熔断。
    #[test]
    fn a_timeout_or_a_session_without_any_done_marker_fails_the_whole_chunk() {
        let timed_out = ChunkSession {
            logged_in: true,
            timed_out: true,
            done: vec![true, false],
            ..ChunkSession::default()
        };
        assert_eq!(timed_out.failure().as_deref(), Some("会话超时"));
        let nothing_done = ChunkSession {
            logged_in: true,
            done: vec![false, false],
            ..ChunkSession::default()
        };
        assert_eq!(nothing_done.failure().as_deref(), Some("会话里一个完成标记都没有"));
        let not_started = ChunkSession {
            error: Some("找不到 E3D 启动脚本".to_string()),
            ..ChunkSession::default()
        };
        assert!(not_started.failure().unwrap().contains("找不到 E3D 启动脚本"));
        let fine = ChunkSession {
            logged_in: true,
            done: vec![true, false],
            ..ChunkSession::default()
        };
        assert_eq!(fine.failure(), None);

        // 第一块（0..4）一个都没导出来 → 整块记缺；第二块正常 → 计数清零，第三块照常开会话。
        let mut exporter = FakeExporter {
            session_misses: (0..4).collect(),
            ..FakeExporter::default()
        };
        let (stats, outcomes) = run(10, 4, &mut exporter);
        assert_eq!((stats.sessions, stats.failed_chunks, stats.skipped_chunks), (3, 1, 0));
        assert_eq!(stats.retries, 0, "整块失败不逐个补导");
        assert!(reason(&outcomes[0].1).contains("一个完成标记都没有"));
        assert!(outcomes[4..].iter().all(|(_, outcome)| matches!(outcome, UnitExport::Exported { .. })));
    }

    /// 补导上限：本块会话正常、缺的不超过上限时逐个补导；缺得多就整批记缺并写明超过上限，不逐个补。
    #[test]
    fn single_retries_happen_only_when_the_chunk_is_healthy_and_few_are_missing() {
        // 第一块缺 2 个（补，其中一个补导也失败），第二块缺 4 个（超过上限 3，不补）。
        let mut exporter = FakeExporter {
            session_misses: [1, 2, 10, 11, 12, 13].into_iter().collect(),
            retry_fails: [2].into_iter().collect(),
            ..FakeExporter::default()
        };
        let (stats, outcomes) = run(20, 10, &mut exporter);
        assert_eq!(stats.retries, 2);
        assert_eq!(stats.failed_chunks, 0);
        let of = |unit: usize| &outcomes.iter().find(|(at, _)| *at == unit).unwrap().1;
        assert!(matches!(of(1), UnitExport::Retried { by, .. } if by == "refno"));
        assert!(reason(of(2)).contains("单独补导也失败"));
        for unit in 10..14 {
            assert!(reason(of(unit)).contains("本块缺 4 个，超过补导上限 3"), "{:?}", of(unit));
        }
        assert!(matches!(of(14), UnitExport::Exported { .. }));
        assert_eq!(
            exporter.events,
            vec!["session 0", "retry 1", "retry 2", "session 1"],
            "补导只在第一块"
        );
    }

    /// 按块交接：一块会话结束、本块的结论交出去之后，下一块的会话才开始——生成不必等整库。
    /// 补导排在本块导出来的单元交出去之后。
    #[test]
    fn each_chunk_is_handed_off_as_soon_as_its_session_ends() {
        let exporter = std::cell::RefCell::new(FakeExporter {
            session_misses: [0].into_iter().collect(),
            ..FakeExporter::default()
        });
        struct Shared<'a>(&'a std::cell::RefCell<FakeExporter>);
        impl ChunkExporter for Shared<'_> {
            fn complete_on_disk(&self, unit: usize) -> bool {
                self.0.borrow().complete_on_disk(unit)
            }
            fn export_chunk(&mut self, chunk: usize, chunks: usize, units: &[usize]) -> ChunkSession {
                self.0.borrow_mut().export_chunk(chunk, chunks, units)
            }
            fn export_one(&mut self, unit: usize) -> Result<String, String> {
                self.0.borrow_mut().export_one(unit)
            }
        }
        let units: Vec<usize> = (0..6).collect();
        export_in_chunks(&units, 3, &mut Shared(&exporter), |unit, _| {
            exporter.borrow_mut().events.push(format!("hand {unit}"));
        });
        assert_eq!(
            exporter.borrow().events,
            vec![
                "session 0", "hand 1", "hand 2", "retry 0", "hand 0", "session 1", "hand 3", "hand 4",
                "hand 5",
            ]
        );
    }

    /// 续跑复用：盘上已经完整的单元先交出去、不进任何一块；整块都在盘上的块不再开会话。
    #[test]
    fn a_resumed_run_reuses_units_already_exported() {
        let mut exporter = FakeExporter {
            on_disk: (0..8).collect(),
            ..FakeExporter::default()
        };
        let (stats, outcomes) = run(10, 4, &mut exporter);
        assert_eq!(stats.reused, 8);
        assert_eq!((stats.chunks, stats.sessions), (1, 1), "只剩 8、9 两个要导，凑一块");
        assert_eq!(exporter.logins, 1);
        assert!(outcomes[..8].iter().all(|(_, outcome)| *outcome == UnitExport::Reused));
        assert_eq!(exporter.events, vec!["session 0"]);

        let mut all_done = FakeExporter {
            on_disk: (0..10).collect(),
            ..FakeExporter::default()
        };
        let (stats, _) = run(10, 4, &mut all_done);
        assert_eq!((stats.chunks, stats.sessions, all_done.logins), (0, 0, 0));
    }
}
