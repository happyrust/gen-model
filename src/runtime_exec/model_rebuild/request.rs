//! The queue owns execution. This row records an accepted operator request
//! independently of the lifetime or id of the queue row that carries it.
use super::*;
use crate::model::{generator_identity::generator_fingerprint, source::SourceVersion};
use crate::runtime_exec::increment_host::{BatchIntent, DataPhase, DiscoveredBatch, IncrementHost};
use crate::store_ops::task_registry::TaskRegistry;
use aios_e3d_record::frozen_source::{FrozenSource, FrozenSourceFault};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use surrealdb::{Surreal, engine::any::Any};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Request {
    project: String,
    dbnum: u32,
    request_id: String,
    revision: String,
    target_sesno: i32,
    token: String,
    generator: String,
    expected_roots: usize,
    original_task_id: Option<String>,
    task_id: Option<String>,
    recovered_from_task_id: Option<String>,
    status: String,
    reason: Option<String>,
    attempts: u32,
    #[serde(default)]
    probe_failures: u32,
    #[serde(default)]
    requested_at_ms: i64,
    retry_at: i64,
}

fn unique_id(prefix: &str) -> String {
    format!(
        "{}-{}-{}",
        TaskRegistry::new_task_id(prefix),
        std::process::id(),
        chrono::Utc::now().timestamp_subsec_nanos()
    )
}

impl Request {
    fn receipt(&self) -> RequestReceipt {
        RequestReceipt {
            rebuild_request_id: self.request_id.clone(),
            persistent: true,
            target_sesno: self.target_sesno,
            recovered_from_task_id: self.recovered_from_task_id.clone(),
            revision: self.revision.clone(),
        }
    }

    fn public(&self) -> serde_json::Value {
        let mut view = serde_json::json!(self.receipt());
        let active = rebuild::active_for_dbnum(self.dbnum).filter(|a| {
            a.request
                .as_ref()
                .is_some_and(|r| r.revision == self.revision)
        });
        view["status"] = self.status.clone().into();
        view["task_id"] = active
            .map(|a| a.task_id)
            .or_else(|| self.task_id.clone())
            .into();
        view["original_task_id"] = self.original_task_id.clone().into();
        view["expected_roots"] = self.expected_roots.into();
        view["reason"] = self.reason.clone().into();
        view["attempts"] = self.attempts.into();
        view["probe_failures"] = self.probe_failures.into();
        view["requested_at_ms"] = self.requested_at_ms.into();
        view["retry_at_ms"] = self.retry_at.into();
        view
    }
}

async fn read_on(db: &Surreal<Any>, n: u32) -> anyhow::Result<Option<Request>> {
    let mut response = db
        .query(format!("SELECT * FROM model_rebuild_request:{n}"))
        .await?
        .check()?;
    Ok(response.take::<Vec<Request>>(0)?.pop())
}

async fn save(db: &Surreal<Any>, row: &Request, prior: Option<&Request>) -> anyhow::Result<()> {
    // Compare both revision and status: task_end can mark a request completed
    // between recovery's read and the next admission.
    let n = row.dbnum;
    let sql = if prior.is_some() {
        format!(
            "UPDATE model_rebuild_request:{n} CONTENT $row WHERE revision=$previous AND status=$state RETURN AFTER;"
        )
    } else {
        format!("CREATE model_rebuild_request:{n} CONTENT $row RETURN AFTER;")
    };
    let mut query = db.query(sql).bind(("row", row.clone()));
    if let Some(prior) = prior {
        query = query
            .bind(("previous", prior.revision.clone()))
            .bind(("state", prior.status.clone()));
    }
    let written: Vec<Request> = query.await?.check()?.take(0)?;
    anyhow::ensure!(
        written.len() == 1 && written[0].revision == row.revision,
        "重建请求已变更，请重新核对"
    );
    Ok(())
}

fn probe_failure(row: &Request, err: &anyhow::Error) -> Request {
    let mut failed = row.clone();
    if requires_review(err) {
        failed.status = "review".into();
    }
    failed.retry_at = chrono::Utc::now().timestamp_millis() + retry_delay(row.probe_failures);
    failed.probe_failures = row.probe_failures.saturating_add(1);
    failed.reason = Some(format!("{err:#}").chars().take(350).collect());
    failed
}

fn generation_failure(row: &Request, limit: usize) -> Request {
    let mut failed = row.clone();
    failed.attempts = row.attempts.saturating_add(1);
    if limit > 0 && failed.attempts as usize >= limit {
        failed.status = "failed".into();
    }
    let backoff = crate::model_domain::model_root_ledger::retry_backoff(failed.attempts);
    failed.retry_at = chrono::Utc::now().timestamp_millis() + backoff.as_millis() as i64;
    failed.reason = Some("整库模型尚未完整提交".into());
    failed
}

fn previous_source(token: &str) -> anyhow::Result<FrozenSource> {
    use anyhow::Context;
    FrozenSource::from_commit_token_json(token).context(FrozenSourceFault::Identity)
}

pub(crate) async fn views() -> anyhow::Result<HashMap<u32, serde_json::Value>> {
    if !crate::options::store_mode().is_durable() {
        return Ok(HashMap::new());
    }
    let rows: Vec<Request> = SUL_DB
        .query("SELECT * FROM model_rebuild_request WHERE project=$project")
        .bind(("project", aios_core::get_db_option().project_name.clone()))
        .await?
        .check()?
        .take(0)?;
    Ok(rows
        .into_iter()
        .map(|row| (row.dbnum, row.public()))
        .collect())
}

pub(super) async fn current(
    n: u32,
    previous: Option<String>,
) -> anyhow::Result<(SourceVersion, FrozenSource)> {
    tokio::task::spawn_blocking(move || {
        let version = crate::model::source::latest_source_version(n)?;
        let source = FrozenSource::capture(&version.file)?;
        anyhow::ensure!(
            source.dbnum() as u32 == n
                && source.db_type() == version.db_type
                && version.db_type.eq_ignore_ascii_case("DESI"),
            FrozenSourceFault::Identity
        );
        anyhow::ensure!(
            source.target_sesno() == version.sesno,
            FrozenSourceFault::Unreadable
        );
        if let Some(previous) = previous {
            previous_source(&previous)?.validate_rebuild_target(&source)?;
        } else {
            source.verified_session_chain()?;
        }
        Ok((version, source))
    })
    .await?
}

pub(super) fn batch(
    project: String,
    version: &SourceVersion,
    applied: i32,
) -> anyhow::Result<DiscoveredBatch> {
    let latest = i32::try_from(version.sesno)?;
    anyhow::ensure!(applied <= latest, FrozenSourceFault::Rollback);
    Ok(DiscoveredBatch {
        project,
        dbnum: version.dbnum,
        db_type: version.db_type.clone(),
        phase: DataPhase::Design,
        epoch_id: 0,
        intent: if applied < latest {
            BatchIntent::ApplyWindow
        } else {
            BatchIntent::ModelOnly
        },
        model_start_sesno: Some(0),
        file_name: version
            .file
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        path: version.file.clone(),
        applied_sesno: applied,
        file_latest_sesno: latest,
        previous_observed_sesno: applied,
        first_pending_sesno_time: None,
        file_latest_sesno_time: version.session_time.clone(),
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: Default::default(),
    })
}

pub(super) async fn admit(
    increment: &IncrementHost,
    project: String,
    n: u32,
    restoring: bool,
) -> anyhow::Result<Option<ModelRebuildReceipt>> {
    let durable = crate::options::store_mode().is_durable();
    let previous = if durable {
        read_on(&SUL_DB, n).await?
    } else {
        None
    };
    if let Some(row) = &previous {
        anyhow::ensure!(
            row.project == project && row.dbnum == n,
            "待核对的整库请求与当前项目不符"
        );
    }
    let outstanding = previous.as_ref().filter(|row| row.status == "pending");
    if restoring {
        let Some(row) = outstanding else {
            return Ok(None);
        };
        if row.retry_at > chrono::Utc::now().timestamp_millis()
            || rebuild::is_active(n)
            || increment
                .batch_failure_parked(n, row.target_sesno)
                .is_some()
        {
            return Ok(None);
        }
    }
    // Retrying a POST cannot authorize a different file with the same session.
    let prior_source = previous
        .as_ref()
        .filter(|row| matches!(row.status.as_str(), "pending" | "review"));
    let (version, source) = current(n, prior_source.map(|r| r.token.clone())).await?;
    let latest = i32::try_from(version.sesno)?;
    if let Some(receipt) = rebuild::matching_receipt(&version, latest)
        && (!durable
            || receipt
                .request
                .as_ref()
                .is_some_and(|r| outstanding.is_some_and(|row| row.revision == r.revision)))
    {
        return Ok(Some(receipt));
    }
    let applied = crate::store_ops::dbnum_state::applied_sesno(n).await?;
    let found = batch(project.clone(), &version, applied)?;
    let expected = crate::model::window_root_plan::enumerate_target_roots(n, version.sesno)
        .await?
        .len();
    let source = crate::e3d_direct::primitives::remote_io(move || source.reopen_verified()).await?;
    let mut request = if durable {
        let row = Request {
            project,
            dbnum: n,
            request_id: outstanding
                .map(|r| r.request_id.clone())
                .unwrap_or_else(|| unique_id("rebuild")),
            revision: unique_id("rev"),
            target_sesno: latest,
            token: source.commit_token_json()?,
            generator: generator_fingerprint().into(),
            expected_roots: expected,
            original_task_id: outstanding.and_then(|r| r.original_task_id.clone()),
            task_id: None,
            recovered_from_task_id: outstanding.and_then(|r| {
                r.task_id
                    .clone()
                    .or_else(|| r.recovered_from_task_id.clone())
            }),
            status: "pending".into(),
            reason: None,
            attempts: outstanding
                .filter(|r| r.target_sesno == latest)
                .map_or(0, |r| r.attempts),
            probe_failures: 0,
            requested_at_ms: outstanding.map_or_else(
                || chrono::Utc::now().timestamp_millis(),
                |r| r.requested_at_ms,
            ),
            retry_at: 0,
        };
        save(&SUL_DB, &row, previous.as_ref()).await?;
        Some(row)
    } else {
        None
    };
    let (outcome, mut task_id) = rebuild::enqueue_full(increment, &found, version, Some(expected))?;
    if let Some(row) = &mut request {
        task_id = rebuild::bind_request(n, row.receipt())
            .ok_or_else(|| anyhow::anyhow!("重建任务已结束，保留持久请求"))?;
        let unbound = row.clone();
        row.task_id = Some(task_id.clone());
        row.original_task_id.get_or_insert_with(|| task_id.clone());
        save(&SUL_DB, row, Some(&unbound)).await?;
    }
    println!(
        "整库模型重建已受理 dbnum={n} roots={expected} target={latest} outcome={outcome:?} task={task_id} recovered={restoring}"
    );
    Ok(Some(ModelRebuildReceipt {
        task_id,
        dbnum: n,
        expected_roots: expected,
        state: if matches!(outcome, Enqueued::New) {
            "new"
        } else {
            "merged"
        },
        request: request.map(|r| r.receipt()),
    }))
}

fn requires_review(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<FrozenSourceFault>(),
        Some(
            FrozenSourceFault::Replaced
                | FrozenSourceFault::Identity
                | FrozenSourceFault::Rollback
                | FrozenSourceFault::MissingTarget
                | FrozenSourceFault::AnchorChanged
        )
    )
}

pub(crate) async fn recover(increment: &IncrementHost) {
    if !crate::options::store_mode().is_durable()
        || !crate::options::model_full_rebuild_enabled()
        || crate::options::data_face().is_read_through()
    {
        return;
    }
    let project = aios_core::get_db_option().project_name.clone();
    let result = async {
        let rows: Vec<Request> = SUL_DB
            .query("SELECT * FROM model_rebuild_request WHERE status='pending' AND project=$project AND retry_at <= $now")
            .bind(("project", project.clone()))
            .bind(("now", chrono::Utc::now().timestamp_millis()))
            .await?
            .check()?
            .take(0)?;
        for row in rows {
            let n = row.dbnum;
            if !increment.watch_admits(n) || rebuild::is_active(n)
                || crate::model_domain::model_type_scope::still_deferred(n, row.target_sesno)
            {
                continue;
            }
            let _lock = rebuild::admission_lock(n).lock_owned().await;
            if let Err(err) = admit(increment, project.clone(), n, true).await {
                let failed = probe_failure(&row, &err);
                log::warn!("dbnum={n} 手动整库请求恢复等待核对 {}: {err:#}", failed.status);
                if let Err(error) = save(&SUL_DB, &failed, Some(&row)).await {
                    log::warn!("dbnum={n} 未记录旧修订的核对结果: {error:#}");
                }
            }
        }
        anyhow::Ok(())
    }.await;
    if let Err(err) = result {
        log::error!("读取或恢复整库请求失败: {err:#}");
    }
}

fn retry_delay(attempts: u32) -> i64 {
    (5000_i64 << attempts.min(6)).min(300000)
}

pub(crate) async fn claim(
    n: u32,
    task: &str,
    source: FrozenSource,
) -> anyhow::Result<Option<RequestReceipt>> {
    let _lock = rebuild::admission_lock(n).lock_owned().await;
    let Some(request) = rebuild::active_for_dbnum(n)
        .filter(|a| a.task_id == task)
        .and_then(|a| a.request)
    else {
        return Ok(None);
    };
    let row = read_on(&SUL_DB, n)
        .await?
        .ok_or_else(|| anyhow::anyhow!("整库请求不存在"))?;
    anyhow::ensure!(
        row.revision == request.revision
            && row.status == "pending"
            && row.generator == generator_fingerprint(),
        "整库请求已换代，停止旧任务"
    );
    let token = row.token.clone();
    let verified = tokio::task::spawn_blocking(move || {
        previous_source(&token)?.validate_rebuild_target(&source)
    })
    .await?;
    if let Err(err) = verified {
        save(&SUL_DB, &probe_failure(&row, &err), Some(&row)).await?;
        return Err(err);
    }
    if row.task_id.as_deref() != Some(task) {
        let mut transferred = row.clone();
        transferred.task_id = Some(task.into());
        save(&SUL_DB, &transferred, Some(&row)).await?;
    }
    Ok(Some(request))
}

pub(crate) async fn retry_after_failure(n: u32, req: &RequestReceipt) {
    let result = async {
        let Some(row) = read_on(&SUL_DB, n).await? else {
            return Ok(());
        };
        if row.revision == req.revision && row.status == "pending" {
            let failed =
                generation_failure(&row, crate::options::model_whole_library_retry_limit());
            save(&SUL_DB, &failed, Some(&row)).await?;
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(err) = result {
        log::warn!("dbnum={n} 整库重建重试记录失败: {err:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row() -> Request {
        Request {
            project: "AMS".into(),
            dbnum: 8000,
            request_id: unique_id("manual"),
            revision: unique_id("rev"),
            token: "private-source".into(),
            generator: "gen".into(),
            expected_roots: 953,
            original_task_id: Some("old".into()),
            task_id: Some("current".into()),
            recovered_from_task_id: Some("old".into()),
            target_sesno: 727,
            status: "pending".into(),
            reason: None,
            attempts: 0,
            probe_failures: 0,
            requested_at_ms: 1,
            retry_at: 0,
        }
    }

    #[tokio::test]
    async fn an_old_binding_cannot_resurrect_or_overwrite_an_accepted_request() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("rebuild").await.unwrap();
        let a = row();
        save(&db, &a, None).await.unwrap();
        let mut b = a.clone();
        b.revision = unique_id("rev");
        b.target_sesno = 731;
        save(&db, &b, Some(&a)).await.unwrap();
        assert!(save(&db, &a, Some(&a)).await.is_err());
        let loaded = read_on(&db, 8000).await.unwrap().unwrap();
        assert_eq!(loaded.request_id, a.request_id);
        assert_eq!(loaded.target_sesno, 731);
        assert!(!loaded.public().to_string().contains("private-source"));
        db.query("UPDATE model_rebuild_request:8000 SET status='completed'")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert!(save(&db, &b, Some(&b)).await.is_err());
        assert_eq!(
            read_on(&db, 8000).await.unwrap().unwrap().status,
            "completed"
        );
    }

    #[test]
    fn source_failures_do_not_exhaust_generation_retries() {
        let mut request = row();
        for _ in 0..8 {
            request = probe_failure(&request, &FrozenSourceFault::Unreadable.into());
        }
        assert_eq!((request.attempts, request.probe_failures), (0, 8));
        let once = generation_failure(&request, 2);
        assert_eq!(once.status, "pending");
        assert_eq!(generation_failure(&once, 2).status, "failed");
        for _ in 0..8 {
            request = generation_failure(&request, 0);
        }
        assert_eq!(request.status, "pending");
        for fault in [
            FrozenSourceFault::Replaced,
            FrozenSourceFault::Identity,
            FrozenSourceFault::Rollback,
            FrozenSourceFault::MissingTarget,
            FrozenSourceFault::AnchorChanged,
        ] {
            let held = probe_failure(&request, &fault.into());
            assert_eq!(held.status, "review");
            assert_eq!(held.request_id, request.request_id);
            assert_eq!(held.task_id, request.task_id);
        }
        assert!(requires_review(&previous_source("truncated").unwrap_err()));
    }

    #[test]
    fn only_a_current_data_face_gets_model_only() {
        let version = SourceVersion {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: "ams8000_0001".into(),
            sesno: 727,
            session_time: None,
        };
        for applied in [0, 725, 727] {
            let b = batch("AMS".into(), &version, applied).unwrap();
            assert_eq!(
                b.intent,
                if applied == 727 {
                    BatchIntent::ModelOnly
                } else {
                    BatchIntent::ApplyWindow
                }
            );
            assert_eq!(b.model_start_sesno, Some(0));
            assert_eq!(b.applied_sesno, applied);
        }
        assert!(batch("AMS".into(), &version, 728).is_err());
    }
}
