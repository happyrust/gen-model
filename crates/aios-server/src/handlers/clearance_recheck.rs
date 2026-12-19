//! 校审净空任务只追加复核证据，保留原有审批状态和历史。
use super::rule_check::{execution_context, scoped_run};
use crate::AppState;
use aios_database::{
    events,
    model::task_change_list::ChangeStore,
    spatial::rule_check::{
        delta::CreateDeltaRunParams,
        orchestrator::{self, CheckRunManager, CreateRunParams},
        readiness,
        store::{CheckRunRecord, RuleCheckStore},
    },
};
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashSet},
    time::Duration,
};

#[derive(Deserialize)]
struct Link {
    id_str: String,
    rule_run_id: String,
    rule_fingerprint: String,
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

async fn recheck(state: &AppState, task: Option<&str>) -> anyhow::Result<()> {
    let db = crate::review::db::fresh_review_db().await?;
    let mut res=db.query("SELECT id_str,rule_run_id,rule_fingerprint,clearance_recheck_run,clearance_recheck_state FROM review_tasks WHERE source='rule_check' AND model_name=$model AND deleted!=true AND status NOT IN ['approved','cancelled'] AND rule_run_id!=NONE AND rule_fingerprint!=NONE")
        .bind(("model",state.identity.project.clone())).await?.check()?;
    let links: Vec<Link> = res.take(0)?;
    if links.is_empty() {
        return Ok(());
    }
    let marks = readiness::snapshot_dbnum_watermarks().await?;
    if marks.is_empty()
        || marks.iter().any(|m| {
            m.is_writing()
                || m.has_model_debt()
                || m.has_invalid_watermark()
                || m.is_design_db() && !m.initialized
        })
    {
        return Ok(());
    }
    let store = RuleCheckStore::global();
    let manager = CheckRunManager::global();
    let pack = store.get_active_rule_pack(&state.identity.project).await?;
    let mut visited = HashSet::new();
    for link in &links {
        if !visited.insert(&link.rule_run_id) {
            continue;
        }
        let Ok(original) = scoped_run(state, &link.rule_run_id).await else {
            continue;
        };
        if !original.durable
            || !original.precise
            || !original.engines.iter().any(|x| x == "spatial")
        {
            continue;
        }
        let mut reference = original.clone();
        if let Some(id) = &link.clearance_recheck_run {
            if let Ok(prior) = scoped_run(state, id).await {
                if !prior.status.is_terminal() {
                    continue;
                }
                if prior.matches_watermarks(&marks)
                    && link.clearance_recheck_state.as_deref() == Some("pending")
                {
                    let current = marks.as_slice();
                    save_outcome(&links, &original, &prior, current).await?;
                    continue;
                }
                if prior.reusable_coverage() || prior.matches_watermarks(&marks) {
                    reference = prior;
                }
            }
        }
        let same_pack = reference.rule_pack_revision == pack.revision
            && reference.rule_pack_checksum.as_deref() == Some(pack.checksum.as_str());
        if reference.matches_watermarks(&marks) && same_pack {
            continue;
        }
        let mut changed = BTreeSet::new();
        if let Some(id) = task
            && reference.reusable_coverage()
            && same_pack
        {
            let created = state.tasks.created_at(id).or_else(|| {
                aios_database::store_ops::task_history_log::TaskHistory::global().created_at(id)
            });
            if let Some(rows) = created.and_then(|time| ChangeStore::global().get(id, &time)) {
                let compatible = !rows.truncated
                    && rows.items.len() == rows.total as usize
                    && reference.watermarks.len() == marks.len()
                    && marks.iter().all(|target| {
                        reference
                            .watermarks
                            .iter()
                            .find(|w| w.dbnum == target.dbnum)
                            .is_some_and(|w| {
                                if w.dbnum == rows.dbnum {
                                    w.is_design_db()
                                        && w.model_sesno.checked_add(1) == Some(rows.start_sesno)
                                        && target.model_sesno == rows.end_sesno
                                } else {
                                    w == target
                                }
                            })
                    });
                if compatible {
                    for row in &rows.items {
                        changed.insert(row.refno.clone());
                        if let Some(root) = &row.root_refno {
                            changed.insert(root.clone());
                        }
                    }
                }
            }
        }
        let ctx = execution_context(state)
            .await
            .map_err(|_| anyhow::anyhow!("复核上下文不可用"))?;
        if !ctx.durable {
            return Ok(());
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
        let Ok(queued) = queued else {
            log::warn!("净空复核等待模型就绪");
            continue;
        };
        let update = "UPDATE review_tasks SET clearance_recheck_run=$run, clearance_recheck_state=$state WHERE rule_run_id=$origin AND source='rule_check' AND model_name=$model AND deleted!=true AND status NOT IN ['approved','cancelled']";
        db.query(update)
            .bind(("run", queued.run_id.clone()))
            .bind(("origin", original.run_id.clone()))
            .bind(("model", state.identity.project.clone()))
            .bind(("state", "pending"))
            .await?
            .check()?;
        let started = tokio::time::Instant::now();
        let final_run = loop {
            if started.elapsed() > Duration::from_secs(3600) {
                break None;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(r) = store.get_run(&queued.run_id).await? else {
                break None;
            };
            if r.status.is_terminal() {
                break Some(r);
            }
        };
        let current = readiness::snapshot_dbnum_watermarks().await?;
        if let Some(run) = final_run {
            save_outcome(&links, &original, &run, &current).await?;
        }
    }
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

async fn save_outcome(
    links: &[Link],
    original: &CheckRunRecord,
    run: &CheckRunRecord,
    current: &[readiness::DbnumWatermarkSnapshot],
) -> anyhow::Result<()> {
    let store = RuleCheckStore::global();
    let db = crate::review::db::fresh_review_db().await?;
    let original_ready = original.reusable_coverage()
        && original.readiness_status == readiness::ReadinessStatus::Passed;
    let current_ready = run.reusable_coverage()
        && run.matches_watermarks(current)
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
    let evidence_complete = findings.len() == run.summary.total_findings
        && findings
            .iter()
            .all(|f| f.run_id == run.run_id && !f.fingerprint.trim().is_empty());
    let fingerprints: HashSet<_> = findings.iter().map(|f| f.fingerprint.as_str()).collect();
    for item in links.iter().filter(|l| l.rule_run_id == original.run_id) {
        let state = classify_recheck(
            original_ready,
            current_ready,
            same_pack,
            evidence_complete && !item.rule_fingerprint.trim().is_empty(),
            fingerprints.contains(item.rule_fingerprint.as_str()),
        )
        .as_str();
        db.query("UPDATE review_tasks SET clearance_recheck_state=$outcome WHERE id_str=$id AND clearance_recheck_run=$run AND status NOT IN ['approved','cancelled'] AND deleted!=true")
                .bind(("outcome",state)).bind(("id",item.id_str.clone())).bind(("run",run.run_id.clone())).await?.check()?;
    }
    Ok(())
}

pub(crate) async fn watch_clearance(state: AppState) {
    if !orchestrator::store_is_durable() {
        return;
    }
    let mut events = events::event_sender().subscribe();
    let mut reconcile = tokio::time::interval(Duration::from_secs(120));
    reconcile.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let task = tokio::select! {
            _=reconcile.tick()=>None,
            value=events.recv()=>match value{
                Ok(e) if relevant(&e)=>e.task_id,
                Ok(_)=>continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed)=>return,
                Err(_)=>None,
            },
        };
        if let Err(e) = recheck(&state, task.as_deref()).await {
            log::warn!("净空复核等待下轮对账 {e}");
        }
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
