//! 房间计算复核账（`room_audit` 开关，只读）：每批生成完，用同一台冻结的房间计算器对这批新生成的根跑
//! [`crate::room::audit`] 判定器，与生产判据对不上的地方按根记下来，供 `GET /api/v1/rooms/audit` 与部署面板读。
//!
//! - 不改房间边、不影响生成成败；结果只在进程内存里，重启清空。
//! - 复核在**一条专用后台线程**上跑（判定器内部的 rayon 并行限在一台单线程池里），不抢生成的线程池。
//! - 队列有上限 [`QUEUE_CAP`]；满了这一批不复核，只记进 `skipped_batches`，面板照实显示。
//! - 按根记：同一根再生成就覆盖它那一份；房间模型换代或判据版本变，整本账清空（旧结论对不上新模型）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use e3d_io::refno::RefNo;
use serde_json::{Value, json};

use crate::room::audit::{AuditClass, AuditReport, AuditRow, RecordFailure};
use crate::room::model::MemoryRoomCalculator;

/// 排队等复核的批数上限。
pub const QUEUE_CAP: usize = 8;
/// 每个库对外最多给多少条问题（按构件 × 面板去重之后）；每根也最多留这么多。
pub const PROBLEMS_PER_DBNUM: usize = 500;
/// 每个库对外最多给多少条复核不下去的记录。
pub const FAILURES_PER_DBNUM: usize = 50;

/// 一根最新一次复核的结果。
#[derive(Debug, Clone, Default)]
struct RootAudit {
    audited_at_ms: u64,
    records: usize,
    pairs: usize,
    counts: BTreeMap<AuditClass, usize>,
    /// 非 `Agree` 的（构件, 面板）对，每对一行（取第一片）。
    problems: Vec<AuditRow>,
    problems_total: usize,
    failures: Vec<RecordFailure>,
}

#[derive(Debug, Default)]
struct Ledger {
    /// 结论对应的房间模型：`常驻代号|判据版本`。变了就清账。
    key: String,
    dbnums: BTreeMap<u32, BTreeMap<RefNo, RootAudit>>,
    queued: usize,
    running: bool,
    skipped_batches: u64,
    last_error: Option<String>,
}

impl Ledger {
    fn record(&mut self, key: &str, dbnum: u32, root: RefNo, audit: RootAudit) {
        if self.key != key {
            self.key = key.to_string();
            self.dbnums.clear();
        }
        self.dbnums.entry(dbnum).or_default().insert(root, audit);
    }

    fn snapshot(&self, enabled: bool) -> Value {
        let dbnums: Vec<Value> = self
            .dbnums
            .iter()
            .map(|(dbnum, roots)| {
                let mut counts: BTreeMap<AuditClass, usize> = BTreeMap::new();
                let (mut records, mut pairs, mut problems_total, mut failures_total) = (0, 0, 0, 0);
                let mut audited_at_ms = 0;
                let mut problems = Vec::new();
                let mut failures = Vec::new();
                for audit in roots.values() {
                    records += audit.records;
                    pairs += audit.pairs;
                    problems_total += audit.problems_total;
                    failures_total += audit.failures.len();
                    audited_at_ms = audited_at_ms.max(audit.audited_at_ms);
                    for (class, n) in &audit.counts {
                        *counts.entry(*class).or_default() += n;
                    }
                    for row in &audit.problems {
                        if problems.len() < PROBLEMS_PER_DBNUM {
                            problems.push(problem_json(row));
                        }
                    }
                    for failure in &audit.failures {
                        if failures.len() < FAILURES_PER_DBNUM {
                            failures.push(json!({ "label": failure.label, "error": failure.error }));
                        }
                    }
                }
                json!({
                    "dbnum": dbnum,
                    "roots": roots.len(),
                    "audited_at_ms": audited_at_ms,
                    "records": records,
                    "pairs": pairs,
                    "counts": counts_json(&counts),
                    "problems_total": problems_total,
                    "problems": problems,
                    "failures_total": failures_total,
                    "failures": failures,
                })
            })
            .collect();
        let state = if !enabled {
            "disabled"
        } else if self.running || self.queued > 0 {
            "running"
        } else if self.dbnums.is_empty() {
            "empty"
        } else {
            "ok"
        };
        json!({
            "enabled": enabled,
            "state": state,
            "generation": self.key,
            "queued": self.queued,
            "skipped_batches": self.skipped_batches,
            "last_error": self.last_error,
            "problems": self.problem_count(),
            "dbnums": dbnums,
        })
    }

    fn problem_count(&self) -> usize {
        self.dbnums
            .values()
            .flat_map(|roots| roots.values())
            .map(|audit| audit.problems_total + audit.failures.len())
            .sum()
    }
}

fn class_key(class: AuditClass) -> &'static str {
    match class {
        AuditClass::Agree => "agree",
        AuditClass::FalseNegative => "false_negative",
        AuditClass::FalsePositive => "false_positive",
        AuditClass::Undecidable => "undecidable",
        AuditClass::StrengthDistorted => "strength_distorted",
    }
}

fn counts_json(counts: &BTreeMap<AuditClass, usize>) -> Value {
    let all = [
        AuditClass::Agree,
        AuditClass::FalseNegative,
        AuditClass::FalsePositive,
        AuditClass::Undecidable,
        AuditClass::StrengthDistorted,
    ];
    Value::Object(
        all.into_iter()
            .map(|class| (class_key(class).to_string(), json!(counts.get(&class).copied().unwrap_or(0))))
            .collect(),
    )
}

fn problem_json(row: &AuditRow) -> Value {
    json!({
        "element": row.element,
        "label": row.label,
        "panel": row.panel,
        "room": row.room,
        "room_num": row.room_num,
        "class": class_key(row.class),
        "production": row.production,
        "relation": format!("{:?}", row.relation),
        "panel_closed": row.panel_closed,
        "overlap_fraction": row.overlap_fraction,
        "overlap_error": row.overlap_error,
    })
}

/// 把一根的判定器报告折成账上的一份：计数按整块面板（每对取第一片），问题只留非 `Agree`。
fn fold(report: AuditReport, audited_at_ms: u64) -> RootAudit {
    let mut seen = BTreeSet::new();
    let mut audit = RootAudit {
        audited_at_ms,
        records: report.records,
        failures: report.failures,
        ..Default::default()
    };
    for row in report.rows {
        if !seen.insert((row.element.clone(), row.panel.clone())) {
            continue;
        }
        audit.pairs += 1;
        *audit.counts.entry(row.class).or_default() += 1;
        if row.class != AuditClass::Agree {
            audit.problems_total += 1;
            if audit.problems.len() < PROBLEMS_PER_DBNUM {
                audit.problems.push(row);
            }
        }
    }
    audit
}

struct Job {
    calculator: Arc<MemoryRoomCalculator>,
    dbnum: u32,
    roots: Vec<RefNo>,
}

fn ledger() -> &'static Mutex<Ledger> {
    static LEDGER: OnceLock<Mutex<Ledger>> = OnceLock::new();
    LEDGER.get_or_init(|| Mutex::new(Ledger::default()))
}

fn lock() -> std::sync::MutexGuard<'static, Ledger> {
    ledger().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn sender() -> &'static SyncSender<Job> {
    static SENDER: OnceLock<SyncSender<Job>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Job>(QUEUE_CAP);
        std::thread::Builder::new()
            .name("room-audit".into())
            .spawn(move || {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .thread_name(|_| "room-audit-pool".into())
                    .build()
                    .expect("room audit pool");
                for job in rx {
                    {
                        let mut ledger = lock();
                        ledger.queued = ledger.queued.saturating_sub(1);
                        ledger.running = true;
                    }
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.install(|| run(&job))));
                    let mut ledger = lock();
                    ledger.running = false;
                    if outcome.is_err() {
                        ledger.last_error = Some(format!("复核 dbnum={} 时判定器崩溃，这一批没记", job.dbnum));
                    }
                }
            })
            .expect("spawn room audit thread");
        tx
    })
}

fn run(job: &Job) {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    let key = format!("{}|{}", job.calculator.resident_generation(), job.calculator.definition_version());
    let store = ModelMemoryStore::global();
    for root in &job.roots {
        let records = store.records_of_root(ProjectionScope::Current, *root);
        let report = crate::room::audit::audit_records(&job.calculator, &records);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        lock().record(&key, job.dbnum, *root, fold(report, now));
    }
}

/// 交一批给后台复核。开关关着、没有根时什么都不做；队列满了这一批记作跳过。不阻塞调用方。
pub fn submit(calculator: Arc<MemoryRoomCalculator>, dbnum: u32, roots: Vec<RefNo>) {
    if !crate::options::room_audit() || roots.is_empty() {
        return;
    }
    lock().queued += 1;
    match sender().try_send(Job { calculator, dbnum, roots }) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            let mut ledger = lock();
            ledger.queued = ledger.queued.saturating_sub(1);
            ledger.skipped_batches += 1;
        }
    }
}

/// 「复核整库」：冻一台计算器，把内存投影里这个库的全部根交给后台。返回交了多少根。
pub fn submit_dbnum(dbnum: u32) -> anyhow::Result<usize> {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    anyhow::ensure!(crate::options::room_audit(), "房间计算复核没开（DbOption.toml 的 room_audit）");
    let calculator = match crate::room::edge_recompute::TaskRoomCalculator::freeze() {
        crate::room::edge_recompute::TaskRoomCalculator::Frozen(calculator) => calculator,
        crate::room::edge_recompute::TaskRoomCalculator::Unavailable(reason) => anyhow::bail!(reason),
        crate::room::edge_recompute::TaskRoomCalculator::Disabled => anyhow::bail!("房间计算关着"),
    };
    let roots: Vec<RefNo> = ModelMemoryStore::global()
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| root.dbno() == dbnum)
        .collect();
    let n = roots.len();
    submit(calculator, dbnum, roots);
    Ok(n)
}

/// `GET /api/v1/rooms/audit` 的答复体。
pub fn snapshot() -> Value {
    lock().snapshot(crate::options::room_audit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::audit::Relation;

    fn row(element: &str, panel: &str, piece: usize, class: AuditClass) -> AuditRow {
        AuditRow {
            element: element.into(),
            label: format!("{element}-label"),
            panel: panel.into(),
            piece,
            room: "9_1".into(),
            room_num: "R101".into(),
            production: None,
            relation: Relation::Undecidable("test".into()),
            panel_closed: true,
            overlap_fraction: None,
            overlap_error: None,
            class,
        }
    }

    fn report(rows: Vec<AuditRow>) -> AuditReport {
        AuditReport { records: 3, rows, failures: vec![RecordFailure { label: "bad".into(), error: "no mesh".into() }] }
    }

    #[test]
    fn a_panel_with_several_pieces_counts_once_and_only_disagreements_become_problems() {
        let audit = fold(
            report(vec![
                row("e1", "p1", 0, AuditClass::Agree),
                row("e1", "p1", 1, AuditClass::Agree),
                row("e2", "p1", 0, AuditClass::FalseNegative),
                row("e2", "p1", 1, AuditClass::FalseNegative),
                row("e3", "p2", 0, AuditClass::Undecidable),
            ]),
            7,
        );
        assert_eq!(audit.pairs, 3);
        assert_eq!(audit.counts[&AuditClass::Agree], 1);
        assert_eq!(audit.counts[&AuditClass::FalseNegative], 1);
        assert_eq!(audit.problems_total, 2);
        assert_eq!(audit.problems.iter().map(|r| r.element.as_str()).collect::<Vec<_>>(), ["e2", "e3"]);
    }

    #[test]
    fn problems_past_the_cap_are_counted_but_not_kept() {
        let rows = (0..PROBLEMS_PER_DBNUM + 5).map(|i| row(&format!("e{i}"), "p", 0, AuditClass::FalsePositive)).collect();
        let audit = fold(report(rows), 0);
        assert_eq!(audit.problems_total, PROBLEMS_PER_DBNUM + 5);
        assert_eq!(audit.problems.len(), PROBLEMS_PER_DBNUM);
    }

    #[test]
    fn a_regenerated_root_replaces_its_entry_and_a_new_room_generation_clears_the_ledger() {
        let mut ledger = Ledger::default();
        let (a, b) = (RefNo::new(7997, 1), RefNo::new(7997, 2));
        ledger.record("g1|v1", 7997, a, fold(report(vec![row("e1", "p", 0, AuditClass::FalseNegative)]), 1));
        ledger.record("g1|v1", 7997, b, fold(report(vec![row("e2", "p", 0, AuditClass::Agree)]), 2));
        ledger.record("g1|v1", 7997, a, fold(report(vec![row("e1", "p", 0, AuditClass::Agree)]), 3));
        let snap = ledger.snapshot(true);
        assert_eq!(snap["state"], "ok");
        assert_eq!(snap["dbnums"][0]["counts"]["agree"], 2);
        assert_eq!(snap["dbnums"][0]["problems_total"], 0);
        // 每根一条复核不下去的记录也算问题。
        assert_eq!(snap["problems"], 2);
        assert_eq!(snap["dbnums"][0]["audited_at_ms"], 3);

        ledger.record("g2|v1", 1112, a, fold(report(Vec::new()), 4));
        let snap = ledger.snapshot(true);
        assert_eq!(snap["dbnums"].as_array().unwrap().len(), 1, "换代后旧库的结论清掉");
        assert_eq!(snap["dbnums"][0]["dbnum"], 1112);
    }

    #[test]
    fn a_closed_switch_reports_disabled_even_with_old_entries() {
        let mut ledger = Ledger::default();
        ledger.record("g|v", 1, RefNo::new(1, 1), fold(report(Vec::new()), 0));
        assert_eq!(ledger.snapshot(false)["state"], "disabled");
        assert_eq!(Ledger::default().snapshot(true)["state"], "empty");
    }
}
