//! 房间计算复核账（`room_audit` 开关，只读）：每批生成完、或点「复核整库」时，用同一台冻结的房间计算器对这些根跑
//! [`crate::room::audit`] 判定器，按**构件**定一个最终类（[`ElementClass`]），按根（= 最小交付单元）汇总，
//! 供 `GET /api/v1/rooms/audit` 与部署面板读。
//!
//! - 不改房间边、不影响生成成败；自动快照只在进程内，手动报告按轮保存。
//! - 复核用专用线程池。自动复核串行，手动复核遵守几何并发额度，最多使用 4 个线程。
//! - 投影里没有的根（重启前发布的）经 `durable_records_of_root` 从库上读回几何；持久档再读一次这一根构件的
//!   `room_relate`，与当前计算对比出「库里的边过期」。库读借提交方的 tokio 运行时（`Handle::block_on`）。
//! - 队列有上限 [`QUEUE_CAP`]；自动任务满时记跳过。手动任务按库返回受理或拒绝结果。
//! - 按根记：同一根再复核就覆盖它那一份；房间模型换代（定义版本变），整本账清空（旧结论对不上新模型）。

mod aggregate;
mod evidence;
mod strict_json;
mod replay;
pub mod runs;
use runs::{Run, Ticket};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use e3d_io::refno::RefNo;
use serde_json::{Value, json};

use crate::room::audit::{AuditClass, AuditReport, AuditRow, ElementClass, ElementVerdict, RecordFailure};
use crate::room::model::MemoryRoomCalculator;

/// 排队等复核的批数上限。
pub const QUEUE_CAP: usize = 8;
/// 每个库对外最多给多少条问题（构件级、面板对级各自这么多）；每根也最多留这么多。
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
    /// 非 `Agree` 的（构件, 面板）对，每对一行（取最严重的证据）。
    problems: Vec<AuditRow>,
    problems_total: usize,
    failures: Vec<RecordFailure>,
    /// 构件数与各最终类的构件数。
    elements: usize,
    classes: BTreeMap<ElementClass, usize>,
    /// 子类计数（`false_negative` / `false_positive` / `strength_distorted` / `outside`）。
    subs: BTreeMap<&'static str, usize>,
    /// 最终类不是「计算正确」的构件。
    element_problems: Vec<ElementVerdict>,
    element_problems_total: usize,
    /// 库里的边查过没有（mem 档、读不出都是没查）。
    stored_checked: bool,
    /// 这一根复核里出的岔子（读库失败等），原文。
    note: Option<String>,
    /// 问题构件在 `pe` 上的名字（构件 refno 串 → 名字）；查不到、没名字的不在里面。
    names: BTreeMap<String, String>,
    /// 每个构件的最终类与子类、每个（构件, 面板）对的类。最小交付单元会嵌套（STRU 套 FRMW），
    /// 同一构件会出现在几根里；按库合计时靠这两张表按构件去重，不把一个构件数几遍。
    element_classes: BTreeMap<String, (ElementClass, Option<&'static str>)>,
    pair_classes: BTreeMap<(String, String), AuditClass>,
}

impl RootAudit {
    fn worst(&self) -> Option<ElementClass> {
        ElementClass::ALL
            .into_iter()
            .find(|class| self.classes.get(class).copied().unwrap_or(0) > 0)
    }
}

#[derive(Debug, Default)]
struct Ledger {
    active: BTreeMap<u32, Run>,
    latest: BTreeMap<u32, Value>,
    /// 结论对应的房间模型定义版本（常驻模型换代就变）。变了就清账；判据编在二进制里，改判据要重启，账本来就空了。
    key: String,
    dbnums: BTreeMap<u32, BTreeMap<RefNo, RootAudit>>,
    /// 「复核整库」点名的根数（库上全部生成根 ∪ 投影里的）及点名时的房间模型定义版本；没点过的库没有。
    /// 点名在复核记账之前，换代清账不能清它，快照只认与当前 `key` 同代的。
    expected: BTreeMap<u32, (String, usize)>,
    /// 生成根的类型与名字（「复核整库」从库上枚举时拿到的）。
    unit_names: BTreeMap<RefNo, (String, String)>,
    /// 房间模型里在册却没几何的面板（不闭合、预热失败降级的）。
    missing_panels: Vec<String>,
    /// 房间号为空 / 不合规则、没算归属的房间面板数。
    unnumbered_room_panels: usize,
    queued: usize,
    running: bool,
    skipped_batches: u64,
    last_error: Option<String>,
}

fn class_counts_json(classes: &BTreeMap<ElementClass, usize>) -> Value {
    Value::Object(
        ElementClass::ALL
            .into_iter()
            .map(|class| (class.key().to_string(), json!(classes.get(&class).copied().unwrap_or(0))))
            .collect(),
    )
}

/// 一个库各根的构件类与面板对类按构件（对）合并：同一构件在几根里出现只算一个，取最要紧的类。
fn merged(
    roots: &BTreeMap<RefNo, RootAudit>,
) -> (
    BTreeMap<&str, (ElementClass, Option<&'static str>)>,
    BTreeMap<(&str, &str), AuditClass>,
) {
    let mut elements: BTreeMap<&str, (ElementClass, Option<&'static str>)> = BTreeMap::new();
    let mut pairs: BTreeMap<(&str, &str), AuditClass> = BTreeMap::new();
    for audit in roots.values() {
        for (element, verdict) in &audit.element_classes {
            elements
                .entry(element.as_str())
                .and_modify(|current| {
                    if verdict.0 < current.0 {
                        *current = *verdict;
                    }
                })
                .or_insert(*verdict);
        }
        for ((element, panel), class) in &audit.pair_classes {
            let current = pairs.entry((element.as_str(), panel.as_str())).or_insert(*class);
            if class.severity() > current.severity() {
                *current = *class;
            }
        }
    }
    (elements, pairs)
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
                // 合计按构件（对）去重：嵌套的单元共享构件，按根相加会把一个构件数几遍。
                let (element_class, pair_class) = merged(roots);
                let mut counts: BTreeMap<AuditClass, usize> = BTreeMap::new();
                for class in pair_class.values() {
                    *counts.entry(*class).or_default() += 1;
                }
                let mut classes: BTreeMap<ElementClass, usize> = BTreeMap::new();
                let mut subs: BTreeMap<&'static str, usize> = BTreeMap::new();
                for (class, sub) in element_class.values() {
                    *classes.entry(*class).or_default() += 1;
                    if let Some(sub) = sub {
                        *subs.entry(*sub).or_default() += 1;
                    }
                }
                let pairs = pair_class.len();
                let problems_total = pair_class.values().filter(|class| **class != AuditClass::Agree).count();
                let elements = element_class.len();
                let element_problems_total = element_class.values().filter(|(class, _)| *class != ElementClass::Correct).count();
                let (mut records, mut stored_unchecked, mut audited_at_ms) = (0, 0, 0);
                let mut problems = Vec::new();
                let mut failures = Vec::new();
                let (mut seen_pairs, mut seen_failures) = (BTreeSet::new(), BTreeSet::new());
                let mut element_problems: Vec<(RefNo, &ElementVerdict, &str)> = Vec::new();
                let mut units = Vec::with_capacity(roots.len());
                for (root, audit) in roots {
                    records += audit.records;
                    stored_unchecked += usize::from(!audit.stored_checked);
                    audited_at_ms = audited_at_ms.max(audit.audited_at_ms);
                    for row in &audit.problems {
                        if pair_class.get(&(row.element.as_str(), row.panel.as_str())) == Some(&row.class)
                            && problems.len() < PROBLEMS_PER_DBNUM
                            && seen_pairs.insert((row.element.as_str(), row.panel.as_str()))
                        {
                            problems.push(problem_json(row, &audit.names));
                        }
                    }
                    for failure in &audit.failures {
                        if seen_failures.insert(failure.element.as_str()) && failures.len() < FAILURES_PER_DBNUM {
                            failures.push(json!({ "element": failure.element, "label": failure.label, "error": failure.error }));
                        }
                    }
                    element_problems.extend(
                        audit
                            .element_problems
                            .iter()
                            .map(|verdict| (*root, verdict, audit.names.get(&verdict.element).map(String::as_str).unwrap_or(""))),
                    );
                    let (noun, name) = self.unit_names.get(root).cloned().unwrap_or_default();
                    units.push(json!({
                        "root": root.to_string(),
                        "noun": noun,
                        "name": name,
                        "elements": audit.elements,
                        "classes": Value::Object(
                            audit.classes.iter().map(|(class, n)| (class.key().to_string(), json!(n))).collect()
                        ),
                        "worst": audit.worst().map(ElementClass::key),
                        "stored_checked": audit.stored_checked,
                        "audited_at_ms": audit.audited_at_ms,
                        "note": audit.note,
                    }));
                }
                // 最要紧的类排前面，同类按构件；同一构件在几根里都有问题只列一行（列根号小的那根）。
                element_problems.sort_by(|a, b| a.1.class.cmp(&b.1.class).then_with(|| a.1.element.cmp(&b.1.element)));
                let mut seen_elements = BTreeSet::new();
                let element_problems: Vec<Value> = element_problems
                    .into_iter()
                    .filter(|(_, verdict, _)| seen_elements.insert(verdict.element.as_str()))
                    .take(PROBLEMS_PER_DBNUM)
                    .map(|(root, verdict, name)| verdict_json(root, verdict, name, &self.unit_names))
                    .collect();
                json!({
                    "dbnum": dbnum,
                    "roots": roots.len(),
                    "expected_roots": self.expected.get(dbnum).filter(|(key, _)| *key == self.key).map(|(_, n)| *n),
                    "audited_at_ms": audited_at_ms,
                    "records": records,
                    "pairs": pairs,
                    "counts": counts_json(&counts),
                    "problems_total": problems_total,
                    "problems": problems,
                    "failures_total": seen_failures.len(),
                    "failures": failures,
                    "elements": elements,
                    "classes": class_counts_json(&classes),
                    "subs": subs,
                    "element_problems_total": element_problems_total,
                    "element_problems": element_problems,
                    "stored_unchecked_roots": stored_unchecked,
                    "root_errors": roots.values().filter(|a| a.note.is_some()).count(),
                    "units": units,
                })
            })
            .collect();
        // 开关关着也可能有手动复核的结果：在跑或有结果就照常报，什么都没有才是 disabled。
        let state = if self.running || self.queued > 0 {
            "running"
        } else if self.dbnums.is_empty() {
            if enabled { "empty" } else { "disabled" }
        } else {
            "ok"
        };
        json!({
            "enabled": enabled,
            "state": state,
            "generation": self.key,
            "queued": self.queued,
            "active_runs": self.active.values().map(Run::summary).collect::<Vec<_>>(),
            "last_runs": self.latest.values().filter(|r| r["generation"] == self.key).collect::<Vec<_>>(),
            "verification_scope":"diagnostic",
            "skipped_batches": self.skipped_batches,
            "last_error": self.last_error,
            "problems": self.problem_count(),
            "missing_panels": self.missing_panels.len(),
            "missing_panel_ids": self.missing_panels.iter().take(FAILURES_PER_DBNUM).collect::<Vec<_>>(),
            "unnumbered_room_panels": self.unnumbered_room_panels,
            "dbnums": dbnums,
        })
    }

    /// 最终类不是「计算正确」的构件数（含「房间号缺失」，按构件去重），加上复核里出岔子的根数。
    fn problem_count(&self) -> usize {
        self.dbnums
            .values()
            .map(|roots| {
                merged(roots)
                    .0
                    .values()
                    .filter(|(class, _)| *class != ElementClass::Correct)
                    .count()
                    + roots.values().filter(|audit| audit.note.is_some()).count()
            })
            .sum()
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
            .map(|class| (class.key().to_string(), json!(counts.get(&class).copied().unwrap_or(0))))
            .collect(),
    )
}

fn problem_json(row: &AuditRow, names: &BTreeMap<String, String>) -> Value {
    json!({
        "element": row.element,
        "name": names.get(&row.element).map(String::as_str).unwrap_or(""),
        "label": row.label,
        "panel": row.panel,
        "room": row.room,
        "room_num": row.room_num,
        "class": row.class.key(),
        "production": row.production,
        "relation": format!("{:?}", row.relation),
        "panel_closed": row.panel_closed,
        "overlap_fraction": row.overlap_fraction,
        "overlap_error": row.overlap_error,
    })
}

fn verdict_json(root: RefNo, verdict: &ElementVerdict, name: &str, units: &BTreeMap<RefNo, (String, String)>) -> Value {
    let (unit_noun, unit_name) = units.get(&root).cloned().unwrap_or_default();
    json!({
        "root": root.to_string(),
        "unit_noun": unit_noun,
        "unit_name": unit_name,
        "element": verdict.element,
        "name": name,
        "label": verdict.label,
        "class": verdict.class.key(),
        "sub": verdict.sub,
        "room_nums": verdict.room_nums,
        "detail": verdict.detail,
    })
}

/// 把一根的判定器报告折成账上的一份：面板对按整块面板计数（每对取最严重的证据）；构件按最终类计数，问题只留非「计算正确」。
fn fold(
    report: AuditReport,
    audited_at_ms: u64,
    stored: Option<&HashMap<String, BTreeSet<String>>>,
    missing_panels: &BTreeSet<String>,
    note: Option<String>,
) -> RootAudit {
    let verdicts = crate::room::audit::classify_elements(&report, stored, missing_panels);
    let mut worst = BTreeMap::new();
    let mut audit = RootAudit {
        audited_at_ms,
        records: report.records,
        elements: verdicts.len(),
        stored_checked: stored.is_some(),
        note,
        ..Default::default()
    };
    for row in report.rows {
        let key = (row.element.clone(), row.panel.clone());
        let rank = |r: &AuditRow| {
            (
                r.class.severity(),
                !r.panel_closed,
                matches!(r.relation, crate::room::audit::Relation::Undecidable(_)),
                r.overlap_error.is_some(),
                std::cmp::Reverse((r.label.clone(), r.piece)),
            )
        };
        if worst.get(&key).is_none_or(|old| rank(&row) > rank(old)) {
            worst.insert(key, row);
        }
    }
    for row in worst.into_values() {
        audit.pairs += 1;
        *audit.counts.entry(row.class).or_default() += 1;
        audit.pair_classes.insert((row.element.clone(), row.panel.clone()), row.class);
        if row.class != AuditClass::Agree {
            audit.problems_total += 1;
            if audit.problems.len() < PROBLEMS_PER_DBNUM {
                audit.problems.push(row);
            }
        }
    }
    audit.failures = report.failures;
    for verdict in verdicts {
        audit.element_classes.insert(verdict.element.clone(), (verdict.class, verdict.sub));
        *audit.classes.entry(verdict.class).or_default() += 1;
        if let Some(sub) = verdict.sub {
            *audit.subs.entry(sub).or_default() += 1;
        }
        if verdict.class != ElementClass::Correct {
            audit.element_problems_total += 1;
            if audit.element_problems.len() < PROBLEMS_PER_DBNUM {
                audit.element_problems.push(verdict);
            }
        }
    }
    audit
}

struct Job {
    manual: Option<Run>,
    calculator: Arc<MemoryRoomCalculator>,
    dbnum: u32,
    roots: Vec<RefNo>,
    /// 提交方的 tokio 运行时：读库借它。没有（不在运行时里提交的）就只复核投影里的根、不查库里的边。
    handle: Option<tokio::runtime::Handle>,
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
                let manual_pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(crate::store_ops::concurrency::resident_workers(4))
                    .thread_name(|i| format!("room-manual-{i}"))
                    .build()
                    .ok();
                for mut job in rx {
                    let pool = if job.manual.is_some() {
                        manual_pool.as_ref().unwrap_or(&pool)
                    } else {
                        &pool
                    };
                    {
                        let mut ledger = lock();
                        ledger.queued = ledger.queued.saturating_sub(1);
                        ledger.running = true;
                    }
                    let mut manual = job.manual.take();
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pool.install(|| run(&job, &mut manual))))
                        .unwrap_or_else(|_| Err(anyhow::anyhow!("判定器异常退出")));
                    if let Some(run) = manual.as_mut() {
                        if let Err(error) = &outcome {
                            run.status = "failed";
                            run.error = Some(error.to_string());
                        }
                        run.finished_at_ms = Some(chrono::Utc::now().timestamp_millis() as u64);
                        if let Err(error) = run.save() {
                            run.status = "failed";
                            run.error = Some(error.to_string());
                        }
                    }
                    let mut ledger = lock();
                    ledger.running = false;
                    if let Some(run) = manual {
                        ledger.active.remove(&job.dbnum);
                        ledger.latest.insert(job.dbnum, run.summary());
                    }
                    if let Err(error) = outcome {
                        ledger.last_error = Some(format!("复核 dbnum={} 失败：{error}", job.dbnum));
                    }
                }
            })
            .expect("spawn room audit thread");
        tx
    })
}

/// 一批元素在 `pe` 上的类型与名字；查不到的不在里面。
async fn pe_names(refnos: &[aios_core::RefnoEnum]) -> anyhow::Result<HashMap<aios_core::RefnoEnum, (String, String)>> {
    #[derive(serde::Deserialize)]
    struct Row {
        id: aios_core::RefnoEnum,
        #[serde(default)]
        noun: Option<String>,
        #[serde(default)]
        name: Option<String>,
    }
    let keys: Vec<String> = refnos
        .iter()
        .filter(|refno| refno.is_valid())
        .map(|refno| refno.to_pe_key())
        .collect();
    let mut names = HashMap::new();
    for chunk in keys.chunks(500) {
        let mut response = aios_core::SUL_DB
            .query(format!(
                "SELECT id, noun, name FROM [{}] WHERE record::exists(id);",
                chunk.join(",")
            ))
            .await?
            .check()?;
        for row in response.take::<Vec<Row>>(0)? {
            names.insert(row.id, (row.noun.unwrap_or_default(), row.name.unwrap_or_default()));
        }
    }
    Ok(names)
}

fn run(job: &Job, manual: &mut Option<Run>) -> anyhow::Result<()> {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    let calculator = &job.calculator;
    let key = calculator.definition_version().to_owned();
    let store = ModelMemoryStore::global();
    let missing: BTreeSet<String> = calculator.missing_panels().iter().map(ToString::to_string).collect();
    {
        let mut ledger = lock();
        ledger.missing_panels = missing.iter().cloned().collect();
        ledger.unnumbered_room_panels = calculator.unnumbered_room_panels();
    }
    // mem 档的边不走库（或走进程内的库），对它查「库里的边」会把每个构件都判成过期；只在持久档查。
    let check_stored = !matches!(crate::options::store_mode(), crate::options::StoreMode::Mem);
    let mut fresh = Ledger::default();
    let mut seen = BTreeSet::new();
    if let Some(run) = manual.as_mut() {
        run.status = "running";
        run.begin()?;
        lock().active.insert(job.dbnum, run.clone());
        run.save()?;
    }
    if manual.as_ref().is_some_and(|r| r.cancel.load(std::sync::atomic::Ordering::Acquire)) {
        manual.as_mut().unwrap().status = "cancelled";
        return Ok(());
    }
    use crate::room::model::{BakedRoomInput, RoomInput};
    let mut inventory = aggregate::Inventory::default();
    let mut shared_results = BTreeMap::<RefNo, aggregate::Shared>::new();
    if let Some(run) = manual.as_mut() {
        let handle = job.handle.as_ref().ok_or_else(|| anyhow::anyhow!("没有复核运行时"))?;
        fn freeze(g: &impl RoomInput) -> BakedRoomInput {
            BakedRoomInput {
                element: g.element(),
                label: g.label(),
                world_bounds: g.world_bounds(),
                mesh_id: g.mesh_id().to_owned(),
                mesh_to_world: g.mesh_to_world(),
            }
        }
        for (i, root) in job.roots.iter().enumerate() {
            if run.cancel.load(std::sync::atomic::Ordering::Acquire) {
                run.status = "cancelled";
                return Ok(());
            }
            if i % 32 == 0 {
                if check_stored && handle.block_on(runs::watermark(job.dbnum))? != run.watermark {
                    run.status = "invalidated";
                    return Ok(());
                }
                lock().active.insert(job.dbnum, run.clone());
            }
            let inputs = if check_stored {
                let id = crate::model_domain::generation_root::refno_from_e3d(*root);
                match handle.block_on(crate::model::record_reader::durable_records_of_root(&aios_core::SUL_DB, id)) {
                    Ok(rows) => crate::room::model::durable_room_inputs(&rows).iter().map(freeze).collect(),
                    Err(e) => {
                        inventory.incomplete = true;
                        inventory.notes.insert(*root, format!("从库上读这一根的几何失败：{e:#}"));
                        run.scanned_roots += 1;
                        continue;
                    }
                }
            } else {
                store.records_of_root(ProjectionScope::Current, *root).iter().map(freeze).collect()
            };
            inventory.collect(*root, inputs, calculator);
            run.scanned_roots += 1;
        }
    }
    let mut replay = replay::Replay::default();
    if let (Some(run), Some(handle)) = (
        manual.as_mut(),
        job.handle.as_ref().filter(|_| check_stored),
    ) {
        match handle.block_on(replay::verify(job, run, &inventory)) {
            Ok(proof) => replay = proof,
            Err(error) => {
                log::warn!("房间源重放未完成 {error:#}");
                run.library_rows(vec![json!({"kind":"source_unverified","status":"unknown","reason":"source_unverified"})])?;
            }
        }
    }
    let mut batches = inventory.distribute();
    let shadow = manual.as_ref().map(|_| crate::room::audit::shadow::Shadow::new(calculator));
    for root in &job.roots {
        let mut extra = Vec::new();
        if let Some(run) = manual.as_ref() {
            if run.cancel.load(std::sync::atomic::Ordering::Acquire) {
                manual.as_mut().unwrap().status = "cancelled";
                return Ok(());
            }
        }
        if let (Some(run), Some(handle)) = (manual.as_mut(), job.handle.as_ref()) {
            if check_stored && run.processed % 32 == 0 && handle.block_on(runs::watermark(job.dbnum))? != run.watermark {
                run.status = "invalidated";
                return Ok(());
            }
        }
        let mut note = inventory.notes.remove(root);
        if let Some(row) = replay.roots.remove(root) {
            if row["status"] == "info" && row["empty"] == true && note.as_deref() == Some(aggregate::EMPTY) {
                note = None;
            }
            extra.push(row);
        }
        let mut batch = batches.remove(root).unwrap_or_default();
        let mut report = if let (Some(shadow), Some(run)) = (&shadow, manual.as_mut()) {
            let report = crate::room::audit::audit_inputs(calculator, &batch.inputs);
            run.shared_elements += batch.others.len();
            extra.append(&mut batch.evidence);
            for mut item in shadow.inspect(calculator, &batch.inputs, &report, &run.cancel) {
                if inventory.incomplete || item["element"].as_str().is_some_and(|s| batch.conflicts.contains(s)) {
                    // 仍保留独立求交的原始结果。输入不完整只降低可信度，不抹掉已观察到的差异。
                    evidence::mark_incomplete(&mut item);
                }
                extra.push(item);
            }
            report
        } else {
            let projected = store.records_of_root(ProjectionScope::Current, *root);
            if let (Some(handle), true) = (&job.handle, projected.is_empty()) {
                let id = crate::model_domain::generation_root::refno_from_e3d(*root);
                match handle.block_on(crate::model::record_reader::durable_records_of_root(&aios_core::SUL_DB, id)) {
                    Ok(rows) => crate::room::audit::audit_inputs(calculator, &crate::room::model::durable_room_inputs(&rows)),
                    Err(e) => {
                        note = Some(format!("从库上读这一根的几何失败：{e:#}"));
                        AuditReport::default()
                    }
                }
            } else {
                crate::room::audit::audit_records(calculator, &projected)
            }
        };
        let mut stored = match &job.handle {
            // 没有构件的根（空根、几何全删了）没有边可查，算查过。
            Some(_) if check_stored && report.elements.is_empty() && note.is_none() => Some(HashMap::new()),
            Some(handle) if check_stored && !report.elements.is_empty() => {
                match handle.block_on(crate::room::audit::storage::load(&report)) {
                    Ok(stored) => {
                        report.unresolved_owners = stored.unresolved;
                        report.stored_issues = stored.issues;
                        Some(stored.panels)
                    }
                    Err(error) => {
                        note.get_or_insert_with(|| format!("读库里这一根的房间边失败：{error:#}"));
                        None
                    }
                }
            }
            _ => None,
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if let Some(run) = manual.as_mut() {
            seen.extend(report.elements.keys().cloned());
            run.distinct_elements = seen.len();
            if let Some(handle) = job.handle.as_ref().filter(|_| check_stored) {
                match handle.block_on(crate::room::audit::storage::query_results(&report, &missing)) {
                    Ok(items) => extra.extend(items),
                    Err(error) => extra.push(json!({"kind":"query_unavailable","status":"unknown","detail":error.to_string()})),
                }
            }
            if run.processed == 0 {
                if let Some(shadow) = &shadow {
                    extra.extend(shadow.errors.iter().cloned());
                }
                extra.extend(missing.iter().map(|p| json!({"kind":"missing_panel","panel":p,"status":"unknown"})));
                let map = calculator.room_panel_map();
                let numbered: BTreeSet<_> = map.rooms.iter().flat_map(|r| r.panels.iter().map(ToString::to_string)).collect();
                let all: BTreeSet<_> = map.all_panels.iter().map(ToString::to_string).collect();
                extra.extend(
                    all.difference(&numbered)
                        .map(|p| json!({"kind":"unnumbered_panel","panel":p,"status":"unknown"})),
                );
            }
            extra.push(inventory.root_row(*root, &report, &batch.inputs, stored.is_some(), note.is_some()));
            run.append(*root, &report, stored.as_ref(), &missing, note.as_deref(), &extra)?;
            if run.processed % 32 == 0 {
                run.save()?;
            }
            lock().active.insert(job.dbnum, run.clone());
        }
        for (element, owners) in batch.others {
            let count = batch.inputs.iter().filter(|v| v.element.to_string() == element).count();
            for other in owners {
                shared_results
                    .entry(other)
                    .or_default()
                    .copy(&element, &report, stored.as_ref(), count);
            }
        }
        if let Some(shared) = shared_results.remove(root) {
            shared.merge(&mut report, &mut stored);
        }
        let mut audit = fold(report, now, stored.as_ref(), &missing, note);
        if let Some(nodes) = extra.iter()
            .find(|item| item["kind"] == "root_replay" && item["status"] == "unknown")
            .and_then(|item| item["unverified_nodes"].as_array())
        {
            let first = nodes.iter().filter_map(Value::as_str).take(5).collect::<Vec<_>>().join("、");
            audit.note = Some(format!("空根有 {} 个待核节点，包括 {first}", nodes.len()));
        }
        // 名字只为显示：查这一根和它的问题构件，查不出就不显示，不影响结论。
        let mut unit_name = None;
        if let Some(handle) = &job.handle {
            let root_refno = crate::model_domain::generation_root::refno_from_e3d(*root);
            let mut refnos: Vec<aios_core::RefnoEnum> = audit
                .element_problems
                .iter()
                .map(|verdict| aios_core::RefnoEnum::from(verdict.element.as_str()))
                .collect();
            refnos.push(root_refno);
            let names = handle.block_on(pe_names(&refnos)).unwrap_or_default();
            for verdict in &audit.element_problems {
                if let Some((_, name)) = names.get(&aios_core::RefnoEnum::from(verdict.element.as_str())) {
                    if !name.is_empty() {
                        audit.names.insert(verdict.element.clone(), name.clone());
                    }
                }
            }
            unit_name = names.get(&root_refno).cloned();
        }
        let mut shared;
        let ledger = if manual.is_some() {
            &mut fresh
        } else {
            shared = lock();
            &mut *shared
        };
        if manual.is_none() {
            ledger.expected.remove(&job.dbnum);
            // 自动更新后不能把上一次手动验收当作当前库的结论。历史仍可按轮读取。
            ledger.latest.remove(&job.dbnum);
        }
        ledger.record(&key, job.dbnum, *root, audit);
        if let Some((noun, name)) = unit_name {
            let entry = ledger.unit_names.entry(*root).or_default();
            if entry.0.is_empty() {
                entry.0 = noun;
            }
            if entry.1.is_empty() {
                entry.1 = name;
            }
        }
    }
    if let Some(run) = manual {
        if run.cancel.load(std::sync::atomic::Ordering::Acquire) {
            run.status = "cancelled";
            return Ok(());
        }
        let handle = job.handle.as_ref().ok_or_else(|| anyhow::anyhow!("没有复核运行时"))?;
        run.status = "finalizing";
        run.save()?;
        lock().active.insert(job.dbnum, run.clone());
        if check_stored {
            let mut sources=handle.block_on(crate::room::audit::storage::source_missing(
                job.dbnum, &job.roots, &seen, calculator,
            ))?;
            for row in &mut sources {
                if let Some(reason)=row["element"].as_str().and_then(|id|replay.reasons.get(id)) {
                    if row["noun"]==reason["noun"] {
                        row["kind"]=json!("source_explained");
                        row["status"]=json!("info");
                        row["proof"]=reason.clone();
                    }
                }
            }
            if let Some(total)=replay.rows.iter_mut().find(|r|r["kind"]=="source_replay") {
                total["without_instances"]=json!(sources.len());
            }
            run.library_rows(sources)?;
            run.library_rows(replay.rows)?;
            run.library_rows(handle.block_on(crate::room::audit::storage::inventory(job.dbnum, calculator, &seen, &run.cancel))?)?;
        } else {
            run.library_rows(vec![])?;
        }
        if run.cancel.load(std::sync::atomic::Ordering::Acquire) {
            run.status = "cancelled";
            return Ok(());
        }
        let current = handle.block_on(async { crate::room::edge_recompute::TaskRoomCalculator::freeze() });
        if current.frozen().is_none_or(|c| c.definition_version() != key)
            || (check_stored && handle.block_on(runs::watermark(job.dbnum))? != run.watermark)
        {
            run.status = "invalidated";
            return Ok(());
        }
        run.complete()?;
        let mut live = lock();
        if live.key != key {
            live.dbnums.clear();
            live.key = key.clone();
        }
        live.dbnums.insert(job.dbnum, fresh.dbnums.remove(&job.dbnum).unwrap_or_default());
        live.unit_names.extend(fresh.unit_names);
        live.expected.insert(job.dbnum, (key, job.roots.len()));
    }
    Ok(())
}

#[derive(Debug)]
pub struct QueueFull;
impl std::fmt::Display for QueueFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("复核队列已满，请稍后重试")
    }
}
impl std::error::Error for QueueFull {}

fn enqueue(job: Job) -> anyhow::Result<Option<Ticket>> {
    let mut ledger = lock();
    let manual = job.manual.clone();
    if manual.is_some() {
        if let Some(active) = ledger.active.get(&job.dbnum) {
            return Ok(Some(active.ticket.clone()));
        }
    }
    match sender().try_send(job) {
        Ok(()) => {
            ledger.queued += 1;
            if let Some(run) = manual {
                let ticket = run.ticket.clone();
                ledger.active.insert(ticket.dbnum, run);
                Ok(Some(ticket))
            } else {
                Ok(None)
            }
        }
        Err(TrySendError::Full(job)) => {
            if job.manual.is_none() {
                ledger.skipped_batches += 1;
                ledger.last_error = Some(format!("队列满，库 {} 跳过 {} 根", job.dbnum, job.roots.len()));
            }
            Err(QueueFull.into())
        }
        Err(TrySendError::Disconnected(_)) => {
            ledger.last_error = Some("复核线程不可用".into());
            anyhow::bail!("复核线程不可用")
        }
    }
}
/// 交一批给后台复核。开关关着、没有根时什么都不做；队列满了这一批记作跳过。不阻塞调用方。
pub fn submit(calculator: Arc<MemoryRoomCalculator>, dbnum: u32, roots: Vec<RefNo>) {
    if !crate::options::room_audit() || roots.is_empty() {
        return;
    }
    let _ = enqueue(Job {
        manual: None,
        calculator,
        dbnum,
        roots,
        handle: tokio::runtime::Handle::try_current().ok(),
    });
}

/// 「复核整库」：冻一台计算器，把这个库**全部生成根**交给后台——库上枚举的（与整库房间重算同一来源，
/// 重启前发布的也在）并上投影里的。返回交了多少根。
pub async fn submit_dbnum(dbnum: u32) -> anyhow::Result<usize> {
    Ok(start(dbnum).await?.roots)
}
pub async fn start(dbnum: u32) -> anyhow::Result<Ticket> {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    use crate::model_domain::generation_root::{configured_delivery_unit_types, enumerate_durable_generation_roots, refno_to_e3d};
    if let Some(run) = lock().active.get(&dbnum) {
        return Ok(run.ticket.clone());
    }
    crate::room::gate::require_room_resident_ready().map_err(anyhow::Error::msg)?;
    let watermark = if crate::options::store_mode().is_durable() {
        runs::watermark(dbnum).await?
    } else {
        Value::Null
    };
    let calculator = match crate::room::edge_recompute::TaskRoomCalculator::freeze() {
        crate::room::edge_recompute::TaskRoomCalculator::Frozen(calculator) => calculator,
        crate::room::edge_recompute::TaskRoomCalculator::Unavailable(reason) => anyhow::bail!(reason),
        crate::room::edge_recompute::TaskRoomCalculator::Disabled => anyhow::bail!("房间计算关着"),
    };
    let mut roots: BTreeSet<RefNo> = ModelMemoryStore::global()
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| aios_e3d_record::refno_route::refno_dbnum_of(*root) == Some(dbnum))
        .collect();
    let mut names = Vec::new();
    match enumerate_durable_generation_roots(dbnum, &configured_delivery_unit_types()).await {
        Ok(found) => {
            for unit in found {
                let root = refno_to_e3d(unit.root);
                roots.insert(root);
                names.push((root, (unit.noun, unit.name)));
            }
        }
        Err(error) => anyhow::bail!("dbnum={dbnum} 无法枚举全部生成根：{error:#}"),
    }
    lock().unit_names.extend(names);
    let manual = Some(Run::new(dbnum, roots.len(), calculator.definition_version().to_owned(), watermark));
    enqueue(Job {
        manual,
        calculator,
        dbnum,
        roots: roots.into_iter().collect(),
        handle: Some(tokio::runtime::Handle::current()),
    })?
    .ok_or_else(|| anyhow::anyhow!("复核未入队"))
}

/// 全部库的提交回执。已经入队的任务不会因后续某个库被拒而撤回。
#[derive(Debug, Default, serde::Serialize)]
pub struct Submission {
    pub accepted: Vec<Ticket>,
    pub rejected: BTreeMap<u32, String>,
}

async fn submit_each<F, Fut>(dbnums: BTreeSet<u32>, mut submit_one: F) -> anyhow::Result<Submission>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Ticket>>,
{
    let mut batch = Submission::default();
    let mut first_error = None;
    for dbnum in dbnums {
        match submit_one(dbnum).await {
            Ok(ticket) => batch.accepted.push(ticket),
            Err(error) => {
                let reason = if error.is::<QueueFull>() { "queue_full" } else { "unavailable" };
                batch.rejected.insert(dbnum, reason.to_string());
                first_error.get_or_insert(error);
            }
        }
    }
    if batch.accepted.is_empty() {
        return Err(first_error.unwrap_or_else(|| anyhow::anyhow!("没有含房间的库可复核")));
    }
    Ok(batch)
}

/// 范围沿用在册房间所属库与当前投影所属库的并集。自动复核开关不限制手动任务。
pub async fn submit_all() -> anyhow::Result<Submission> {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    let mut dbnums = crate::room::resident::current_for_calculation()?.room_dbnums();
    dbnums.extend(ModelMemoryStore::global().roots(ProjectionScope::Current).into_iter()
        .filter_map(aios_e3d_record::refno_route::refno_dbnum_of));
    submit_each(dbnums, start).await
}

/// `GET /api/v1/rooms/audit` 的答复体。
pub fn snapshot() -> Value {
    lock().snapshot(crate::options::room_audit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::audit::{MemberRelation, ProductionEdge, Relation};

    #[tokio::test]
    async fn batch_preserves_accepted_tickets_on_partial_failure() {
        let accepted = submit_each(BTreeSet::from([1,2,3]), |dbnum| async move {
            if dbnum == 2 { return Err(QueueFull.into()); }
            Ok(Ticket { dbnum, roots: 3, run_id: dbnum.to_string() })
        }).await.unwrap();
        assert_eq!(accepted.accepted.iter().map(|r| r.dbnum).collect::<Vec<_>>(), [1,3]);
        assert_eq!(accepted.rejected[&2], "queue_full");
        let err = submit_each(BTreeSet::from([1]), |_| async { Err(QueueFull.into()) }).await.unwrap_err();
        assert!(err.is::<QueueFull>());
    }

    /// 生产对漏判那一类不写边，其余都写。
    fn row(element: &str, panel: &str, piece: usize, class: AuditClass) -> AuditRow {
        AuditRow {
            element: element.into(),
            label: format!("{element}-label"),
            panel: panel.into(),
            piece,
            room: "9_1".into(),
            room_num: "R101".into(),
            production: (class != AuditClass::FalseNegative).then_some(ProductionEdge {
                center_dist: 1.,
                inside_count: 8,
                relation: Some(MemberRelation::Intersecting),
                overlap_fraction: None,
            }),
            relation: Relation::Undecidable("test".into()),
            panel_closed: true,
            overlap_fraction: None,
            overlap_error: None,
            class,
        }
    }

    fn report(rows: Vec<AuditRow>) -> AuditReport {
        let mut elements: BTreeMap<String, String> = rows.iter().map(|row| (row.element.clone(), row.label.clone())).collect();
        elements.insert("bad".into(), "bad-label".into());
        AuditReport {
            unresolved_owners: Default::default(),
            stored_issues: Default::default(),
            records: 3,
            rows,
            failures: vec![RecordFailure {
                element: "bad".into(),
                label: "bad-label".into(),
                error: "no mesh".into(),
            }],
            elements,
        }
    }

    fn fold_plain(report: AuditReport, at: u64) -> RootAudit {
        fold(report, at, None, &BTreeSet::new(), None)
    }

    #[test]
    fn the_worst_instance_survives_in_both_orders() {
        let mut rows = vec![row("e", "p", 0, AuditClass::Agree), row("e", "p", 1, AuditClass::FalseNegative)];
        for _ in 0..2 {
            let audit = fold_plain(report(rows.clone()), 1);
            assert_eq!(audit.problems_total, 1);
            assert_eq!(audit.problems[0].class, AuditClass::FalseNegative);
            rows.reverse();
        }
    }

    #[test]
    fn a_panel_with_several_pieces_counts_once_and_each_element_gets_one_final_class() {
        let audit = fold_plain(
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

        assert_eq!(audit.elements, 4);
        assert_eq!(audit.classes[&ElementClass::Correct], 1);
        assert_eq!(audit.classes[&ElementClass::Wrong], 1);
        assert_eq!(audit.classes[&ElementClass::Undecidable], 1);
        assert_eq!(
            audit.classes[&ElementClass::ElementModelMissing],
            1,
            "复核不下去的构件归「构件模型缺失」"
        );
        assert_eq!(audit.subs["false_negative"], 1);
        assert_eq!(audit.element_problems_total, 3);
        assert_eq!(audit.worst(), Some(ElementClass::ElementModelMissing));
        assert!(!audit.stored_checked);
    }

    #[test]
    fn stored_edges_on_a_failed_panel_or_off_the_computed_set_are_called_out_and_a_lone_element_has_no_room() {
        let mut rep = report(vec![row("e1", "p", 0, AuditClass::Agree), row("e2", "p", 0, AuditClass::Agree)]);
        rep.elements.insert("e4".into(), "e4-label".into());
        let stored = HashMap::from([
            ("e1".to_string(), BTreeSet::from(["p".to_string(), "x".to_string()])),
            ("e2".to_string(), BTreeSet::from(["q".to_string()])),
        ]);
        let missing = BTreeSet::from(["x".to_string()]);
        let verdicts = crate::room::audit::classify_elements(&rep, Some(&stored), &missing);
        let class_of = |element: &str| verdicts.iter().find(|v| v.element == element).map(|v| (v.class, v.sub));
        assert_eq!(class_of("e1"), Some((ElementClass::RoomModelFailed, None)), "库里挂在坏面板上");
        assert_eq!(class_of("e2"), Some((ElementClass::StaleEdge, None)), "库里存 q、应为 p");
        assert_eq!(
            class_of("e4"),
            Some((ElementClass::NoRoom, Some("outside"))),
            "没有候选面板的构件也出结论"
        );
        let audit = fold(rep, 0, Some(&stored), &missing, None);
        assert!(audit.stored_checked);
        assert_eq!(audit.classes.get(&ElementClass::Correct), None);
    }

    #[test]
    fn problems_past_the_cap_are_counted_but_not_kept() {
        let rows = (0..PROBLEMS_PER_DBNUM + 5)
            .map(|i| row(&format!("e{i}"), "p", 0, AuditClass::FalsePositive))
            .collect();
        let audit = fold_plain(report(rows), 0);
        assert_eq!(audit.problems_total, PROBLEMS_PER_DBNUM + 5);
        assert_eq!(audit.problems.len(), PROBLEMS_PER_DBNUM);
        assert_eq!(audit.element_problems_total, PROBLEMS_PER_DBNUM + 6);
        assert_eq!(audit.element_problems.len(), PROBLEMS_PER_DBNUM);
    }

    #[test]
    fn a_regenerated_root_replaces_its_entry_and_a_new_room_generation_clears_the_ledger() {
        let mut ledger = Ledger::default();
        let (a, b) = (RefNo::new(7997, 1), RefNo::new(7997, 2));
        ledger.expected.insert(7997, ("g1|v1".into(), 2));
        ledger.unit_names.insert(a, ("BRAN".into(), "/B1".into()));
        ledger.record(
            "g1|v1",
            7997,
            a,
            fold_plain(report(vec![row("e1", "p", 0, AuditClass::FalseNegative)]), 1),
        );
        ledger.record("g1|v1", 7997, b, fold_plain(report(vec![row("e2", "p", 0, AuditClass::Agree)]), 2));
        ledger.record("g1|v1", 7997, a, fold_plain(report(vec![row("e1", "p", 0, AuditClass::Agree)]), 3));
        let snap = ledger.snapshot(true);
        let db = &snap["dbnums"][0];
        assert_eq!(snap["state"], "ok");
        assert_eq!(db["counts"]["agree"], 2);
        assert_eq!(db["problems_total"], 0);
        // 两根里复核不下去的是同一个构件 bad，按构件去重只算一个问题。
        assert_eq!(snap["problems"], 1);
        assert_eq!(db["audited_at_ms"], 3);
        assert_eq!(db["expected_roots"], 2);
        assert_eq!(db["classes"]["correct"], 2);
        assert_eq!(db["classes"]["element_model_missing"], 1);
        assert_eq!(db["elements"], 3);
        assert_eq!(db["classes"]["wrong"], 0);
        assert_eq!(db["stored_unchecked_roots"], 2);
        assert_eq!(db["units"][0]["name"], "/B1");
        assert_eq!(db["units"][0]["worst"], "element_model_missing");
        assert_eq!(db["element_problems"][0]["unit_noun"], "BRAN");

        ledger.record("g2|v1", 1112, a, fold_plain(AuditReport::default(), 4));
        let snap = ledger.snapshot(true);
        assert_eq!(snap["dbnums"].as_array().unwrap().len(), 1, "换代后旧库的结论清掉");
        assert_eq!(snap["dbnums"][0]["dbnum"], 1112);
        assert_eq!(snap["dbnums"][0]["expected_roots"], Value::Null);
        assert_eq!(snap["dbnums"][0]["units"][0]["worst"], Value::Null, "空根没有最差类");
    }

    #[test]
    fn an_element_shared_by_nested_units_counts_once_per_dbnum_with_its_worst_class() {
        // STRU 套 FRMW：e1 在两根里都有；外层那根里它计算正确，内层那根里库里的边过期。
        let mut ledger = Ledger::default();
        let (outer, inner) = (RefNo::new(7997, 1), RefNo::new(7997, 2));
        let stored = HashMap::from([("e1".to_string(), BTreeSet::from(["q".to_string()]))]);
        ledger.record(
            "g|v",
            7997,
            outer,
            fold_plain(report(vec![row("e1", "p", 0, AuditClass::Agree)]), 1),
        );
        ledger.record(
            "g|v",
            7997,
            inner,
            fold(
                report(vec![row("e1", "p", 0, AuditClass::Agree)]),
                2,
                Some(&stored),
                &BTreeSet::new(),
                None,
            ),
        );
        let snap = ledger.snapshot(true);
        let db = &snap["dbnums"][0];
        assert_eq!(db["elements"], 2, "e1 与 bad，各算一次");
        assert_eq!(db["classes"]["stale_edge"], 1);
        assert_eq!(db["classes"]["correct"], 0, "同一构件取最要紧的类");
        assert_eq!(db["classes"]["element_model_missing"], 1);
        assert_eq!(db["pairs"], 1);
        assert_eq!(db["failures_total"], 1);
        assert_eq!(db["element_problems"].as_array().unwrap().len(), 2, "bad 只列一行");
        assert_eq!(snap["problems"], 2);
        assert_eq!(db["units"].as_array().unwrap().len(), 2, "单元视图仍是每根一行");
        assert_eq!(db["units"][1]["classes"]["stale_edge"], 1);
    }

    #[test]
    fn problem_elements_carry_their_pe_names_and_unnamed_ones_stay_empty() {
        let mut ledger = Ledger::default();
        let mut audit = fold_plain(report(vec![row("e1", "p", 0, AuditClass::FalseNegative)]), 1);
        audit.names.insert("e1".into(), "/E1".into());
        ledger.record("g1|v1", 7997, RefNo::new(7997, 1), audit);
        let snap = ledger.snapshot(true);
        let rows = snap["dbnums"][0]["element_problems"].as_array().unwrap().clone();
        let name_of = |element: &str| rows.iter().find(|p| p["element"] == element).map(|p| p["name"].clone());
        assert_eq!(name_of("e1"), Some(json!("/E1")));
        assert_eq!(name_of("bad"), Some(json!("")), "查不到名字的构件留空，网页退回标签");
    }

    #[test]
    fn a_closed_switch_reports_disabled_only_when_empty_and_shows_manual_entries() {
        assert_eq!(Ledger::default().snapshot(false)["state"], "disabled");
        assert_eq!(Ledger::default().snapshot(true)["state"], "empty");
        let mut ledger = Ledger::default();
        ledger.record("g|v", 1, RefNo::new(1, 1), fold_plain(AuditReport::default(), 0));
        assert_eq!(ledger.snapshot(false)["state"], "ok");
    }
}
