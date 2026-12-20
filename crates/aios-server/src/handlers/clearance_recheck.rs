//! 校审净空任务只追加复核证据，保留原有审批状态和历史。
use super::rule_check::execution_context;
use crate::AppState;
use aios_database::{
    events,
    model::task_change_list::{ChangeDisposition, ChangeOp, ChangeStore, TaskChanges},
    spatial::rule_check::{
        delta::CreateDeltaRunParams,
        orchestrator::{self, CheckRunManager, CreateRunParams},
        readiness,
        store::{
            CheckRunFinding, CheckRunRecord, CheckRunStatus, RuleCheckStore, normalize_refno_key,
        },
    },
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    time::Duration,
};

#[derive(Deserialize)]
struct Link {
    id_str: String,
    rule_run_id: String,
    rule_fingerprint: String,
    rule_seq: Option<i64>,
    clearance_recheck_run: Option<String>,
    clearance_recheck_state: Option<String>,
}

fn relevant(e: &events::WsEvent) -> bool {
    e.ty == "task_finished"
        && e.payload["state"] == "succeeded"
        && (matches!(
            e.payload["kind"].as_str(),
            Some("model_rebuild" | "data_batch" | "room_rebuild" | "dbnum_model_ensure")
        ) || e.payload["result"].get("batch").is_some()
            || e.payload["result"].get("units").is_some())
}

fn request(run: &CheckRunRecord) -> CreateRunParams {
    CreateRunParams {
        bran_refno: run.bran_refno.clone(),
        attr_refnos: run.attr_refnos.clone(),
        engines: Some(run.engines.clone()),
        rules: run.rules.clone(),
        scope: run.scope.clone(),
        precise: run.precise,
        respect_scope: run.respect_scope,
        allow_while_writing: false,
        allow_degraded: false,
    }
}

fn batches(links: &[Link]) -> BTreeMap<(&str, Option<&str>), Vec<&Link>> {
    let mut groups = BTreeMap::new();
    for link in links {
        groups
            .entry((
                link.rule_run_id.as_str(),
                link.clearance_recheck_run.as_deref(),
            ))
            .or_insert_with(Vec::new)
            .push(link);
    }
    groups
}

fn same_request(a: &CheckRunRecord, b: &CheckRunRecord) -> bool {
    b.belongs_to(&a.project, &a.mdb, &a.namespace)
        && a.durable
        && b.durable
        && a.precise
        && b.precise
        && a.engines == b.engines
        && a.rules == b.rules
        && a.scope == b.scope
        && a.respect_scope == b.respect_scope
        && a.bran_refno == b.bran_refno
        && a.attr_refnos == b.attr_refnos
}

fn age_seconds(time: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(time)
        .ok()
        .map(|at| (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_seconds())
}

fn retry_due(run: &CheckRunRecord) -> bool {
    if !run.status.is_terminal() {
        // 重启后遗留的排队记录不能无限阻塞后续复核。仍在本进程执行的任务继续等待。
        return !CheckRunManager::global().is_active(&run.run_id)
            && age_seconds(&run.created_at).is_some_and(|s| s >= 3600);
    }
    run.status == CheckRunStatus::Failed
        && age_seconds(run.finished_at.as_deref().unwrap_or(&run.created_at))
            .is_some_and(|s| s >= 600)
}

async fn read_links(db: &Db, project: &str) -> anyhow::Result<Vec<Link>> {
    let mut res=db.query("SELECT id_str, rule_run_id, rule_fingerprint, rule_seq,
            clearance_recheck_run, clearance_recheck_state FROM review_tasks
            WHERE source='rule_check' AND model_name=$model AND deleted!=true
            AND status NOT IN ['approved','cancelled'] AND rule_run_id!=NONE AND rule_fingerprint!=NONE")
        .bind(("model",project.to_owned())).await?.check()?;
    let links: Vec<Link> = res.take(0)?;

    Ok(links)
}

fn changed_objects(
    reference: &CheckRunRecord,
    marks: &[readiness::DbnumWatermarkSnapshot],
    rows: &TaskChanges,
) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    if rows.truncated
        || rows.items.is_empty()
        || rows.items.len() != rows.total as usize
        || rows.start_sesno > rows.end_sesno
        || !reference.matches_watermarks(&reference.watermarks)
        || reference.watermarks.len() != marks.len()
        || marks.iter().map(|m| m.dbnum).collect::<HashSet<_>>().len() != marks.len()
        || !marks.iter().any(|m| m.dbnum == rows.dbnum)
        || !marks.iter().all(|target| {
            reference
                .watermarks
                .iter()
                .find(|w| w.dbnum == target.dbnum)
                .is_some_and(|w| {
                    if w.dbnum == rows.dbnum {
                        w.is_design_db()
                            && w.db_type == target.db_type
                            && w.owner_project == target.owner_project
                            && w.model_sesno.checked_add(1) == Some(rows.start_sesno)
                            && target.model_sesno == rows.end_sesno
                    } else {
                        w == target
                    }
                })
        })
    {
        return changed;
    }
    for item in &rows.items {
        if !matches!(item.op, ChangeOp::Modified | ChangeOp::Added)
            || item.disposition != Some(ChangeDisposition::RolledUp)
        {
            return BTreeSet::new();
        }
        for key in std::iter::once(&item.refno).chain(item.root_refno.iter()) {
            if !key
                .parse::<aios_core::RefU64>()
                .is_ok_and(|id| id.is_valid())
            {
                return BTreeSet::new();
            }
            changed.insert(normalize_refno_key(key));
        }
    }
    changed
}

async fn recheck(state: &AppState, task: Option<&str>) -> anyhow::Result<bool> {
    let db = crate::review::db::fresh_review_db().await?;
    let identity = &state.identity;
    let links = read_links(&db, &identity.project).await?;
    if links.is_empty() {
        return Ok(false);
    }
    let marks = readiness::snapshot_dbnum_watermarks().await?;
    let changes = task.and_then(|id| {
        let created = state.tasks.created_at(id).or_else(|| {
            aios_database::store_ops::task_history_log::TaskHistory::global().created_at(id)
        });
        created
            .and_then(|time| ChangeStore::global().get(id, &time))
            .filter(|rows| rows.task_id == id)
    });
    let store = RuleCheckStore::global();
    let manager = CheckRunManager::global();
    let scope = (
        identity.project.as_str(),
        identity.mdb.as_str(),
        identity.namespace.as_str(),
    );
    let context = RecheckContext {
        db: &db,
        store: &store,
        scope,
        marks: &marks,
        at_capacity: manager.active_count() >= 2,
    };
    reconcile(
        context,
        &links,
        changes.as_deref(),
        |reference, changed| async move {
            let ctx = execution_context(state)
                .await
                .map_err(|_| anyhow::anyhow!("复核上下文不可用"))?;
            if !ctx.durable {
                return Ok(None);
            }
            let run = request(&reference);
            let queued = if changed.is_empty() {
                manager.start_run(run, ctx).await
            } else {
                manager
                    .start_delta_run(
                        CreateDeltaRunParams {
                            baseline_run_id: Some(reference.run_id.clone()),
                            changed_refnos: changed.into_iter().collect(),
                            max_dirty_ratio: None,
                            run,
                        },
                        ctx,
                    )
                    .await
            };

            match queued {
                Ok(run) => Ok(Some(run)),
                Err(error) => {
                    log::warn!("净空复核排队失败 {error:?}");
                    Ok(None)
                }
            }
        },
    )
    .await
}

struct RecheckContext<'a> {
    db: &'a Db,
    store: &'a RuleCheckStore,
    scope: (&'a str, &'a str, &'a str),
    marks: &'a [readiness::DbnumWatermarkSnapshot],
    at_capacity: bool,
}

async fn reconcile<F, Fut>(
    ctx: RecheckContext<'_>,
    links: &[Link],
    changes: Option<&TaskChanges>,
    mut submit: F,
) -> anyhow::Result<bool>
where
    F: FnMut(CheckRunRecord, BTreeSet<String>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Option<CheckRunRecord>>>,
{
    let RecheckContext {
        db,
        store,
        scope: (project, mdb, namespace),
        marks,
        at_capacity,
    } = ctx;
    if marks.is_empty()
        || marks.iter().any(|m| {
            m.is_writing()
                || m.has_model_debt()
                || m.has_invalid_watermark()
                || m.is_design_db() && !m.initialized
        })
    {
        return Ok(false);
    }

    let pack = store.get_active_rule_pack(project).await?;
    let mut pending = false;
    let mut started = false;
    for ((origin, previous), group) in batches(links) {
        let Some(original) = store
            .get_run(origin)
            .await?
            .filter(|row| row.belongs_to(project, mdb, namespace))
        else {
            continue;
        };
        if !original.durable
            || !original.precise
            || !original.engines.iter().any(|x| x == "spatial")
        {
            continue;
        }
        let mut reference = &original;
        let mut retry = false;
        let prior;
        if let Some(id) = previous {
            prior = store.get_run(id).await?;
            if let Some(prior) = prior.as_ref().filter(|r| same_request(&original, r)) {
                retry = retry_due(prior);
                if !prior.status.is_terminal() && !retry {
                    pending = true;
                    continue;
                }
                let matching = prior.matches_watermarks(marks)
                    && prior.rule_pack_revision == pack.revision
                    && prior.rule_pack_checksum.as_deref() == Some(pack.checksum.as_str());
                if matching && !retry {
                    if group
                        .iter()
                        .any(|l| l.clearance_recheck_state.as_deref() == Some("pending"))
                    {
                        save_outcome_on(db, store, &group, &original, prior, marks).await?;
                    }
                    continue;
                }
                if prior.reusable_coverage() {
                    reference = prior;
                }
            } else {
                retry = true;
            }
        }
        let same_pack = reference.rule_pack_revision == pack.revision
            && reference.rule_pack_checksum.as_deref() == Some(pack.checksum.as_str());
        if !retry && previous.is_none() && reference.matches_watermarks(marks) && same_pack {
            continue;
        }
        // 同一轮只新建一批计算，其他批次依然可以落库。下一次对账继续消化积压。
        if started || at_capacity {
            pending = true;
            continue;
        }

        let changed = changes
            .filter(|_| reference.reusable_coverage() && same_pack && !retry)
            .map(|rows| changed_objects(reference, marks, rows))
            .unwrap_or_default();
        let queued = submit(reference.clone(), changed).await?;
        let Some(queued) = queued else {
            log::warn!("净空复核等待模型就绪");
            continue;
        };
        started = true;
        bind_pending(db, &group, &original, &queued, previous).await?;
        pending = true;
    }
    Ok(pending)
}

async fn bind_pending(
    db: &Db,
    group: &[&Link],
    original: &CheckRunRecord,
    queued: &CheckRunRecord,
    previous: Option<&str>,
) -> anyhow::Result<()> {
    let ids = group.iter().map(|l| l.id_str.clone()).collect::<Vec<_>>();
    db.query("UPDATE review_tasks SET clearance_recheck_run=$run, clearance_recheck_state='pending'
            WHERE id_str IN $ids AND rule_run_id=$origin AND source='rule_check' AND model_name=$model
              AND deleted!=true AND status NOT IN ['approved','cancelled']
              AND ((clearance_recheck_run=NONE AND $previous='') OR clearance_recheck_run=$previous)")
            .bind(("run", queued.run_id.clone()))
            .bind(("ids",ids))
            .bind(("previous",previous.unwrap_or("").to_owned()))
            .bind(("origin", original.run_id.clone()))
            .bind(("model", original.project.clone()))
            .await?.check()?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecheckState {
    Uncheckable,
    Persistent,
    PendingConfirmation,
}

impl RecheckState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Uncheckable => "uncheckable",
            Self::Persistent => "persistent",
            Self::PendingConfirmation => "pending_confirmation",
        }
    }
}

/// 只有完整、可比较且未换版的结果可以交给人确认。这里不改变校审审批状态。
fn classify_recheck(
    original_ready: bool,
    current_ready: bool,
    same_pack: bool,
    evidence_complete: bool,
    fingerprint_present: bool,
) -> RecheckState {
    if !original_ready || !current_ready || !same_pack || !evidence_complete {
        RecheckState::Uncheckable
    } else if fingerprint_present {
        RecheckState::Persistent
    } else {
        RecheckState::PendingConfirmation
    }
}

async fn save_outcome_on(
    db: &Db,
    store: &RuleCheckStore,
    links: &[&Link],
    original: &CheckRunRecord,
    run: &CheckRunRecord,
    current: &[readiness::DbnumWatermarkSnapshot],
) -> anyhow::Result<()> {
    let original_ready = original.matches_watermarks(&original.watermarks)
        && original.reusable_coverage()
        && original.readiness_status == readiness::ReadinessStatus::Passed;
    let current_ready = same_request(original, run)
        && run.reusable_coverage()
        && run.matches_watermarks(current)
        && run.watermarks.len() == original.watermarks.len()
        && run.watermarks.iter().all(|now| {
            original.watermarks.iter().any(|old| {
                old.dbnum == now.dbnum
                    && old.db_type == now.db_type
                    && old.owner_project == now.owner_project
                    && old.model_sesno <= now.model_sesno
            })
        })
        && run.readiness_status == readiness::ReadinessStatus::Passed;
    let pack = store.get_active_rule_pack(&original.project).await?;
    let same_pack = original.rule_pack_checksum.is_some()
        && run.rule_pack_checksum == original.rule_pack_checksum
        && run.rule_pack_revision == original.rule_pack_revision
        && run.rule_pack_checksum.as_deref() == Some(pack.checksum.as_str())
        && run.rule_pack_revision == pack.revision;
    let findings = if original_ready && current_ready && same_pack {
        store.list_all_findings_for_run(&run.run_id).await?
    } else {
        Vec::new()
    };
    let complete = complete_findings(run, &findings);
    let originals = if original_ready && current_ready && same_pack && complete {
        store.list_all_findings_for_run(&original.run_id).await?
    } else {
        Vec::new()
    };
    let originals_complete = complete_findings(original, &originals);
    let fingerprints: HashSet<_> = findings.iter().map(|f| f.fingerprint.as_str()).collect();
    for item in links.iter().filter(|l| {
        l.rule_run_id == original.run_id
            && l.clearance_recheck_run.as_deref() == Some(run.run_id.as_str())
            && l.clearance_recheck_state.as_deref() == Some("pending")
    }) {
        let source = originals
            .iter()
            .find(|f| originals_complete && Some(f.seq) == item.rule_seq);
        let present = fingerprints.contains(item.rule_fingerprint.as_str());
        let evidence = if let Some(f) = source.filter(|f| valid_origin(item, original, run, f)) {
            let matched = findings.iter().find(|x| x.fingerprint == f.fingerprint);
            if let Some(new) = matched {
                same_pair(f, new)
            } else {
                !findings.iter().any(|x| same_pair(f, x)) && pair_exists(db, f).await?
            }
        } else {
            false
        };
        let state = classify_recheck(
            original_ready,
            current_ready,
            same_pack,
            complete && evidence,
            present,
        );
        persist_outcome(db, item, run, state).await?;
    }
    Ok(())
}

type Db = surrealdb::Surreal<surrealdb::engine::any::Any>;

fn complete_findings(run: &CheckRunRecord, rows: &[CheckRunFinding]) -> bool {
    let mut seqs = HashSet::new();
    let mut keys = HashSet::new();
    run.summary.rule_results.iter().all(|r| {
        r.engine != "spatial"
            || r.violation_total
                == rows
                    .iter()
                    .filter(|f| f.engine == r.engine && f.rule_id == r.rule_id)
                    .count()
    }) && rows.len() == run.summary.total_findings
        && rows.iter().all(|f| {
            f.run_id == run.run_id
                && f.seq >= 0
                && seqs.insert(f.seq)
                && !f.fingerprint.trim().is_empty()
                && keys.insert(&f.fingerprint)
                && f.kind == "violation"
        })
}

fn valid_origin(
    link: &Link,
    original: &CheckRunRecord,
    run: &CheckRunRecord,
    f: &CheckRunFinding,
) -> bool {
    if f.run_id != original.run_id
        || link.rule_seq != Some(f.seq)
        || f.kind != "violation"
        || f.engine != "spatial"
        || f.fingerprint.trim().is_empty()
        || f.fingerprint != link.rule_fingerprint
        || f.source_refno.trim().is_empty()
        || f.target_refno.as_ref().is_none_or(|t| t.trim().is_empty())
        || f.target_refno
            .as_ref()
            .is_some_and(|t| normalize_refno_key(t) == normalize_refno_key(&f.source_refno))
    {
        return false;
    }
    let requirement = |batch: &CheckRunRecord| {
        let mut rows = batch
            .summary
            .rule_results
            .iter()
            .filter(|r| r.engine == f.engine && r.rule_id == f.rule_id);
        let row = rows.next()?;
        if rows.next().is_some() || row.assessment.coverage.checked == 0 || row.truncated {
            return None;
        }
        Some(row.assessment.effective_requirement.clone())
    };
    requirement(original)
        .is_some_and(|text| !text.trim().is_empty() && requirement(run) == Some(text))
}

fn same_pair(a: &CheckRunFinding, b: &CheckRunFinding) -> bool {
    let ids = |x: &CheckRunFinding| {
        let mut pair = [
            normalize_refno_key(&x.source_refno),
            normalize_refno_key(x.target_refno.as_deref().unwrap_or_default()),
        ];
        pair.sort();
        pair
    };
    a.engine == b.engine && a.rule_id == b.rule_id && ids(a) == ids(b)
}

async fn pair_exists(db: &Db, f: &CheckRunFinding) -> anyhow::Result<bool> {
    for raw in [
        f.source_refno.as_str(),
        f.target_refno.as_deref().unwrap_or_default(),
    ] {
        let id = normalize_refno_key(raw);
        if !id.parse::<aios_core::RefU64>().is_ok_and(|r| r.is_valid()) {
            return Ok(false);
        }
        let mut res = db
            .query("SELECT VALUE true FROM type::thing('pe',$key) WHERE deleted=false LIMIT 1")
            .bind(("key", id))
            .await?
            .check()?;
        let hits: Vec<bool> = res.take(0)?;
        if hits != [true] {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn persist_outcome(
    db: &Db,
    link: &Link,
    run: &CheckRunRecord,
    state: RecheckState,
) -> anyhow::Result<()> {
    db.query("UPDATE review_tasks SET clearance_recheck_state=$outcome
        WHERE id_str=$id AND model_name=$model AND source='rule_check'
          AND rule_run_id=$origin AND rule_fingerprint=$fingerprint AND clearance_recheck_run=$run
          AND clearance_recheck_state='pending' AND status NOT IN ['approved','cancelled'] AND deleted!=true")
        .bind(("outcome",state.as_str())).bind(("id",link.id_str.clone())).bind(("model",run.project.clone()))
        .bind(("origin",link.rule_run_id.clone())).bind(("fingerprint",link.rule_fingerprint.clone()))
        .bind(("run",run.run_id.clone())).await?.check()?;
    Ok(())
}

pub(crate) async fn watch_clearance(state: AppState) {
    if !orchestrator::store_is_durable() {
        return;
    }
    let mut events = events::event_sender().subscribe();
    let mut next = tokio::time::Instant::now();
    loop {
        let task = tokio::select! {
            _=tokio::time::sleep_until(next)=>None,
            value=events.recv()=>match value{
                Ok(e) if relevant(&e)=>e.task_id,
                Ok(_)=>continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed)=>return,
                Err(_)=>None,
            },
        };
        let seconds = match recheck(&state, task.as_deref()).await {
            Ok(true) => 5,
            Ok(false) => 120,
            Err(e) => {
                log::warn!("净空复核等待下轮对账 {e}");
                120
            }
        };
        next = tokio::time::Instant::now() + Duration::from_secs(seconds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_completed_model_tasks_trigger_rechecks() {
        let mut event = events::WsEvent {
            topic: events::Topic::Tasks,
            ty: "task_finished",
            task_id: Some("test".into()),
            payload: serde_json::json!({"state":"succeeded","result":{"units":[]}}),
        };
        assert!(relevant(&event));
        event.payload["state"] = "failed".into();
        assert!(!relevant(&event));
        event.payload = serde_json::json!({"state":"succeeded","kind":"rvm_check"});
        assert!(!relevant(&event));
    }
    #[test]
    fn incomplete_or_changed_evidence_cannot_offer_resolution() {
        for mask in 0..16 {
            for present in [false, true] {
                let state = classify_recheck(
                    mask & 1 != 0,
                    mask & 2 != 0,
                    mask & 4 != 0,
                    mask & 8 != 0,
                    present,
                );
                let expected = if mask != 15 {
                    RecheckState::Uncheckable
                } else if present {
                    RecheckState::Persistent
                } else {
                    RecheckState::PendingConfirmation
                };
                assert_eq!(state, expected, "mask={mask}, present={present}");
                assert_eq!(
                    state,
                    classify_recheck(
                        mask & 1 != 0,
                        mask & 2 != 0,
                        mask & 4 != 0,
                        mask & 8 != 0,
                        present
                    )
                );
                assert_ne!(state.as_str(), "approved");
            }
        }
    }
}

#[cfg(test)]
#[path = "clearance_lifecycle_tests.rs"]
mod lifecycle;
