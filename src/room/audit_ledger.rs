//! 房间计算复核账（`room_audit` 开关，只读）：每批生成完、或点「复核整库」时，用同一台冻结的房间计算器对这些根跑
//! [`crate::room::audit`] 判定器，按**构件**定一个最终类（[`ElementClass`]），按根（= 最小交付单元）汇总，
//! 供 `GET /api/v1/rooms/audit` 与部署面板读。
//!
//! - 不改房间边、不影响生成成败；结果只在进程内存里，重启清空。
//! - 复核在**一条专用后台线程**上跑（判定器内部的 rayon 并行限在一台单线程池里），不抢生成的线程池。
//! - 投影里没有的根（重启前发布的）经 `durable_records_of_root` 从库上读回几何；持久档再读一次这一根构件的
//!   `room_relate`，与当前计算对比出「库里的边过期」。库读借提交方的 tokio 运行时（`Handle::block_on`）。
//! - 队列有上限 [`QUEUE_CAP`]；满了这一批不复核，只记进 `skipped_batches`，面板照实显示。
//! - 按根记：同一根再复核就覆盖它那一份；房间模型换代（定义版本变），整本账清空（旧结论对不上新模型）。

use aios_surreal_compat::TakeSerde;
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
    /// 非 `Agree` 的（构件, 面板）对，每对一行（取第一片）。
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
        ElementClass::ALL.into_iter().find(|class| self.classes.get(class).copied().unwrap_or(0) > 0)
    }
}

#[derive(Debug, Default)]
struct Ledger {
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
) -> (BTreeMap<&str, (ElementClass, Option<&'static str>)>, BTreeMap<(&str, &str), AuditClass>) {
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
            pairs.entry((element.as_str(), panel.as_str())).or_insert(*class);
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
                let element_problems_total =
                    element_class.values().filter(|(class, _)| *class != ElementClass::Correct).count();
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
                        if problems.len() < PROBLEMS_PER_DBNUM && seen_pairs.insert((row.element.as_str(), row.panel.as_str())) {
                            problems.push(problem_json(row, &audit.names));
                        }
                    }
                    for failure in &audit.failures {
                        if seen_failures.insert(failure.element.as_str()) && failures.len() < FAILURES_PER_DBNUM {
                            failures.push(json!({ "element": failure.element, "label": failure.label, "error": failure.error }));
                        }
                    }
                    element_problems.extend(audit.element_problems.iter().map(|verdict| {
                        (*root, verdict, audit.names.get(&verdict.element).map(String::as_str).unwrap_or(""))
                    }));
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
                merged(roots).0.values().filter(|(class, _)| *class != ElementClass::Correct).count()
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

/// 把一根的判定器报告折成账上的一份：面板对按整块面板计数（每对取第一片）；构件按最终类计数，问题只留非「计算正确」。
fn fold(
    report: AuditReport,
    audited_at_ms: u64,
    stored: Option<&HashMap<String, BTreeSet<String>>>,
    missing_panels: &BTreeSet<String>,
    note: Option<String>,
) -> RootAudit {
    let verdicts = crate::room::audit::classify_elements(&report, stored, missing_panels);
    let mut seen = BTreeSet::new();
    let mut audit = RootAudit {
        audited_at_ms,
        records: report.records,
        elements: verdicts.len(),
        stored_checked: stored.is_some(),
        note,
        ..Default::default()
    };
    for row in report.rows {
        if !seen.insert((row.element.clone(), row.panel.clone())) {
            continue;
        }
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

/// 这一根构件在库里 `room_relate` 上挂着的面板。
async fn stored_panels(elements: &BTreeMap<String, String>) -> anyhow::Result<HashMap<String, BTreeSet<String>>> {
    use aios_core::RefnoEnum;
    let refnos: Vec<RefnoEnum> = elements.keys().map(|element| RefnoEnum::from(element.as_str())).collect();
    let history = crate::room::model::ElementRoomHistory::load(&refnos).await?;
    Ok(refnos
        .iter()
        .map(|refno| (refno.to_string(), history.panels_of(*refno).iter().map(ToString::to_string).collect()))
        .collect())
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
    let keys: Vec<String> = refnos.iter().filter(|refno| refno.is_valid()).map(|refno| refno.to_pe_key()).collect();
    let mut names = HashMap::new();
    for chunk in keys.chunks(500) {
        let mut response = aios_core::SUL_DB
            .query(format!("SELECT id, noun, name FROM [{}] WHERE record::exists(id);", chunk.join(",")))
            .await?
            .check()?;
        for row in response.take_serde::<Vec<Row>>(0)? {
            names.insert(row.id, (row.noun.unwrap_or_default(), row.name.unwrap_or_default()));
        }
    }
    Ok(names)
}

fn run(job: &Job) {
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
    for root in &job.roots {
        let mut note = None;
        let projected = store.records_of_root(ProjectionScope::Current, *root);
        let report = match (&job.handle, projected.is_empty()) {
            (Some(handle), true) => {
                let refno = crate::model_domain::generation_root::refno_from_e3d(*root);
                match handle.block_on(crate::model::record_reader::durable_records_of_root(&aios_core::SUL_DB, refno)) {
                    Ok(rows) => crate::room::audit::audit_inputs(calculator, &crate::room::model::durable_room_inputs(&rows)),
                    Err(error) => {
                        note = Some(format!("从库上读这一根的几何失败：{error:#}"));
                        AuditReport::default()
                    }
                }
            }
            _ => crate::room::audit::audit_records(calculator, &projected),
        };
        let stored = match &job.handle {
            // 没有构件的根（空根、几何全删了）没有边可查，算查过。
            Some(_) if check_stored && report.elements.is_empty() && note.is_none() => Some(HashMap::new()),
            Some(handle) if check_stored && !report.elements.is_empty() => match handle.block_on(stored_panels(&report.elements)) {
                Ok(stored) => Some(stored),
                Err(error) => {
                    note.get_or_insert_with(|| format!("读库里这一根的房间边失败：{error:#}"));
                    None
                }
            },
            _ => None,
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let mut audit = fold(report, now, stored.as_ref(), &missing, note);
        // 名字只为显示：查这一根和它的问题构件，查不出就不显示，不影响结论。
        let mut unit_name = None;
        if let Some(handle) = &job.handle {
            let root_refno = crate::model_domain::generation_root::refno_from_e3d(*root);
            let mut refnos: Vec<aios_core::RefnoEnum> =
                audit.element_problems.iter().map(|verdict| aios_core::RefnoEnum::from(verdict.element.as_str())).collect();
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
        let mut ledger = lock();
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
}

fn enqueue(job: Job) {
    lock().queued += 1;
    match sender().try_send(job) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            let mut ledger = lock();
            ledger.queued = ledger.queued.saturating_sub(1);
            ledger.skipped_batches += 1;
        }
    }
}

/// 交一批给后台复核。开关关着、没有根时什么都不做；队列满了这一批记作跳过。不阻塞调用方。
pub fn submit(calculator: Arc<MemoryRoomCalculator>, dbnum: u32, roots: Vec<RefNo>) {
    if !crate::options::room_audit() || roots.is_empty() {
        return;
    }
    enqueue(Job { calculator, dbnum, roots, handle: tokio::runtime::Handle::try_current().ok() });
}

/// 「复核整库」：冻一台计算器，把这个库**全部生成根**交给后台——库上枚举的（与整库房间重算同一来源，
/// 重启前发布的也在）并上投影里的。返回交了多少根。
pub async fn submit_dbnum(dbnum: u32) -> anyhow::Result<usize> {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    use crate::model_domain::generation_root::{
        configured_delivery_unit_types, enumerate_durable_generation_roots, refno_to_e3d,
    };
    let calculator = match crate::room::edge_recompute::TaskRoomCalculator::freeze() {
        crate::room::edge_recompute::TaskRoomCalculator::Frozen(calculator) => calculator,
        crate::room::edge_recompute::TaskRoomCalculator::Unavailable(reason) => anyhow::bail!(reason),
        crate::room::edge_recompute::TaskRoomCalculator::Disabled => anyhow::bail!("房间计算关着"),
    };
    let mut roots: BTreeSet<RefNo> = ModelMemoryStore::global()
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| root.dbno() == dbnum)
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
        Err(error) if !roots.is_empty() => {
            lock().last_error = Some(format!("dbnum={dbnum} 库上的生成根取不出，只复核本进程生成过的 {} 根：{error:#}", roots.len()));
        }
        Err(error) => anyhow::bail!("dbnum={dbnum} 库上的生成根取不出：{error:#}"),
    }
    let n = roots.len();
    {
        let mut ledger = lock();
        ledger.expected.insert(dbnum, (calculator.definition_version().to_owned(), n));
        ledger.unit_names.extend(names);
    }
    if n > 0 {
        enqueue(Job { calculator, dbnum, roots: roots.into_iter().collect(), handle: tokio::runtime::Handle::try_current().ok() });
    }
    Ok(n)
}

/// 手动复核全部库：常驻房间模型里含房间的库并上投影里出现过的库，逐库交 [`submit_dbnum`]。
/// 与 `room_audit` 开关无关（开关只管生成过程中的自动复核）。返回每库交了多少根。
pub async fn submit_all() -> anyhow::Result<Vec<(u32, usize)>> {
    use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
    let mut dbnums: BTreeSet<u32> = crate::room::resident::current_for_calculation()?.room_dbnums();
    dbnums.extend(ModelMemoryStore::global().roots(ProjectionScope::Current).into_iter().map(|root| root.dbno()));
    anyhow::ensure!(!dbnums.is_empty(), "没有含房间的库可复核");
    let mut out = Vec::with_capacity(dbnums.len());
    for dbnum in dbnums {
        out.push((dbnum, submit_dbnum(dbnum).await?));
    }
    Ok(out)
}

/// `GET /api/v1/rooms/audit` 的答复体。
pub fn snapshot() -> Value {
    lock().snapshot(crate::options::room_audit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::audit::{MemberRelation, ProductionEdge, Relation};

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
        let mut elements: BTreeMap<String, String> =
            rows.iter().map(|row| (row.element.clone(), row.label.clone())).collect();
        elements.insert("bad".into(), "bad-label".into());
        AuditReport {
            records: 3,
            rows,
            failures: vec![RecordFailure { element: "bad".into(), label: "bad-label".into(), error: "no mesh".into() }],
            elements,
        }
    }

    fn fold_plain(report: AuditReport, at: u64) -> RootAudit {
        fold(report, at, None, &BTreeSet::new(), None)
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
        assert_eq!(audit.classes[&ElementClass::ElementModelMissing], 1, "复核不下去的构件归「构件模型缺失」");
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
        assert_eq!(class_of("e4"), Some((ElementClass::NoRoom, Some("outside"))), "没有候选面板的构件也出结论");
        let audit = fold(rep, 0, Some(&stored), &missing, None);
        assert!(audit.stored_checked);
        assert_eq!(audit.classes.get(&ElementClass::Correct), None);
    }

    #[test]
    fn problems_past_the_cap_are_counted_but_not_kept() {
        let rows = (0..PROBLEMS_PER_DBNUM + 5).map(|i| row(&format!("e{i}"), "p", 0, AuditClass::FalsePositive)).collect();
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
        ledger.record("g1|v1", 7997, a, fold_plain(report(vec![row("e1", "p", 0, AuditClass::FalseNegative)]), 1));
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
        ledger.record("g|v", 7997, outer, fold_plain(report(vec![row("e1", "p", 0, AuditClass::Agree)]), 1));
        ledger.record(
            "g|v",
            7997,
            inner,
            fold(report(vec![row("e1", "p", 0, AuditClass::Agree)]), 2, Some(&stored), &BTreeSet::new(), None),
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
