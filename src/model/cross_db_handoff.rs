//! 跨库交接（GitHub #34 前置 2 / #35，2026-10-01）：一个设计库的窗口里级联命中、却落在**别的设计库**里的元素，
//! 交给那个库自己的任务重算它们的生成根。
//! 量到 12 条 `FIXING.CREF ↔ GENSEC.JOIE`）、电缆端点级联的跨库引用者（[`CableEndpointCascade::foreign`]，C6 普查
//! （[`DesignReferenceCascade::handoff_referrers`]，GitHub #143：被支撑的管件换了规格，别的库里经 `COMPRE` 指着它的
//! 支撑件；APS 样例工程 234 条 `COMPRE` 边里 224 条跨库）。它们的根在那个库的 `DbSet@T` 上，本窗的计划（`roots_T`
//! 任务，名单随行（[`DiscoveredBatch::regen_roots`]），目标会话 = 那个库的文件最新，`model_start_sesno` 也取它——
//! [`DiscoveredBatch::regen_roots`]: crate::runtime_exec::batch_scheduler::DiscoveredBatch::regen_roots

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use e3d_io::refno::RefNo;
use serde::Deserialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::model::batch_queue::BatchQueue;
use aios_increment::{BatchIntent, DataPhase, DiscoveredBatch, RegenRoot};
use crate::model_domain::generation_root::{GenerationRoot, refno_to_e3d};
use crate::model::source::SourceVersion;
use crate::model_domain::structural_connection::roots_on_owner_chain;

/// 持久化跨库交接表（每目标库一行，键为 `cross_db_handoff:{target_dbnum}`）。
pub const HANDOFF_TABLE: &str = "cross_db_handoff";

/// 持久化跨库交接队列里的一行（目标库 + 待重算元素清单 + 来源库 + 递增代数）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingHandoff {
    pub target_dbnum: u32,
    pub elements: Vec<String>,
    pub source_dbnums: Vec<u32>,
    pub generation: u64,
}

#[derive(Debug, Deserialize)]
struct PendingHandoffRow {
    #[serde(default)]
    target_dbnum: u32,
    #[serde(default)]
    elements: Vec<String>,
    #[serde(default)]
    source_dbnums: Vec<u32>,
    #[serde(default)]
    generation: u64,
}

impl From<PendingHandoffRow> for PendingHandoff {
    fn from(row: PendingHandoffRow) -> Self {
        let mut elements: Vec<String> = row
            .elements
            .into_iter()
            .map(|text| parse_refno(&text).map_or(text, |refno| refno.to_string()))
            .collect();
        elements.sort();
        elements.dedup();
        let mut source_dbnums = row.source_dbnums;
        source_dbnums.sort_unstable();
        source_dbnums.dedup();
        Self {
            target_dbnum: row.target_dbnum,
            elements,
            source_dbnums,
            generation: row.generation,
        }
    }
}

fn normalize_refno_strings(refnos: &[String]) -> Vec<String> {
    let unique: BTreeSet<RefNoKey> = refnos
        .iter()
        .filter_map(|text| parse_refno(text))
        .map(|refno| (refno.word0, refno.word1))
        .collect();
    unique
        .into_iter()
        .map(|(word0, word1)| RefNo::new(word0, word1).to_string())
        .collect()
}

type RefNoKey = (u32, u32);

/// 把跨库交接元素原子合并写入 `cross_db_handoff:{target_dbnum}`，递增 `generation`。
pub(crate) async fn record_pending_handoff_on(
    db: &Surreal<Any>,
    target_dbnum: u32,
    source_dbnum: u32,
    refnos: &[String],
) -> anyhow::Result<Option<PendingHandoff>> {
    if target_dbnum == 0 {
        anyhow::bail!("target_dbnum must be greater than zero");
    }
    let normalized = normalize_refno_strings(refnos);
    if normalized.is_empty() {
        return Ok(None);
    }
    let elements_json = serde_json::to_string(&normalized)?;
    let sql = format!(
        "UPSERT {HANDOFF_TABLE}:{target_dbnum} SET \
         target_dbnum = {target_dbnum}, \
         elements = array::sort(array::distinct(array::concat(elements ?: [], {elements_json}))), \
         source_dbnums = array::sort(array::distinct(array::concat(source_dbnums ?: [], [{source_dbnum}]))), \
         generation = (generation ?: 0) + 1, \
         updated_at = time::now() \
         RETURN AFTER;"
    );
    let context = format!("upsert pending handoff for target dbnum {target_dbnum}");
    let rows = crate::surreal_retry::retry_surreal_write_operation(&context, || async {
        let mut response = db.query(&sql).await?.check()?;
        let rows: Vec<PendingHandoffRow> = response.take(0)?;
        Ok::<_, surrealdb::Error>(rows)
    })
    .await?;
    let written = rows.into_iter().next().context("交接写入未返回确认行")?;
    let pending = PendingHandoff::from(written);
    anyhow::ensure!(
        pending.target_dbnum == target_dbnum
            && pending.generation > 0
            && pending.source_dbnums.contains(&source_dbnum)
            && normalized
                .iter()
                .all(|item| pending.elements.binary_search(item).is_ok()),
        "交接写入回执缺少来源、代号或待办元素"
    );
    Ok(Some(pending))
}

/// 读取 `cross_db_handoff:{target_dbnum}`；空行或元素清单为空返回 `None`。
pub(crate) async fn load_pending_on(
    db: &Surreal<Any>,
    target_dbnum: u32,
) -> anyhow::Result<Option<PendingHandoff>> {
    let mut response = db
        .query(format!(
            "SELECT target_dbnum, elements, source_dbnums, generation \
             FROM {HANDOFF_TABLE}:{target_dbnum};"
        ))
        .await
        .with_context(|| format!("load pending handoff for target dbnum {target_dbnum}"))?
        .check()
        .with_context(|| {
            format!("load pending handoff statement for target dbnum {target_dbnum}")
        })?;
    let rows: Vec<PendingHandoffRow> = response
        .take(0)
        .with_context(|| format!("decode pending handoff row for dbnum {target_dbnum}"))?;
    Ok(rows
        .into_iter()
        .next()
        .map(PendingHandoff::from)
        .filter(|row| !row.elements.is_empty()))
}

/// 列出库上所有待消费的跨库交接行（按 `target_dbnum` 升序）。
pub(crate) async fn list_pending_on(db: &Surreal<Any>) -> anyhow::Result<Vec<PendingHandoff>> {
    let mut response = db
        .query(format!(
            "SELECT target_dbnum, elements, source_dbnums, generation \
             FROM {HANDOFF_TABLE} ORDER BY target_dbnum ASC;"
        ))
        .await
        .context("list pending cross-db handoffs")?
        .check()
        .context("list pending cross-db handoffs statement")?;
    let rows: Vec<PendingHandoffRow> = response
        .take(0)
        .context("decode pending cross-db handoffs")?;
    Ok(rows
        .into_iter()
        .map(PendingHandoff::from)
        .filter(|row| !row.elements.is_empty())
        .collect())
}

/// 按已消费的 `generation` 条件清理持久化交接行：并发期间若有更高代数到达，绝不误删。
pub(crate) async fn clear_pending_up_to_on(
    db: &Surreal<Any>,
    target_dbnum: u32,
    generation: u64,
) -> anyhow::Result<()> {
    // 行必须保留。删行会使下一次 UPSERT 重用第一代，迟到确认就会误清新工作。
    let sql = format!(
        "UPDATE {HANDOFF_TABLE}:{target_dbnum} SET elements = [], source_dbnums = [], \
        updated_at = time::now() WHERE (generation ?: 0) = {generation};"
    );
    let context = format!("acknowledge handoff dbnum={target_dbnum} generation={generation}");
    crate::surreal_retry::retry_surreal_write_operation(&context, || async {
        db.query(&sql).await?.check()?;
        Ok::<_, surrealdb::Error>(())
    })
    .await?;
    Ok(())
}

/// 回执里逐库点名的根 / 元素上限，多出来的只报个数。
const NAMED_LIMIT: usize = 12;

/// 纯函数：级联命中的跨库元素按所在库分组（`a/b`，去重、按 refno 升序）。无效 refno 丢掉。
pub fn elements_by_dbnum(elements: impl IntoIterator<Item = RefNo>) -> BTreeMap<u32, Vec<String>> {
    let mut grouped: BTreeMap<u32, BTreeSet<(u32, u32)>> = BTreeMap::new();
    for element in elements {
        if let Some(dbnum) = aios_e3d_record::refno_route::refno_dbnum_of(element) {
            grouped
                .entry(dbnum)
                .or_default()
                .insert((element.word0, element.word1));
        }
    }
    grouped
        .into_iter()
        .map(|(dbnum, keys)| {
            let refnos = keys
                .into_iter()
                .map(|(word0, word1)| RefNo::new(word0, word1).to_string())
                .collect();
            (dbnum, refnos)
        })
        .collect()
}

/// `a/b` → [`RefNo`]；拼不出来或 `word1` 为负给 `None`。
pub fn parse_refno(text: &str) -> Option<RefNo> {
    let (word0, word1) = text.trim().split_once('/')?;
    let word0 = word0.trim().parse::<u32>().ok()?;
    let word1 = u32::try_from(word1.trim().parse::<i64>().ok()?).ok()?;
    RefNo::new(word0, word1)
        .is_valid()
        .then(|| RefNo::new(word0, word1))
}

/// 一个对端库的折根结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FoldedRoots {
    /// 要重算的根（去重，按元素出现序、链上自下而上）。
    pub roots: Vec<RegenRoot>,
    /// 纯折根时为全部未命中元素，核对 T 端存在性后仅保留无法证明已处理的元素。
    pub unresolved: Vec<String>,
}

/// 纯函数：在对端库 T 端的 owner 索引与根集上把元素折成根——owner 链上（含自身）每一个落在根集里的根都算，
pub fn fold_elements_to_roots(
    owners: &BTreeMap<(u32, u32), RefNo>,
    roots_t: &[GenerationRoot],
    elements: &[RefNo],
) -> FoldedRoots {
    let by_key: BTreeMap<(u32, u32), &GenerationRoot> = roots_t
        .iter()
        .map(|root| {
            let refno = refno_to_e3d(root.root);
            ((refno.word0, refno.word1), root)
        })
        .collect();
    let keys: BTreeSet<(u32, u32)> = by_key.keys().copied().collect();
    let mut out = FoldedRoots::default();
    let mut seen = BTreeSet::new();
    for element in elements {
        let chain = roots_on_owner_chain(owners, &keys, *element);
        if chain.is_empty() {
            out.unresolved.push(element.to_string());
            continue;
        }
        for root in chain {
            let key = (root.word0, root.word1);
            if !seen.insert(key) {
                continue;
            }
            if let Some(generation) = by_key.get(&key) {
                out.roots.push(RegenRoot { refno: generation.root.to_pdms_str(), noun: generation.noun.clone(), });
            }
        }
    }
    out
}

/// 只带名单的 `ModelOnly`：目标会话 = 设计库文件最新，`model_start_sesno` 也取它（规划器不开窗，进工作单的只有
pub(crate) fn model_only_batch(
    project: String,
    version: &SourceVersion,
    regen_roots: Vec<RegenRoot>,
) -> DiscoveredBatch {
    let latest = version.sesno as i32;
    DiscoveredBatch {
        project,
        dbnum: version.dbnum,
        db_type: version.db_type.clone(),
        phase: DataPhase::Design,
        epoch_id: 0,
        intent: BatchIntent::ModelOnly,
        model_start_sesno: Some(latest),
        file_name: crate::e3d_direct::project_paths::logical_file_name(&version.file)
            .unwrap_or_default(),
        path: version.file.clone(),
        applied_sesno: latest,
        file_latest_sesno: latest,
        previous_observed_sesno: latest,
        first_pending_sesno_time: None,
        file_latest_sesno_time: version.session_time.clone(),
        reinit_requested: false,
        regen_roots,
        catalogue_stamps: BTreeMap::new(),
    }
}

/// 没命中根时，只有明确已删，或者完整、存活的 owner 链到达文件顶层，才可以释放交接。
/// 断链、环、读失败都保留。这里复用本次折根的快照，不再打开一次可能已前移的文件。
fn unresolved_at_target(
    owners: &BTreeMap<RefNoKey, RefNo>,
    top: &BTreeSet<RefNoKey>,
    candidates: &[String],
    mut exists: impl FnMut(RefNo) -> anyhow::Result<bool>,
) -> Vec<String> {
    candidates
        .iter()
        .filter(|text| {
            let Some(mut current) = parse_refno(text) else {
                return true;
            };
            let mut visited = BTreeSet::new();
            loop {
                let key = (current.word0, current.word1);
                if !visited.insert(key) {
                    return true;
                }
                match exists(current) {
                    Ok(false) => return visited.len() > 1,
                    Err(_) => return true,
                    Ok(true) => {}
                }
                if top.contains(&key) {
                    return false;
                }
                let Some(parent) = owners.get(&key).filter(|owner| owner.is_valid()) else {
                    return true;
                };
                current = *parent;
            }
        })
        .cloned()
        .collect()
}

fn pending_elements(pending: &PendingHandoff) -> anyhow::Result<Vec<RefNo>> {
    pending
        .elements
        .iter()
        .map(|text| {
            parse_refno(text).with_context(|| {
                format!(
                    "交接记录包含不可解析的元素 {text:?}，保留第 {} 代",
                    pending.generation
                )
            })
        })
        .collect()
}

/// I/O：在 `dbnum` 的 `DbSet@target_sesno` 上把元素折成根——`build_set` + `scan_index` + 根枚举，与
/// [`crate::model::window_root_plan::enumerate_target_roots`] 同一段。阻塞部分进 `spawn_blocking`。
pub(crate) async fn fold_at_target(
    dbnum: u32,
    target_sesno: u32,
    elements: Vec<RefNo>,
) -> anyhow::Result<FoldedRoots> {
    let service = crate::model::service::E3dModelService::from_current().await?;
    let unit_types = crate::model_domain::generation_root::configured_delivery_unit_types();
    let sesno = (target_sesno > 0).then_some(target_sesno);
    tokio::task::spawn_blocking(move || {
        let file = service.source_file(dbnum)?.to_path_buf();
        let target = service.build_set(dbnum, sesno)?;
        let index = crate::model::source_inputs::scan_index(&file, sesno)?;
        let roots = crate::model_domain::generation_root::enumerate_generation_roots(
            &target,
            &index.roots,
            &unit_types,
        )?;
        let mut folded = fold_elements_to_roots(&index.owners, &roots, &elements);
        if !folded.unresolved.is_empty() {
            let top = index.roots.iter().map(|r| (r.word0, r.word1)).collect();
            folded.unresolved =
                unresolved_at_target(&index.owners, &top, &folded.unresolved, |r| {
                    Ok(target.element_exists(r)?)
                });
        }
        anyhow::Ok(folded)
    })
    .await
    .map_err(|error| anyhow::anyhow!("cross-db root fold for dbnum {dbnum} panicked: {error}"))?
}

/// 执行体在一窗**落地之后**调（预览不调）：逐个对端库折根、排一条只带名单的 `ModelOnly`，每库一行回执。
#[derive(Default, Debug)]
pub(crate) struct HandoffReport {
    pub warnings: Vec<String>,
    pub persist_failed: bool,
}

pub(crate) async fn hand_off(
    db: &Surreal<Any>,
    increment: &dyn BatchQueue,
    source_dbnum: u32,
    elements: &BTreeMap<u32, Vec<String>>,
) -> HandoffReport {
    let mut report = HandoffReport::default();
    for (&dbnum, refnos) in elements {
        if refnos.is_empty() {
            continue;
        }
        // 每个目标独立确认。即使本进程不执行该库，也要为接管它的进程留下依据。
        let prefix = format!(
            "dbnum={source_dbnum}: cross-db handoff → dbnum={dbnum} ({} element(s): {})",
            refnos.len(),
            named(refnos)
        );
        match persist_handoff(db, source_dbnum, dbnum, refnos).await {
            Ok(pending) => report
                .warnings
                .push(hand_off_one(db, increment, pending, &prefix).await),
            Err(error) => {
                report.persist_failed = true;
                report.warnings.push(format!(
                    "{prefix} 持久化未确认，保留源库模型欠账: {error:#}"
                ));
            }
        }
    }
    report
}

async fn persist_handoff(
    db: &Surreal<Any>,
    source: u32,
    target: u32,
    refnos: &[String],
) -> anyhow::Result<PendingHandoff> {
    anyhow::ensure!(
        refnos.iter().all(|r| parse_refno(r)
            .and_then(aios_e3d_record::refno_route::refno_dbnum_of)
            == Some(target)),
        "交接元素不可解析或不属于目标库"
    );
    record_pending_handoff_on(db, target, source, refnos)
        .await?
        .context("没有写入交接行")
}

fn invalidate_peer_caches_and_receipts(
    source_dbnums: &[u32],
    target_dbnum: u32,
    roots: &[RegenRoot],
) {
    crate::model::source_inputs::forget_generation_input(target_dbnum);
    for &source_dbnum in source_dbnums {
        crate::model::source_inputs::forget_generation_inputs_for_peer_db(source_dbnum);
    }
    let memory_store = crate::model::memory_store::ModelMemoryStore::global();
    for root in roots.iter().filter_map(|root| parse_refno(&root.refno)) {
        memory_store.invalidate_receipt(
            crate::model::memory_store::ProjectionScope::Current,
            root,
        );
    }
}

/// Worker 在目标库任务开工前读取并折叠尚未消费的跨库交接清单（按当前 `target_sesno` 折成生成根），
/// 顺带作废对应源库缓存与内存回执；返回 `(generation, folded, source_dbnums)` 供任务收尾后按代数 CAS 清理。
pub(crate) async fn load_and_fold_pending_on(
    db: &Surreal<Any>,
    target_dbnum: u32,
    target_sesno: u32,
) -> anyhow::Result<Option<(u64, FoldedRoots, Vec<u32>)>> {
    let Some(pending) = load_pending_on(db, target_dbnum).await? else {
        return Ok(None);
    };
    let elements = pending_elements(&pending)?;
    let folded = fold_at_target(target_dbnum, target_sesno, elements).await?;
    invalidate_peer_caches_and_receipts(&pending.source_dbnums, target_dbnum, &folded.roots);
    Ok(Some((pending.generation, folded, pending.source_dbnums)))
}

async fn acknowledge_empty_fold(
    db: &Surreal<Any>,
    pending: &PendingHandoff,
    folded: &FoldedRoots,
) -> anyhow::Result<()> {
    if folded.roots.is_empty() && folded.unresolved.is_empty() {
        clear_pending_up_to_on(db, pending.target_dbnum, pending.generation).await?;
    }
    Ok(())
}

async fn hand_off_one(
    db: &Surreal<Any>,
    increment: &dyn BatchQueue,
    pending: PendingHandoff,
    prefix: &str,
) -> String {
    let dbnum = pending.target_dbnum;
    if !crate::options::model_incremental() {
        return format!("{prefix} 已持久化，model_incremental=false，等待重放");
    }
    if !increment.watch_admits(dbnum) {
        return format!(
            "{prefix} 已持久化，等待重放，{}",
            increment.watch_excluded_reason(dbnum)
        );
    }
    let version = match tokio::task::spawn_blocking(move || {
        crate::model::source::latest_source_version(dbnum)
    })
    .await
    {
        Ok(Ok(version)) => version,
        Ok(Err(error)) => return format!("{prefix} 已持久化，最新会话不可读: {error:#}"),
        Err(error) => return format!("{prefix} 已持久化，读取会话异常: {error}"),
    };
    if !crate::model::source::is_element_db(&version.db_type) {
        return format!(
            "{prefix} 已持久化，目标库类型为 {}，等待复核",
            version.db_type
        );
    }
    let elements = match pending_elements(&pending) {
        Ok(elements) => elements,
        Err(error) => return format!("{prefix} {error:#}"),
    };
    let folded = match fold_at_target(dbnum, version.sesno, elements).await {
        Ok(folded) => folded,
        Err(error) => {
            return format!(
                "{prefix} 已持久化，会话 {} 折根失败: {error:#}",
                version.sesno
            );
        }
    };
    let unresolved = if folded.unresolved.is_empty() {
        String::new()
    } else {
        format!(
            "，{} 个元素归属未决，保留交接记录 [{}]",
            folded.unresolved.len(),
            named(&folded.unresolved)
        )
    };
    if folded.roots.is_empty() {
        if let Err(error) = acknowledge_empty_fold(db, &pending, &folded).await {
            return format!("{prefix} 清理交接失败，等待重放: {error:#}");
        }
        return format!("{prefix} 本次没有可生成的根{unresolved}");
    }
    let root_names: Vec<String> = folded
        .roots
        .iter()
        .map(|root| format!("{} {}", root.refno, root.noun))
        .collect();
    invalidate_peer_caches_and_receipts(&pending.source_dbnums, dbnum, &folded.roots);
    let found = model_only_batch(aios_core::get_db_option().project_name.clone(), &version, folded.roots);
    let outcome = increment.enqueue(&found, false);
    let line = format!(
        "{prefix}: {} root(s) [{}] queued as ModelOnly at session {} (outcome={:?}, task={}){unresolved}",
        found.regen_roots.len(),
        named(&root_names),
        version.sesno,
        outcome.outcome,
        outcome.info.task_id,
    );
    println!("{line}");
    line
}

/// 单凭 Refused 不能断定旧几何已删除。保留批次停跑与生成根退避，允许待删根再次入队。
fn periodic_replay_blocked(
    increment: &dyn BatchQueue,
    dbnum: u32,
    end: i32,
    now: std::time::Instant,
) -> bool {
    increment.is_batch_failure_blocked_for_end(dbnum, end)
        || crate::model_domain::model_root_ledger::all_chasing_backing_off(dbnum, end, now)
}

/// 启动期 / 周期稳态补偿对持久化的未完成跨库交接重放入队。
pub(crate) async fn replay_pending_handoffs(
    increment: &dyn BatchQueue,
    origin: &str,
    periodic: bool,
    only: Option<&BTreeSet<u32>>,
) -> Vec<String> {
    if !crate::options::model_incremental() {
        return Vec::new();
    }
    let pending_rows = match list_pending_on(&aios_core::SUL_DB).await {
        Ok(rows) => rows,
        Err(error) => {
            let line = format!(
                "[{origin}] cross-db handoff replay failed to read durable queue: {error:#}"
            );
            log::warn!("{line}");
            return vec![line];
        }
    };
    if pending_rows.is_empty() {
        return Vec::new();
    }
    let queued: BTreeSet<u32> = increment
        .snapshot()
        .into_iter()
        .map(|row| row.dbnum)
        .collect();
    let now = std::time::Instant::now();
    let mut lines = Vec::new();
    for pending in pending_rows {
        let dbnum = pending.target_dbnum;
        if only.is_some_and(|set| !set.contains(&dbnum)) {
            continue;
        }
        if !increment.watch_admits(dbnum) {
            continue;
        }
        if queued.contains(&dbnum) {
            continue;
        }
        let version = match tokio::task::spawn_blocking(move || {
            crate::model::source::latest_source_version(dbnum)
        })
        .await
        {
            Ok(Ok(version)) => version,
            Ok(Err(error)) => {
                lines.push(format!(
                    "[{origin}] cross-db handoff replay skipped dbnum={dbnum} gen={}: \
                     no readable latest session ({error:#})",
                    pending.generation
                ));
                continue;
            }
            Err(error) => {
                lines.push(format!(
                    "[{origin}] cross-db handoff replay skipped dbnum={dbnum} gen={}: \
                     source read panicked ({error})",
                    pending.generation
                ));
                continue;
            }
        };
        if !crate::model::source::is_element_db(&version.db_type) {
            continue;
        }
        if periodic && periodic_replay_blocked(increment, dbnum, version.sesno as i32, now) {
            continue;
        }
        let elements = match pending_elements(&pending) {
            Ok(elements) => elements,
            Err(error) => {
                lines.push(format!("[{origin}] dbnum={dbnum} {error:#}"));
                continue;
            }
        };
        let folded = match fold_at_target(dbnum, version.sesno, elements).await {
            Ok(folded) => folded,
            Err(error) => {
                lines.push(format!(
                    "[{origin}] cross-db handoff replay skipped dbnum={dbnum} gen={} \
                     session={}: roots could not be resolved ({error:#})",
                    pending.generation, version.sesno
                ));
                continue;
            }
        };
        if folded.roots.is_empty() {
            if let Err(error) =
                acknowledge_empty_fold(&aios_core::SUL_DB, &pending, &folded).await
            {
                log::warn!(
                    "[{origin}] failed to clear empty cross-db handoff dbnum={dbnum} \
                     gen={}: {error:#}",
                    pending.generation
                );
            }
            lines.push(format!(
                "[{origin}] cross-db handoff replay dbnum={dbnum} gen={}: 可生成根为零，未决元素 {} 个",
                pending.generation, folded.unresolved.len()
            ));
            continue;
        }
        if periodic
            && crate::model_domain::model_type_scope::still_deferred(dbnum, version.sesno as i32)
            && folded
                .roots
                .iter()
                .any(|root| !crate::model_domain::model_type_scope::admits(&root.noun))
        {
            continue;
        }
        if periodic
            && folded.roots.iter().all(|root| {
                crate::model_domain::model_root_ledger::parse_root(&root.refno).is_some_and(
                    |refno| {
                        crate::model_domain::model_root_ledger::entry(dbnum, refno)
                            .is_some_and(|entry| entry.is_refused())
                    },
                )
            })
        {
            continue;
        }
        invalidate_peer_caches_and_receipts(&pending.source_dbnums, dbnum, &folded.roots);
        let found = model_only_batch(
            aios_core::get_db_option().project_name.clone(),
            &version,
            folded.roots,
        );
        let outcome = increment.enqueue(&found, false);
        let line = format!(
            "[{origin}] replayed cross-db handoff dbnum={dbnum} gen={} roots={} \
             session={} outcome={:?} task={}",
            pending.generation,
            found.regen_roots.len(),
            version.sesno,
            outcome.outcome,
            outcome.info.task_id
        );
        println!("{line}");
        lines.push(line);
    }
    lines
}

/// 逐条点名（封顶 [`NAMED_LIMIT`]），多出来的报个数。
fn named(items: &[String]) -> String {
    let shown: Vec<&str> = items.iter().take(NAMED_LIMIT).map(String::as_str).collect();
    let more = items.len().saturating_sub(NAMED_LIMIT);
    if more > 0 {
        format!("{} (+{more} more)", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_domain::generation_root::{GenerationRootKind, refno_from_e3d};

    fn refno(dbnum: u32, id: u32) -> RefNo {
        RefNo::new(aios_e3d_record::refno_route::word0_of(dbnum, 1), id)
    }

    fn root(refno: RefNo, noun: &str) -> GenerationRoot {
        GenerationRoot {
            root: refno_from_e3d(refno),
            noun: noun.into(),
            name: String::new(),
            kind: GenerationRootKind::Normal,
        }
    }

    #[test]
    fn incomplete_owner_chains_stay_pending_but_proven_absences_are_released() {
        let r = |id| refno(7205, id);
        let key = |id| (r(id).word0, id);
        let owners = BTreeMap::from([
            (key(3), r(1)),
            (key(4), r(5)),
            (key(5), r(4)),
            (key(6), r(7)),
        ]);
        let refs = |ids: &[u32]| ids.iter().map(|id| r(*id).to_string()).collect::<Vec<_>>();
        let left = unresolved_at_target(
            &owners,
            &BTreeSet::from([key(1)]),
            &refs(&[2, 3, 4, 6, 8, 9]),
            |r| {
                anyhow::ensure!(r.word1 != 8, "unreadable");
                Ok(!matches!(r.word1, 2 | 7))
            },
        );
        assert_eq!(left, refs(&[4, 6, 8, 9]));
    }

    #[tokio::test]
    async fn persist_before_watch_filter_and_isolate_each_peer_failure() {
        use crate::runtime_exec::increment_host::IncrementHost;
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("handoff").use_db("dispatch").await.unwrap();
        let host = IncrementHost::with_config_and_link(
            aios_increment::ControlPlaneConfig {
                watch_policy: aios_increment::WatchPolicy::from_config(vec![7997]),
                ..Default::default()
            },
            crate::sul_db_link::LinkHandle::always_open_for_tests(),
        );
        let items = BTreeMap::from([
            (8000, vec!["24384/11".into()]),
            (8001, vec!["24385/10".into()]),
        ]);
        db.query("DEFINE EVENT reject_peer ON TABLE cross_db_handoff WHEN $after.target_dbnum = 8000 THEN { THROW 'unavailable'; };")
            .await.unwrap().check().unwrap();
        let result = hand_off(&db, &host, 7997, &items).await;
        assert!(result.persist_failed, "{result:?}");
        assert!(host.snapshot().is_empty());
        assert!(load_pending_on(&db, 8000).await.unwrap().is_none());
        let saved = load_pending_on(&db, 8001).await.unwrap().unwrap();
        assert_eq!(saved.source_dbnums, vec![7997]);
        assert_eq!(saved.elements, vec!["24385/10"]);
        db.query("REMOVE EVENT reject_peer ON TABLE cross_db_handoff;")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert!(!hand_off(&db, &host, 7997, &items).await.persist_failed);
        assert_eq!(list_pending_on(&db).await.unwrap().len(), 2);
        assert!(host.snapshot().is_empty());
    }

    #[tokio::test]
    async fn unresolved_handoff_survives_empty_and_mixed_results() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("handoff").use_db("fold").await.unwrap();
        let pending = persist_handoff(&db, 7997, 8000, &["24384/2".into()])
            .await
            .unwrap();
        let mut folded = FoldedRoots {
            unresolved: pending.elements.clone(),
            ..Default::default()
        };
        acknowledge_empty_fold(&db, &pending, &folded)
            .await
            .unwrap();
        assert_eq!(
            load_pending_on(&db, 8000).await.unwrap(),
            Some(pending.clone())
        );
        folded.roots.push(RegenRoot {
            refno: "24384/1".into(),
            noun: "EQUI".into(),
        });
        acknowledge_empty_fold(&db, &pending, &folded)
            .await
            .unwrap();
        assert_eq!(
            load_pending_on(&db, 8000).await.unwrap(),
            Some(pending.clone())
        );
        acknowledge_empty_fold(&db, &pending, &FoldedRoots::default())
            .await
            .unwrap();
        assert!(list_pending_on(&db).await.unwrap().is_empty());
        assert!(
            persist_handoff(&db, 7997, 8000, &["bad".into()])
                .await
                .is_err()
        );
    }

    #[test]
    fn cross_db_elements_group_by_the_library_they_live_in() {
        let a = refno(7200, 30);
        let b = refno(7200, 12);
        let c = refno(7205, 4);
        let invalid = RefNo::new(0, 0);
        let grouped = elements_by_dbnum([a, c, b, a, invalid]);
        assert_eq!(grouped, BTreeMap::from([(7200, vec![b.to_string(), a.to_string()]), (7205, vec![c.to_string()]),]));
        assert!(elements_by_dbnum(std::iter::empty()).is_empty());
        assert_eq!(parse_refno(&a.to_string()), Some(a));
        assert_eq!(parse_refno(" 15392/30 "), Some(RefNo::new(15392, 30)));
        for bad in ["", "15392", "x/1", "15392/-1", "0/5"] {
            assert_eq!(parse_refno(bad), None, "{bad}");
        }
    }

    /// 对端库：STRU 10 ─ FRMW 20 ─ GENSEC 30；STRU 10 ─ FRMW 21 ─ GENSEC 31；ZONE 1 ─ 孤儿 PANE 99（无根族）。
    #[test]
    fn far_end_elements_fold_to_every_root_on_their_own_libraries_owner_chain() {
        let r = |id| refno(7205, id);
        let owners = BTreeMap::from([
            ((r(30).word0, 30), r(20)),
            ((r(31).word0, 31), r(21)),
            ((r(20).word0, 20), r(10)),
            ((r(21).word0, 21), r(10)),
            ((r(10).word0, 10), r(1)),
            ((r(99).word0, 99), r(1)),
        ]);
        let roots_t = vec![root(r(10), "STRU"), root(r(20), "FRMW"), root(r(21), "FRMW"),];
        let folded = fold_elements_to_roots(&owners, &roots_t, &[r(30), r(31), r(99), r(30)]);
        assert_eq!(
            folded
                .roots
                .iter()
                .map(|root| (root.refno.clone(), root.noun.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (refno_from_e3d(r(20)).to_pdms_str(), "FRMW"),
                (refno_from_e3d(r(10)).to_pdms_str(), "STRU"),
                (refno_from_e3d(r(21)).to_pdms_str(), "FRMW"),
            ],
            "自下而上、去重"
        );
        assert_eq!(folded.unresolved, vec![r(99).to_string()]);
        assert_eq!(fold_elements_to_roots(&owners, &roots_t, &[]), FoldedRoots::default());
    }

    #[tokio::test]
    async fn a_refused_root_can_retry_retirement_when_the_batch_is_not_parked() {
        use crate::model_domain::model_root_ledger as ledger;
        use crate::runtime_exec::increment_host::{IncrementHost, ParkCause};
        let host = IncrementHost::for_tests();
        let dbnum = 996_844;
        let root = ledger::parse_root("24381/4322").unwrap();
        ledger::record_refused(dbnum, root, "EQUI", 26, "fixture");
        let blocked = |end| periodic_replay_blocked(&host, dbnum, end, std::time::Instant::now());
        assert!(!blocked(26));
        host.record_batch_failure(dbnum, 26, "fixture", ParkCause::ModelOnly, DataPhase::Design);
        assert!(blocked(26));
        assert!(!blocked(27));
        host.reset_batch_failure(dbnum);
        assert!(!blocked(26));
        ledger::forget_dbnum(dbnum);
    }

    #[test]
    fn the_handoff_task_is_a_model_only_batch_at_the_far_end_librarys_latest_session() {
        let version = SourceVersion {
            dbnum: 250110,
            db_type: "DESI".into(),
            file: std::path::PathBuf::from(r"D:\proj\aps000\aps250110_0001"),
            sesno: 30,
            session_time: Some("2026-09-30T10:00:00Z".into()),
        };
        let roots = vec![RegenRoot { refno: "2013286654/1800".into(), noun: "STRU".into(), }];
        let found = model_only_batch("APS".into(), &version, roots.clone());
        assert_eq!(found.intent, crate::runtime_exec::increment_host::BatchIntent::ModelOnly);
        assert_eq!(found.dbnum, 250110);
        assert_eq!(found.model_start_sesno, Some(30));
        assert_eq!((found.applied_sesno, found.file_latest_sesno, found.previous_observed_sesno), (30, 30, 30));
        assert_eq!(found.file_name, "aps250110_0001");
        assert_eq!(found.regen_roots, roots);
        assert!(found.catalogue_stamps.is_empty());
        assert!(!found.reinit_requested);
    }

    /// （预览与执行共用）只把名单放进计划、自己不排工。
    #[test]
    fn the_handoff_runs_once_after_the_window_lands_and_never_from_the_planner() {
        let manual = concat!(
            include_str!("../model_domain/unit_rollup.rs"),
            "\n",
            include_str!("../runtime_exec/manual_update/rollup.rs"),
            "\n",
            include_str!("../runtime_exec/manual_update/types.rs"),
            "\n",
            include_str!("../runtime_exec/manual_update.rs"),
        )
        .replace("\r\n", "\n");
        let production = manual.split_once("#[cfg(test)]").expect("tests follow").0;
        assert_eq!(production.matches("cross_db_handoff::hand_off(").count(), 1, "执行体里恰好一处交接");
        let units = production.find("units = collect_unit_tasks(").expect("unit tasks");
        let hand_off = production.find("cross_db_handoff::hand_off(").expect("handoff");
        assert!(units < hand_off, "落地成功、收完单元任务之后才交接");
        let success = production[..hand_off].rfind("if let Some(success) = incr.successes.first()").expect("成功分支");
        assert!(success < hand_off);
        let planner = include_str!("window_root_plan.rs").replace("\r\n", "\n");
        // 这个文件开头就有 `#[cfg(test)]` 的单行声明，生产半边按测试模块的头切。
        let planner = planner
            .split_once("#[cfg(test)]\nmod tests")
            .expect("tests follow").0;
        assert!(
            planner.contains("out.cross_db_elements = crate::model::cross_db_handoff::elements_by_dbnum("),
            "规划器把跨库元素放进计划"
        );
        assert!(!planner.contains("cross_db_handoff::hand_off("), "规划器（预览共用）不排工");
    }

    #[tokio::test]
    async fn pending_handoff_persists_merges_sources_and_clears_by_generation_cas() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("cross_db_handoff").use_db("cas").await.unwrap();

        let first = record_pending_handoff_on(
            &db,
            250176,
            7200,
            &["250176/30".into(), "250176/12".into(), "not-a-refno".into()],
        )
        .await
        .unwrap()
        .expect("first persisted row");
        assert_eq!(first.target_dbnum, 250176);
        assert_eq!(first.generation, 1);
        assert_eq!(first.elements, vec!["250176/12", "250176/30"]);
        assert_eq!(first.source_dbnums, vec![7200]);

        let second = record_pending_handoff_on(
            &db,
            250176,
            7201,
            &["250176/30".into(), "250176/5".into()],
        )
        .await
        .unwrap()
        .expect("merged second persisted row");
        assert_eq!(second.generation, 2);
        assert_eq!(
            second.elements,
            vec!["250176/12", "250176/30", "250176/5"]
        );
        assert_eq!(second.source_dbnums, vec![7200, 7201]);

        let listed = list_pending_on(&db).await.unwrap();
        assert_eq!(listed, vec![second.clone()]);

        // 旧代数 CAS 清理不得误删更高代数的新增交接。
        clear_pending_up_to_on(&db, 250176, 1).await.unwrap();
        assert_eq!(load_pending_on(&db, 250176).await.unwrap(), Some(second));

        // 匹配当前代数后清空待办，保留代号，避免下一次写入复用旧代号。
        clear_pending_up_to_on(&db, 250176, 2).await.unwrap();
        assert_eq!(load_pending_on(&db, 250176).await.unwrap(), None);
        assert!(list_pending_on(&db).await.unwrap().is_empty());
        let next = record_pending_handoff_on(&db, 250176, 7997, &["250176/42".to_owned()])
            .await
            .unwrap()
            .unwrap();
        assert!(next.generation > 2);
        clear_pending_up_to_on(&db, 250176, 2).await.unwrap();
        assert_eq!(load_pending_on(&db, 250176).await.unwrap(), Some(next));
    }
}
