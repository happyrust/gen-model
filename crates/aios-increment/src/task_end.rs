use std::collections::BTreeMap;

use anyhow::Context;
use surrealdb::{Surreal, engine::any::Any};

use crate::increment_tail::{render_confirmed_empty_baseline, render_watermark_advance};
use crate::surql::escape_surql_str;
use crate::surreal_exec::retry_surreal_write_operation;
use crate::tree_idx_sql::{IngestIndex, render_ingest_state};
use crate::write_state::render_mark_finished;

pub const WATERMARK_TABLE: &str = "dbnum_watermark";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskModelOutcome {
    /// 已在目标会话枚举整库并执行全部根。窗口的数值左端为零也不能替代这项证明。
    pub whole_library: bool,
    pub all_roots_ok: bool,
    pub dead_roots: usize,
    /// 生成时实际用到的最早目录会话。只提供核对起点，不能替代全库落款。
    pub catalogue_observations: BTreeMap<u32, u32>,
    pub catalogue_sessions: Option<BTreeMap<u32, u32>>,
    pub room_generation: RoomGenerationStamp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RoomGenerationStamp {
    #[default]
    Untouched,
    Cleared,
    Aligned(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskDataOutcome {
    pub confirmed_empty: bool,
    pub tree_index: Option<IngestIndex>,
}

#[derive(Debug, Clone)]
pub struct TaskEnd {
    pub dbnum: u32,
    pub target_sesno: i32,
    pub data: Option<TaskDataOutcome>,
    pub target_time: Option<String>,
    pub model: Option<TaskModelOutcome>,
    pub model_base_sesno: Option<i32>,
}

impl TaskEnd {
    pub fn model_stamps(&self) -> bool {
        self.model.as_ref().is_some_and(|model| model.all_roots_ok)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskEndReceipt {
    pub model_watermark_advanced: bool,
    pub model_sesno: Option<i32>,
    pub blocked_by_data: bool,
    pub model_watermark_discontinuous: bool,
}

impl TaskEndReceipt {
    pub fn should_stamp_room_generation(&self) -> bool {
        self.model_sesno.is_some() && !self.model_watermark_discontinuous
    }
}

fn render_watermark_update(end: &TaskEnd, generator_fingerprint: &str) -> String {
    let TaskEnd {
        dbnum,
        target_sesno,
        ..
    } = *end;
    let mut sets: Vec<String> = Vec::new();
    let mut stamps = false;

    if let Some(model) = &end.model {
        if end.model_stamps() {
            stamps = true;
            let base = end.model_base_sesno.unwrap_or(0).max(0);
            let gate = |field: &str, expr: String| -> String {
                if base > 0 {
                    format!(
                        "{field} = IF {base} <= (model_sesno ?: 0) THEN {expr} ELSE {field} END"
                    )
                } else {
                    format!("{field} = {expr}")
                }
            };
            if let Some(time) = end.target_time.as_deref() {
                sets.push(gate(
                    "model_sesno_time",
                    format!(
                        "IF {target_sesno} >= (model_sesno ?: 0) \
                         THEN '{}' ELSE model_sesno_time END",
                        escape_surql_str(time)
                    ),
                ));
            }
            sets.push(gate(
                "model_sesno",
                format!("math::max([model_sesno ?: 0, {target_sesno}])"),
            ));
            sets.push(gate("model_settled_at", "time::now()".to_owned()));
            // 只有显式整库覆盖才能替换旧生成器。窄窗不会消除生成器迁移欠账。
            if model.whole_library && end.model_base_sesno == Some(0) {
                sets.push(format!(
                    "model_generator = '{}'",
                    escape_surql_str(generator_fingerprint)
                ));
            }
            if !model.catalogue_observations.is_empty()
                || model
                    .catalogue_sessions
                    .as_ref()
                    .is_some_and(|m| !m.is_empty())
            {
                sets.push(gate(
                    "model_catalogue_observations",
                    catalogue_observation_expr(model),
                ));
            }
            if let Some(stamps) = model
                .catalogue_sessions
                .as_ref()
                .filter(|stamps| !stamps.is_empty())
            {
                sets.push(gate(
                    "model_catalogue_sessions",
                    catalogue_stamp_merge_expr(stamps),
                ));
            }
            match &model.room_generation {
                RoomGenerationStamp::Untouched => {}
                RoomGenerationStamp::Cleared => {
                    sets.push(gate("model_room_generation", "NONE".to_owned()));
                    sets.push(gate("model_room_stray_generations", "[]".to_owned()));
                }
                RoomGenerationStamp::Aligned(generation) => {
                    sets.push(gate(
                        "model_room_generation",
                        format!("'{}'", escape_surql_str(generation)),
                    ));
                    sets.push(gate("model_room_stray_generations", "[]".to_owned()));
                }
            }
        }
        sets.push(format!("model_dead_roots = {}", model.dead_roots));
        sets.push(format!("model_roots_observed_at = {target_sesno}"));
    }

    sets.push("state_revision = (state_revision ?? 0) + 1".to_owned());
    sets.push("updated_at = time::now()".to_owned());

    let guard = if stamps {
        format!(" WHERE (applied_sesno ?: 0) >= {target_sesno}")
    } else {
        String::new()
    };
    format!(
        "UPDATE {WATERMARK_TABLE}:{dbnum} SET {}{guard} RETURN id, model_sesno, $before.model_sesno AS previous_model_sesno;",
        sets.join(", ")
    )
}

// 同一事务中基于旧行做集合合并。窄窗不能刷新已有承诺，级联只清除自己覆盖的旧观察。
fn catalogue_observation_expr(model: &TaskModelOutcome) -> String {
    let empty = BTreeMap::new();
    let covered = model.catalogue_sessions.as_ref().unwrap_or(&empty);
    let guards = covered
        .iter()
        .map(|(db, session)| format!("($seen.dbnum != {db} OR $seen.session > {session})"))
        .collect::<Vec<_>>();
    let old = if guards.is_empty() {
        "(model_catalogue_observations ?? [])".to_string()
    } else {
        format!(
            "(model_catalogue_observations ?? []).filter(|$seen| {})",
            guards.join(" AND ")
        )
    };
    let mut ids = Vec::new();
    let mut additions = Vec::new();
    for (&db, &session) in &model.catalogue_observations {
        if covered.get(&db).is_some_and(|s| *s >= session) {
            continue;
        }
        ids.push(db.to_string());
        // 先在事务内固定旧观察，再按目录库压缩成一项。已有整库落款的目录由落款驱动级联。
        additions.push(format!(
            "IF {db} NOT IN $known OR {db} IN $remaining.dbnum THEN \
             [{{ dbnum: {db}, session: math::min(array::concat([{session}], \
             $remaining.filter(|$s| $s.dbnum = {db}).map(|$s| $s.session))) }}] ELSE [] END"
        ));
    }
    if additions.is_empty() {
        return old;
    }
    format!(
        "{{ LET $remaining = {old}; LET $known = (model_catalogue_sessions ?? []).dbnum; \
         RETURN array::concat($remaining.filter(|$seen| $seen.dbnum NOT IN [{}]), \
         array::flatten([{}])); }}",
        ids.join(", "),
        additions.join(", ")
    )
}

fn catalogue_stamp_merge_expr(stamps: &BTreeMap<u32, u32>) -> String {
    let dbnums = stamps
        .keys()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let entries = stamps
        .iter()
        .map(|(dbnum, session)| format!("{{ dbnum: {dbnum}, session: {session} }}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "array::concat(\
         (model_catalogue_sessions ?? []).filter(|$stamp| $stamp.dbnum NOT IN [{dbnums}]), \
         [{entries}])"
    )
}

pub fn render_task_end_tail(
    end: &TaskEnd,
    generator_fingerprint: &str,
    source_token: Option<&str>,
) -> String {
    render_tail_with_outbox(end, generator_fingerprint, source_token, false, None)
}

/// The payload is bound, never interpolated into the tail or its error message.
/// The unique key belongs to the frozen task, not a worker attempt.
#[derive(Clone, Debug, serde::Serialize)]
pub struct VerificationOutbox {
    pub job_key: String,
    pub site: String,
    pub task_id: String,
    pub dbnum: u32,
    pub start_sesno: i32,
    pub end_sesno: i32,
    pub revision: u64,
    pub payload: String,
}

/// A failed outbox statement with rollback evidence. Transport errors and
/// watermark failures must never be downgraded to an optional verification.
#[derive(Debug)]
pub struct VerificationWriteRolledBack;

impl std::fmt::Display for VerificationWriteRolledBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("校核登记失败，收尾事务已确认回滚")
    }
}

impl std::error::Error for VerificationWriteRolledBack {}

#[derive(Debug)]
pub struct VerificationCommitUnknown;

impl std::fmt::Display for VerificationCommitUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("未取得校核与模型收尾的事务确认")
    }
}

impl std::error::Error for VerificationCommitUnknown {}

fn acknowledges_rebuild(end: &TaskEnd, revision: Option<&str>) -> bool {
    revision.is_some() && end.model_stamps()
        && end.model.as_ref().is_some_and(|model| model.whole_library)
        && end.model_base_sesno == Some(0)
}

// Surreal 2.1 reports one failing statement. Every other statement of a
// cancelled transaction is QueryNotExecuted (the remote SDK flattens it).
fn outbox_rolled_back(
    errors: &[(usize, surrealdb::Error)],
    count: usize,
    ack: bool,
) -> bool {
    // ... finished; LET $job; IF !record::exists(...) ...; [ack;] watermark;
    if count < 4 + usize::from(ack) || errors.len() != count {
        return false;
    }
    let insert = count - 2 - usize::from(ack);
    errors.iter().enumerate().all(|(index,(slot,err))| {
        let cancelled = matches!(err, surrealdb::Error::Db(surrealdb::error::Db::QueryNotExecuted))
            || matches!(err, surrealdb::Error::Api(surrealdb::error::Api::Query(msg))
                if msg == "The query was not executed due to a failed transaction");
        *slot == index && if index == insert {
            !cancelled && !crate::surreal_exec::is_retryable_surreal_write_error(&err.to_string())
        } else {
            cancelled
        }
    })
}

fn render_tail_with_outbox(
    end: &TaskEnd,
    generator_fingerprint: &str,
    source_token: Option<&str>,
    outbox: bool,
    revision: Option<&str>,
) -> String {
    let data = end
        .data
        .as_ref()
        .map(|data| {
            let advance = render_watermark_advance(
                end.dbnum,
                end.target_sesno,
                end.target_time.as_deref(),
                source_token,
            );
            let empty =
                render_confirmed_empty_baseline(end.dbnum, end.target_sesno, data.confirmed_empty);
            let index = data
                .tree_index
                .as_ref()
                .map(|index| format!("{}\n", render_ingest_state(end.dbnum, index)))
                .unwrap_or_default();
            format!("{advance}\n{empty}\n{index}")
        })
        .unwrap_or_default();
    let finished = render_mark_finished(end.dbnum);
    // A retry after an ambiguous response must not invalidate the original
    // capture marker. A genuine new writer resets status to writing first.
    let finished = if outbox {
        format!(
            "IF (SELECT VALUE status FROM ONLY dbnum_write_state:{}) != 'finished' {{ {finished} }};",
            end.dbnum
        )
    } else {
        finished
    };
    // Keep the watermark as the last statement: its result is the task receipt.
    let enqueue = if outbox {
        format!(
            "LET $job = type::thing('rvm_increment_job', $verify.job_key);
             IF !record::exists($job) {{
               CREATE $job SET job_key=$verify.job_key, site=$verify.site,
                 task_id=$verify.task_id, dbnum=$verify.dbnum, start_sesno=$verify.start_sesno,
                 end_sesno=$verify.end_sesno, revision=$verify.revision, payload=$verify.payload,
                 status='capturing', attempt=1, created_ms=time::millis(time::now()),
                 marker=(SELECT VALUE finished_at FROM ONLY dbnum_write_state:{}) RETURN NONE;
             }};\n",
            end.dbnum
        )
    } else {
        String::new()
    };
    // The same transaction owns the marker, verification ticket, request
    // acknowledgement and watermark. Never acknowledge a marker-only fallback.
    let acknowledge = if let Some(rev) = revision.filter(|_| acknowledges_rebuild(end, revision)) {
        let n = end.dbnum;
        let target = end.target_sesno;
        format!(
            "UPDATE model_rebuild_request:{n} SET status='completed', completed_sesno={target}, completed_at=time::now()
             WHERE status='pending' AND revision='{}' AND generator='{}'
             AND target_sesno <= {target} AND (dbnum_watermark:{n}.applied_sesno ?? 0) >= {target} RETURN NONE;\n",
            escape_surql_str(rev), escape_surql_str(generator_fingerprint)
        )
    } else {
        String::new()
    };
    format!(
        "BEGIN TRANSACTION;\n{data}{finished}\n{enqueue}{acknowledge}{}\nCOMMIT TRANSACTION;",
        render_watermark_update(end, generator_fingerprint)
    )
}

pub async fn commit_task_end_on(
    db: &Surreal<Any>,
    end: &TaskEnd,
    generator_fingerprint: &str,
    max_tail_bytes: usize,
    source_token: Option<&str>,
) -> anyhow::Result<TaskEndReceipt> {
    commit_with_effects_on(db, end, generator_fingerprint, max_tail_bytes, source_token, None, None).await
}

pub async fn commit_with_verification_on(
    db: &Surreal<Any>,
    end: &TaskEnd,
    generator_fingerprint: &str,
    max_tail_bytes: usize,
    source_token: Option<&str>,
    outbox: &VerificationOutbox,
) -> anyhow::Result<TaskEndReceipt> {
    commit_with_effects_on(db, end, generator_fingerprint, max_tail_bytes, source_token, Some(outbox), None).await
}

pub async fn commit_with_effects_on(
    db: &Surreal<Any>,
    end: &TaskEnd,
    generator_fingerprint: &str,
    max_tail_bytes: usize,
    source_token: Option<&str>,
    outbox: Option<&VerificationOutbox>,
    revision: Option<&str>,
) -> anyhow::Result<TaskEndReceipt> {
    if let Some(job) = outbox {
        anyhow::ensure!(end.dbnum == job.dbnum, "verification outbox database mismatch");
    }
    let touched = commit_task_end_via(
        end, generator_fingerprint, max_tail_bytes, source_token,
        outbox.is_some(), revision,
        |sql| async move {
            let query = db.query(sql);
            match outbox {
                Some(job) => query.bind(("verify", job.clone())).await,
                None => query.await,
            }
        },
    ).await?;
    Ok(receipt_for(end, touched))
}

fn receipt_for(end: &TaskEnd, touched_model_sesno: Option<(i32, i32)>) -> TaskEndReceipt {
    let stamped = touched_model_sesno.is_some();
    let wanted_stamp = end.model_stamps();
    let (previous, observed_model_sesno) = touched_model_sesno.unwrap_or_default();
    let discontinuous = stamped && wanted_stamp && observed_model_sesno < end.target_sesno;
    TaskEndReceipt {
        model_watermark_advanced: wanted_stamp && !discontinuous && observed_model_sesno > previous,
        model_sesno: (stamped && wanted_stamp).then_some(observed_model_sesno),
        blocked_by_data: wanted_stamp && !stamped,
        model_watermark_discontinuous: discontinuous,
    }
}

async fn commit_task_end_via<F, Fut>(
    end: &TaskEnd,
    generator_fingerprint: &str,
    max_tail_bytes: usize,
    source_token: Option<&str>,
    enqueue_verification: bool,
    revision: Option<&str>,
    mut run: F,
) -> anyhow::Result<Option<(i32, i32)>>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = surrealdb::Result<surrealdb::Response>>,
{
    let sql = render_tail_with_outbox(
        end,
        generator_fingerprint,
        source_token,
        enqueue_verification,
        revision,
    );
    anyhow::ensure!(
        sql.len() <= max_tail_bytes,
        "任务收尾事务超出字节上限（dbnum={}）：{} > {}",
        end.dbnum,
        sql.len(),
        max_tail_bytes
    );
    #[derive(serde::Deserialize)]
    struct Touched {
        #[allow(dead_code)]
        id: surrealdb::sql::Thing,
        previous_model_sesno: Option<i32>,
        model_sesno: Option<i32>,
    }
    let dbnum = end.dbnum;
    retry_surreal_write_operation(&format!("commit task end of dbnum {dbnum}"), || {
        let attempt = run(sql.clone());
        async move {
            let mut response = match attempt.await {
                Ok(response) => response,
                Err(_) if enqueue_verification => return Ok(Err(anyhow::Error::new(VerificationCommitUnknown))),
                Err(error) => return Err(anyhow::Error::from(error)),
            };
            // Count statements before take_errors drains per-statement entries.
            let index = response.num_statements().saturating_sub(1);
            let mut errors = response.take_errors().into_iter().collect::<Vec<_>>();
            errors.sort_by_key(|(index, _)| *index);
            if enqueue_verification && outbox_rolled_back(&errors, index + 1, acknowledges_rebuild(end,revision)) {
                return Ok(Err(anyhow::Error::new(VerificationWriteRolledBack)));
            }
            if !errors.is_empty() {
                anyhow::bail!(
                    "任务收尾事务失败 dbnum={dbnum}: {}",
                    errors
                        .into_iter()
                        .map(|(index, error)| format!("statement {index}: {error}"))
                        .collect::<Vec<_>>()
                        .join("; ")
                );
            }
            let touched: Vec<Touched> = match response.take(index) {
                Ok(rows) => rows,
                Err(_) if enqueue_verification => return Ok(Err(anyhow::Error::new(VerificationCommitUnknown))),
                Err(error) => return Err(error).with_context(|| format!("decode task end watermark write of dbnum {dbnum}")),
            };
            Ok::<_, anyhow::Error>(Ok(touched.first().map(|row| (
                row.previous_model_sesno.unwrap_or(0), row.model_sesno.unwrap_or(0),
            ))))
        }
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::write_state::{WriteIntent, mark_writing_on};

    const TEST_GENERATOR: &str = "route-model-v1;catalogue-v1";
    const TEST_MAX_BYTES: usize = 2 * 1024 * 1024;

    fn render_tail(end: &TaskEnd) -> String {
        render_task_end_tail(end, TEST_GENERATOR, None)
    }

    async fn commit_tail(db: &Surreal<Any>, end: &TaskEnd) -> anyhow::Result<TaskEndReceipt> {
        commit_task_end_on(db, end, TEST_GENERATOR, TEST_MAX_BYTES, None).await
    }

    fn end() -> TaskEnd {
        TaskEnd {
            dbnum: 8000,
            target_sesno: 26,
            data: None,
            target_time: Some("2026-09-10T09:00:00+08:00".to_owned()),
            model: Some(TaskModelOutcome {
                whole_library: true,
                catalogue_observations: Default::default(),
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: RoomGenerationStamp::Untouched,
            }),
            model_base_sesno: Some(0),
        }
    }

    async fn database() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("task_end").use_db("tail").await.unwrap();
        db
    }

    #[tokio::test]
    async fn verification_and_rebuild_ack_require_a_committed_current_revision() {
        let db = database().await;
        let mut end = end();
        end.model_base_sesno = Some(0);
        db.query("CREATE dbnum_watermark:8000 SET applied_sesno=26, model_sesno=25;
                  CREATE model_rebuild_request:8000 SET status='pending', revision='r2', target_sesno=26, generator=$generator;")
            .bind(("generator", TEST_GENERATOR)).await.unwrap().check().unwrap();
        let mut job = VerificationOutbox {
            job_key: "job1".into(), site: "site".into(), task_id: "task".into(),
            dbnum: 8000, start_sesno: 0, end_sesno: 26, revision: 1,
            payload: "evidence".into(),
        };
        async fn status(db: &Surreal<Any>) -> String {
            db.query("SELECT VALUE status FROM ONLY model_rebuild_request:8000;")
                .await.unwrap().check().unwrap().take::<Option<String>>(0).unwrap().unwrap()
        }
        async fn tickets(db: &Surreal<Any>) -> Vec<String> {
            db.query("SELECT VALUE payload FROM rvm_increment_job;")
                .await.unwrap().check().unwrap().take(0).unwrap()
        }
        mark_writing_on(&db, 8000, 25, 26, WriteIntent::ApplyWindow).await.unwrap();
        // A failed watermark write must roll back both earlier effects.
        db.query("DEFINE FIELD state_revision ON dbnum_watermark TYPE int ASSERT $value < 1;")
            .await.unwrap().check().unwrap();
        assert!(commit_with_effects_on(&db, &end, TEST_GENERATOR, TEST_MAX_BYTES,
            None, Some(&job), Some("r2")).await.is_err());
        assert_eq!(status(&db).await, "pending");
        assert!(tickets(&db).await.is_empty());
        db.query("REMOVE FIELD state_revision ON dbnum_watermark;")
            .await.unwrap().check().unwrap();
        let mut narrow = end.clone();
        narrow.model.as_mut().unwrap().whole_library = false;
        commit_with_effects_on(&db, &narrow, TEST_GENERATOR, TEST_MAX_BYTES,
            None, None, Some("r2")).await.unwrap();
        assert_eq!(status(&db).await, "pending", "起点为零也须有整库覆盖证明");
        assert!(tickets(&db).await.is_empty());
        let mut fallback = end.clone();
        fallback.model = None;
        commit_with_effects_on(&db, &fallback, TEST_GENERATOR, TEST_MAX_BYTES,
            None, None, Some("r2")).await.unwrap();
        assert_eq!(status(&db).await, "pending");
        assert!(tickets(&db).await.is_empty());
        mark_writing_on(&db, 8000, 25, 26, WriteIntent::ApplyWindow).await.unwrap();
        commit_with_effects_on(&db, &end, TEST_GENERATOR, TEST_MAX_BYTES,
            None, None, Some("r1")).await.unwrap();
        assert_eq!(status(&db).await, "pending");
        for _ in 0..2 {
            let receipt = commit_with_effects_on(&db, &end, TEST_GENERATOR,
                TEST_MAX_BYTES, None, Some(&job), Some("r2")).await.unwrap();
            assert_eq!(receipt.model_sesno, Some(26));
            assert_eq!(status(&db).await, "completed");
            job.payload = "duplicate".into();
        }
        assert_eq!(tickets(&db).await, ["evidence"]);
    }

    #[tokio::test]
    async fn outbox_only_failure_requires_positive_rollback_and_preserves_the_model_retry() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("reject-ticket").await.unwrap();
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20;
            DEFINE FIELD payload ON rvm_increment_job TYPE string ASSERT $value != 'reject';")
            .await.unwrap().check().unwrap();
        mark_writing_on(&db, 8000, 20, 26, WriteIntent::ApplyWindow).await.unwrap();
        let mut end = end();
        end.model = Some(TaskModelOutcome { all_roots_ok:true, ..Default::default() });
        let job = VerificationOutbox {
            job_key:"reject".into(), site:"site".into(), task_id:"t".into(),
            dbnum:8000, start_sesno:20, end_sesno:26, revision:1, payload:"reject".into(),
        };
        let error=commit_with_verification_on(&db,&end,TEST_GENERATOR,TEST_MAX_BYTES,None,&job)
            .await.unwrap_err();
        assert!(error.is::<VerificationWriteRolledBack>(), "{error:#}");
        let status:Option<String>=db.query("SELECT VALUE status FROM ONLY dbnum_write_state:8000")
            .await.unwrap().check().unwrap().take(0).unwrap();
        assert_eq!(status.as_deref(),Some("writing"));
        let receipt=commit_task_end_on(&db,&end,TEST_GENERATOR,TEST_MAX_BYTES,None).await.unwrap();
        assert_eq!(receipt.model_sesno,Some(26));
        let error = commit_task_end_via(&end, TEST_GENERATOR, TEST_MAX_BYTES, None, true, None, |_| async {
            Err(surrealdb::Error::Db(surrealdb::error::Db::Thrown("transport".into())))
        }).await.unwrap_err();
        assert!(error.is::<VerificationCommitUnknown>());
        assert!(!error.is::<VerificationWriteRolledBack>());
    }

    #[tokio::test]
    async fn verification_follows_the_finished_marker_atomically_once() {
        let db = database().await;
        let end = end();
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=25;")
            .await
            .unwrap()
            .check()
            .unwrap();
        mark_writing_on(&db, 8000, 25, 26, WriteIntent::ApplyWindow)
            .await
            .unwrap();
        let mut job = VerificationOutbox {
            job_key: "v1".into(),
            site: "a".into(),
            task_id: "id' with quote".into(),
            dbnum: 8000,
            start_sesno: 25,
            end_sesno: 26,
            revision: 2,
            payload: "original".into(),
        };
        for _ in 0..2 {
            let receipt =
                commit_with_verification_on(&db, &end, TEST_GENERATOR, TEST_MAX_BYTES, None, &job)
                    .await
                    .unwrap();
            assert_eq!(receipt.model_sesno, Some(26));
            job.payload = "replaced".into();
        }
        let rows:Vec<String>=db.query("SELECT VALUE payload FROM rvm_increment_job WHERE marker != NONE AND marker = (SELECT VALUE finished_at FROM ONLY dbnum_write_state:8000) AND status='capturing';")
            .await.unwrap().check().unwrap().take(0).unwrap();
        assert_eq!(rows, ["original"]);
        job.job_key = "v2".into();
        db.query("DEFINE FIELD state_revision ON dbnum_watermark TYPE int ASSERT $value < 3;")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert!(
            commit_with_verification_on(&db, &end, TEST_GENERATOR, TEST_MAX_BYTES, None, &job)
                .await
                .is_err()
        );
        let missing: Vec<String> = db
            .query("SELECT VALUE payload FROM rvm_increment_job:v2;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(missing.is_empty());
    }

    #[derive(Debug, serde::Deserialize)]
    struct WatermarkRow {
        model_sesno: Option<i32>,
        model_sesno_time: Option<String>,
        state_revision: Option<u64>,
        model_dead_roots: Option<u32>,
        model_roots_observed_at: Option<i32>,
        model_generator: Option<String>,
    }

    async fn watermark(db: &Surreal<Any>, dbnum: u32) -> WatermarkRow {
        db.query(format!("SELECT * FROM ONLY {WATERMARK_TABLE}:{dbnum};"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Option<WatermarkRow>>(0)
            .unwrap()
            .expect("watermark row")
    }

    #[test]
    fn the_tail_is_one_transaction_and_stamps_the_model_watermark_under_the_data_gate() {
        let sql = render_tail(&end());
        assert_eq!(sql.matches("BEGIN TRANSACTION;").count(), 1, "{sql}");
        assert_eq!(sql.matches("COMMIT TRANSACTION;").count(), 1, "{sql}");
        assert!(
            sql.contains("model_sesno = math::max([model_sesno ?: 0, 26])"),
            "{sql}"
        );
        assert!(
            sql.contains("WHERE (applied_sesno ?: 0) >= 26"),
            "数据水位闸（M2）必须在：{sql}"
        );
        for retired in [
            "room_sesno",
            "room_settled_at",
            "room_input_version",
            "room_required_input",
            "room_result_version",
        ] {
            assert!(
                !sql.contains(retired),
                "收尾没有房间那一枚可盖（{retired}）：{sql}"
            );
        }
        assert!(
            !sql.contains("model_room_generation"),
            "说不了整库对齐的任务不碰 model_room_generation：{sql}"
        );
        assert!(
            !sql.contains("model_room_stray_generations"),
            "同一条纪律：说不了整库对齐的任务也不清「盖章之后按另一代写过根」那一格（F3 落库）：{sql}"
        );
        let model_time = sql
            .find("model_sesno_time = IF")
            .expect("model time clause");
        let model_value = sql
            .find("model_sesno = math::max")
            .expect("model value clause");
        assert!(model_time < model_value, "{sql}");
    }

    #[test]
    fn the_closing_tail_carries_exactly_one_finished_marker_before_the_watermark() {
        let sql = render_tail(&end());
        assert_eq!(
            sql.matches("status = 'finished'").count(),
            1,
            "收尾恰含一句 finished：{sql}"
        );
        assert!(
            sql.contains("UPDATE dbnum_write_state:8000 SET status = 'finished'"),
            "{sql}"
        );
        assert_eq!(sql.matches("BEGIN TRANSACTION;").count(), 1, "{sql}");
        let marker = sql
            .find("dbnum_write_state:8000")
            .expect("marker statement");
        let watermark = sql
            .find("UPDATE dbnum_watermark:8000")
            .expect("watermark statement");
        assert!(
            marker < watermark,
            "水位必须是事务最后一条（回执按下标取它）：{sql}"
        );
    }

    #[test]
    fn a_partial_task_still_closes_its_write_marker() {
        let mut end = end();
        end.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: false,
            dead_roots: 3,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        });
        let sql = render_tail(&end);
        assert!(sql.contains("status = 'finished'"), "{sql}");
        assert!(!sql.contains("model_sesno = math::max"), "{sql}");
    }

    #[test]
    fn the_tail_never_asks_the_database_what_the_task_already_knows() {
        let sql = render_tail(&end());
        for probe in [
            "FROM gen_root",
            "settled_floor",
            "model_publish_fragment",
            "FROM pe ",
        ] {
            assert!(!sql.contains(probe), "收尾不得回查 {probe}：{sql}");
        }
    }

    #[test]
    fn a_failed_model_leaves_the_model_watermark_alone_but_still_records_the_roots() {
        let mut end = end();
        end.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: false,
            dead_roots: 2,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Aligned("gen-not-stamped".to_owned()),
        });
        let sql = render_tail(&end);
        assert!(!sql.contains("model_sesno = math::max"), "{sql}");
        assert!(!sql.contains("model_sesno_time = IF"), "{sql}");
        assert!(
            !sql.contains("model_room_generation"),
            "模型没成，房间对齐代号也不盖：{sql}"
        );
        assert!(sql.contains("model_dead_roots = 2"), "{sql}");
        assert!(sql.contains("model_roots_observed_at = 26"), "{sql}");
        assert!(!sql.contains("WHERE (applied_sesno"), "{sql}");
        assert!(
            sql.contains("state_revision = (state_revision ?? 0) + 1"),
            "{sql}"
        );
    }

    #[test]
    fn a_tail_that_stamps_nothing_only_advances_the_revision_and_drops_the_data_gate() {
        let mut end = end();
        end.model = None;
        let sql = render_tail(&end);
        assert!(
            sql.contains("state_revision = (state_revision ?? 0) + 1"),
            "{sql}"
        );
        assert!(!sql.contains("WHERE (applied_sesno"), "{sql}");
    }

    #[test]
    fn the_tail_writes_no_ref0_statistics() {
        let mut initialization = end();
        initialization.data = Some(TaskDataOutcome::default());
        for end in [end(), initialization] {
            let sql = render_tail(&end);
            for retired in [
                "dbnum_info_table",
                "dbnum_stats_state",
                "ownership conflict",
            ] {
                assert!(
                    !sql.contains(retired),
                    "收尾不再写 Ref0 统计（{retired}）：{sql}"
                );
            }
        }
    }

    #[test]
    fn the_initialization_tail_writes_the_ingested_index_state_after_the_watermark() {
        let mut init_end = end();
        init_end.data = Some(TaskDataOutcome {
            confirmed_empty: false,
            tree_index: Some(IngestIndex {
                rows: 3,
                elements: 3,
                dangling: 1,
            }),
        });
        let sql = render_tail(&init_end);
        let applied = sql.find("applied_sesno = math::max(").expect("applied advance");
        let state = sql.find("UPSERT tree_idx_state:").expect("index state");
        let finished = sql.find("status = 'finished'").expect("marker closed");
        assert!(applied < state && state < finished, "{sql}");
        assert!(
            sql.contains("rows = 3") && sql.contains("dangling = 1"),
            "{sql}"
        );

        init_end.data = Some(TaskDataOutcome::default());
        assert!(!render_tail(&init_end).contains("tree_idx_state"));
    }

    #[test]
    fn single_quotes_in_the_target_time_cannot_escape_the_literal() {
        let mut end = end();
        end.target_time = Some("t'; THROW 'y".to_owned());
        let sql = render_tail(&end);
        assert!(sql.contains("THEN 't\\'; THROW \\'y'"), "{sql}");
    }

    #[tokio::test]
    async fn an_initialization_tail_lands_applied_model_and_finished_in_one_write() {
        let db = database().await;
        mark_writing_on(&db, 8000, 0, 26, WriteIntent::Initialize)
            .await
            .unwrap();

        let mut init_end = end();
        init_end.data = Some(TaskDataOutcome {
            confirmed_empty: false,
            tree_index: None,
        });
        let sql = render_tail(&init_end);
        let applied = sql
            .find("applied_sesno = math::max([applied_sesno?:0, 26])")
            .expect("applied advance");
        let empty = sql
            .find("confirmed_empty_baseline_sesno = NONE")
            .expect("empty credential cleared");
        let finished = sql.find("status = 'finished'").expect("marker closed");
        let model = sql
            .find("model_sesno = math::max([model_sesno ?: 0, 26])")
            .expect("model stamp");
        assert!(
            applied < empty && empty < finished && finished < model,
            "顺序：applied → 空基线凭据 → 写入标记 → 模型水位: {sql}"
        );

        let receipt = commit_tail(&db, &init_end).await.unwrap();
        assert_eq!(receipt.model_sesno, Some(26), "数据闸在同一笔里成立");
        assert!(!receipt.blocked_by_data);

        #[derive(Debug, serde::Deserialize)]
        struct Row {
            applied_sesno: Option<i32>,
            model_sesno: Option<i32>,
            confirmed_empty_baseline_sesno: Option<i32>,
        }
        let row: Option<Row> = db
            .query(format!("SELECT * FROM ONLY {WATERMARK_TABLE}:8000;"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        let row = row.expect("watermark row created by the tail");
        assert_eq!(row.applied_sesno, Some(26));
        assert_eq!(row.model_sesno, Some(26));
        assert_eq!(row.confirmed_empty_baseline_sesno, None);
        let status: Option<String> = db
            .query("SELECT VALUE status FROM ONLY dbnum_write_state:8000;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(status.as_deref(), Some("finished"));

        let mut empty_end = TaskEnd {
            dbnum: 8001,
            ..end()
        };
        empty_end.model = None;
        empty_end.data = Some(TaskDataOutcome {
            confirmed_empty: true,
            tree_index: None,
        });
        commit_tail(&db, &empty_end).await.unwrap();
        let row: Option<Row> = db
            .query(format!("SELECT * FROM ONLY {WATERMARK_TABLE}:8001;"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        let row = row.expect("watermark row");
        assert_eq!(row.applied_sesno, Some(26));
        assert_eq!(row.confirmed_empty_baseline_sesno, Some(26));
        assert_eq!(row.model_sesno, None, "没跑模型就不盖模型水位");
    }

    #[tokio::test]
    async fn catalogue_observations_are_conservative_and_cleared_only_by_coverage() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000,applied_sesno=26,model_sesno=25,model_catalogue_sessions=[{dbnum:7001,session:5}];").await.unwrap().check().unwrap();
        let mut job = end();
        job.model_base_sesno = Some(25);
        async fn seen(db: &Surreal<Any>) -> BTreeMap<u32, u32> {
            let rows: Vec<crate::dbnum_state::CatalogueStampRow> = db
                .query("SELECT VALUE model_catalogue_observations FROM ONLY dbnum_watermark:8000;")
                .await
                .unwrap()
                .check()
                .unwrap()
                .take(0)
                .unwrap();
            rows.into_iter().map(|s| (s.dbnum, s.session)).collect()
        }
        for session in [12, 14, 11] {
            job.model.as_mut().unwrap().catalogue_observations =
                BTreeMap::from([(7000, session), (7001, 9)]);
            commit_tail(&db, &job).await.unwrap();
            assert_eq!(seen(&db).await, BTreeMap::from([(7000, session.min(12))]));
        }
        job.model.as_mut().unwrap().catalogue_observations.clear();
        job.model.as_mut().unwrap().catalogue_sessions = Some(BTreeMap::from([(7000, 10)]));
        commit_tail(&db, &job).await.unwrap();
        assert_eq!(seen(&db).await, BTreeMap::from([(7000, 11)]));
        // 同一次提交中较旧的落款和已被该落款覆盖的观察都不能丢掉较新的待核对项。
        job.model.as_mut().unwrap().catalogue_observations =
            BTreeMap::from([(7000, 9), (7002, 18)]);
        commit_tail(&db, &job).await.unwrap();
        assert_eq!(seen(&db).await, BTreeMap::from([(7000, 11), (7002, 18)]));
        job.model.as_mut().unwrap().catalogue_observations.clear();
        job.model.as_mut().unwrap().catalogue_sessions =
            Some(BTreeMap::from([(7000, 13), (7002, 18)]));
        job.model_base_sesno = Some(30);
        commit_tail(&db, &job).await.unwrap();
        assert_eq!(seen(&db).await, BTreeMap::from([(7000, 11), (7002, 18)]));
        job.model_base_sesno = Some(26);
        commit_tail(&db, &job).await.unwrap();
        assert!(seen(&db).await.is_empty());
    }

    #[tokio::test]
    async fn catalogue_stamps_merge_into_the_watermark_row_only_when_the_model_stamps() {
        let db = database().await;
        db.query(
            "CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20, \
             model_catalogue_sessions=[{ dbnum: 7000, session: 11 }, { dbnum: 5052, session: 180 }];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        #[derive(Debug, serde::Deserialize, PartialEq, Eq, PartialOrd, Ord)]
        struct Stamp {
            dbnum: u32,
            session: u32,
        }
        async fn stamps_of(db: &Surreal<Any>, dbnum: u32) -> Vec<Stamp> {
            let mut rows: Vec<Stamp> = db
                .query(format!(
                    "SELECT VALUE model_catalogue_sessions ?? [] FROM ONLY dbnum_watermark:{dbnum};"
                ))
                .await
                .unwrap()
                .check()
                .unwrap()
                .take::<Vec<Stamp>>(0)
                .unwrap();
            rows.sort();
            rows
        }
        async fn stamps(db: &Surreal<Any>) -> Vec<Stamp> {
            stamps_of(db, 8000).await
        }

        let mut stamped = end();
        stamped.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: Some(BTreeMap::from([(7000, 12)])),
            room_generation: RoomGenerationStamp::Untouched,
        });
        let sql = render_tail(&stamped);
        assert!(
            sql.contains("$stamp.dbnum NOT IN [7000]")
                && sql.contains("{ dbnum: 7000, session: 12 }"),
            "{sql}"
        );
        commit_tail(&db, &stamped).await.unwrap();
        assert_eq!(
            stamps(&db).await,
            vec![
                Stamp {
                    dbnum: 5052,
                    session: 180
                },
                Stamp {
                    dbnum: 7000,
                    session: 12
                },
            ]
        );

        commit_tail(&db, &end()).await.unwrap();
        assert_eq!(stamps(&db).await.len(), 2);
        assert_eq!(stamps(&db).await[1].session, 12);

        db.query("UPDATE dbnum_watermark:8000 SET model_sesno = 20;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut failed = stamped.clone();
        failed.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: false,
            dead_roots: 1,
            catalogue_sessions: Some(BTreeMap::from([(7000, 13), (9000, 1)])),
            room_generation: RoomGenerationStamp::Untouched,
        });
        let sql = render_tail(&failed);
        assert!(!sql.contains("model_catalogue_sessions"), "{sql}");
        commit_tail(&db, &failed).await.unwrap();
        assert_eq!(stamps(&db).await[1].session, 12);

        let mut more = stamped.clone();
        more.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: Some(BTreeMap::from([(9000, 1)])),
            room_generation: RoomGenerationStamp::Untouched,
        });
        commit_tail(&db, &more).await.unwrap();
        assert_eq!(
            stamps(&db).await,
            vec![
                Stamp {
                    dbnum: 5052,
                    session: 180
                },
                Stamp {
                    dbnum: 7000,
                    session: 12
                },
                Stamp {
                    dbnum: 9000,
                    session: 1
                },
            ]
        );

        db.query("CREATE dbnum_watermark:8001 SET dbnum=8001, applied_sesno=26, model_sesno=20;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let fresh = TaskEnd {
            dbnum: 8001,
            ..stamped.clone()
        };
        commit_tail(&db, &fresh).await.unwrap();
        assert_eq!(
            stamps_of(&db, 8001).await,
            vec![Stamp {
                dbnum: 7000,
                session: 12
            }]
        );
    }

    #[tokio::test]
    async fn the_room_generation_stamp_follows_the_model_watermark() {
        let db = database().await;
        db.query(
            "CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20, \
             model_room_stray_generations=['g2'];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        async fn stamp(db: &Surreal<Any>) -> Option<String> {
            db.query("SELECT VALUE model_room_generation FROM ONLY dbnum_watermark:8000;")
                .await
                .unwrap()
                .check()
                .unwrap()
                .take::<Option<String>>(0)
                .unwrap()
        }
        async fn stray(db: &Surreal<Any>) -> Vec<String> {
            db.query(
                "SELECT VALUE model_room_stray_generations ?? [] FROM ONLY dbnum_watermark:8000;",
            )
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Vec<String>>(0)
            .unwrap()
        }

        commit_tail(&db, &end()).await.unwrap();
        assert_eq!(stamp(&db).await, None);
        assert_eq!(stray(&db).await, vec!["g2".to_string()]);

        let mut aligned = end();
        aligned.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Aligned("efd4'ebe1".to_owned()),
        });
        let sql = render_tail(&aligned);
        assert!(
            sql.contains("model_room_generation = 'efd4\\'ebe1'"),
            "代号按字符串转义写入：{sql}"
        );
        assert!(
            sql.contains("model_room_stray_generations = []"),
            "盖章一并清掉「盖章之后按另一代写过根」那一格：{sql}"
        );
        commit_tail(&db, &aligned).await.unwrap();
        assert_eq!(stamp(&db).await.as_deref(), Some("efd4'ebe1"));
        assert!(
            stray(&db).await.is_empty(),
            "盖到这一代 = 此前记的另几代都被覆盖"
        );

        commit_tail(&db, &end()).await.unwrap();
        assert_eq!(stamp(&db).await.as_deref(), Some("efd4'ebe1"));

        let mut failed = aligned.clone();
        failed.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: false,
            dead_roots: 1,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Aligned("newer".to_owned()),
        });
        commit_tail(&db, &failed).await.unwrap();
        assert_eq!(stamp(&db).await.as_deref(), Some("efd4'ebe1"));

        let mut cleared = aligned.clone();
        cleared.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Cleared,
        });
        assert!(
            render_tail(&cleared).contains("model_room_generation = NONE")
                && render_tail(&cleared).contains("model_room_stray_generations = []"),
            "{}",
            render_tail(&cleared)
        );
        commit_tail(&db, &cleared).await.unwrap();
        assert_eq!(stamp(&db).await, None);
        assert!(stray(&db).await.is_empty());
    }

    #[tokio::test]
    async fn the_tail_retries_past_a_conflict_with_the_flush_epilogue_on_the_same_row() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let db = database().await;
        db.query(
            "CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20, \
             model_room_generation='g0', model_room_stray_generations=['g2'];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let mut aligned = end();
        aligned.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Aligned("g1".to_owned()),
        });
        let attempts = AtomicUsize::new(0);
        let stamped = commit_task_end_via(
            &aligned,
            TEST_GENERATOR,
            TEST_MAX_BYTES,
            None,
            false,
            None,
            |sql| {
                let attempt = attempts.fetch_add(1, SeqCst);
                let db = db.clone();
                async move {
                    if attempt == 0 {
                        db.query(
                            "UPDATE dbnum_watermark:8000 SET model_room_stray_generations = \
                         array::union(model_room_stray_generations ?? [], ['g3']);",
                        )
                        .await
                        .unwrap()
                        .check()
                        .unwrap();
                        return Err(surrealdb::Error::Db(surrealdb::error::Db::TxRetryable));
                    }
                    db.query(sql).await
                }
            },
        )
        .await
        .expect("the tail must retry past the conflict instead of failing the task");
        assert_eq!(
            stamped,
            Some((20, 26)),
            "重发那一笔碰到了水位行并读回盖上的水位"
        );
        assert_eq!(attempts.load(SeqCst), 2, "输一次、重发一次");

        #[derive(Debug, serde::Deserialize)]
        struct Row {
            model_sesno: Option<i32>,
            model_room_generation: Option<String>,
            model_room_stray_generations: Option<Vec<String>>,
        }
        let row = db
            .query("SELECT * FROM ONLY dbnum_watermark:8000;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Option<Row>>(0)
            .unwrap()
            .expect("watermark row");
        assert_eq!(row.model_sesno, Some(26));
        assert_eq!(row.model_room_generation.as_deref(), Some("g1"));
        assert_eq!(
            row.model_room_stray_generations.unwrap_or_default(),
            Vec::<String>::new(),
            "重发在竞争者之后落：`Aligned` 把格清空，竞争者的 g2 / g3 都被盖掉"
        );
        let attempts = AtomicUsize::new(0);
        let error = commit_task_end_via(
            &aligned,
            TEST_GENERATOR,
            TEST_MAX_BYTES,
            None,
            false,
            None,
            |_sql| {
                attempts.fetch_add(1, SeqCst);
                async {
                    Err(surrealdb::Error::Db(surrealdb::error::Db::Thrown(
                        "specific-tail-cause".to_owned(),
                    )))
                }
            },
        )
        .await
        .expect_err("a non-conflict error is not retried");
        assert_eq!(attempts.load(SeqCst), 1);
        assert!(error.to_string().contains("specific-tail-cause"), "{error}");

        let source = include_str!("task_end.rs").replace("\r\n", "\n");
        let production = source
            .split_once("pub async fn commit_with_effects_on(")
            .expect("commit_with_effects_on")
            .1
            .split_once("\n}\n")
            .expect("commit_with_effects_on end")
            .0;
        assert!(
            production.contains("commit_task_end_via(")
                && production.contains("let query = db.query(sql);") && production.contains("None => query.await"),
            "{production}"
        );
        let via = source
            .split_once("async fn commit_task_end_via<")
            .expect("commit_task_end_via")
            .1
            .split_once("\n}\n")
            .expect("commit_task_end_via end")
            .0;
        assert!(
            via.contains("retry_surreal_write_operation(")
                && via.contains("let attempt = run(sql.clone());"),
            "收尾那一笔要包进冲突重试、每次尝试重发同一段 SQL: {via}"
        );
    }

    #[tokio::test]
    async fn a_whole_task_tail_lands_three_facts_in_one_write() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, state_revision=4;")
            .await
            .unwrap()
            .check()
            .unwrap();
        mark_writing_on(&db, 8000, 0, 26, WriteIntent::Initialize)
            .await
            .unwrap();

        let receipt = commit_tail(&db, &end()).await.unwrap();
        assert_eq!(
            receipt,
            TaskEndReceipt {
                model_watermark_advanced: true,
                model_sesno: Some(26),
                blocked_by_data: false,
                model_watermark_discontinuous: false,
            }
        );

        let row = watermark(&db, 8000).await;
        assert_eq!(row.model_sesno, Some(26));
        assert_eq!(
            row.model_sesno_time.as_deref(),
            Some("2026-09-10T09:00:00+08:00")
        );
        assert_eq!(row.state_revision, Some(5));

        let status: Option<String> = db
            .query("SELECT VALUE status FROM ONLY dbnum_write_state:8000;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(status.as_deref(), Some("finished"), "写入标记与水位同一笔关上");
    }

    #[test]
    fn a_task_whose_model_base_overruns_the_watermark_gets_every_stamp_gated() {
        let mut overrun = end();
        overrun.model_base_sesno = Some(30);
        let sql = render_tail(&overrun);
        let gate = "30 <= (model_sesno ?: 0)";
        assert!(
            sql.contains(&format!(
                "model_sesno = IF {gate} THEN math::max([model_sesno ?: 0, 26]) ELSE model_sesno END"
            )),
            "{sql}"
        );
        assert!(
            sql.contains(&format!("model_sesno_time = IF {gate} THEN IF 26 >=")),
            "{sql}"
        );
        assert!(
            sql.contains(&format!("model_settled_at = IF {gate} THEN time::now()")),
            "{sql}"
        );
        assert!(!sql.contains("model_generator ="), "{sql}");
        assert!(sql.contains("WHERE (applied_sesno ?: 0) >= 26"), "{sql}");
        assert!(sql.contains("model_dead_roots = 0"), "{sql}");
        assert!(sql.contains("model_roots_observed_at = 26"), "{sql}");
        assert!(sql.contains("RETURN id, model_sesno"), "{sql}");

        for base in [None, Some(0)] {
            let mut end = end();
            end.model_base_sesno = base;
            let sql = render_tail(&end);
            assert!(
                sql.contains("model_sesno = math::max([model_sesno ?: 0, 26])"),
                "base={base:?}: {sql}"
            );
            assert!(!sql.contains("IF 0 <="), "base={base:?}: {sql}");
        }
    }

    #[tokio::test]
    async fn a_narrow_window_cannot_certify_unvisited_roots_for_a_new_generator() {
        let db = database().await;
        for previous in [None, Some("prior"), Some(TEST_GENERATOR)] {
            db.query("UPSERT dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20, model_generator=$previous;")
                .bind(("previous", previous)).await.unwrap().check().unwrap();
            let mut task = end();
            task.model_base_sesno = Some(20);
            commit_tail(&db, &task).await.unwrap();
            let row = watermark(&db, 8000).await;
            assert_eq!(row.model_sesno, Some(26));
            assert_eq!(row.model_generator.as_deref(), previous);
            task.model_base_sesno = Some(0);
            task.model.as_mut().unwrap().all_roots_ok = false;
            commit_tail(&db, &task).await.unwrap();
            assert_eq!(watermark(&db, 8000).await.model_generator.as_deref(), previous);
            task.model.as_mut().unwrap().all_roots_ok = true;
            commit_tail(&db, &task).await.unwrap();
            assert_eq!(watermark(&db, 8000).await.model_generator.as_deref(), Some(TEST_GENERATOR));
        }
    }

    #[tokio::test]
    async fn the_continuity_gate_refuses_a_skip_stamp_but_lets_contiguous_ones_through() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut skipping = end();
        skipping.model_base_sesno = Some(30);
        let receipt = commit_tail(&db, &skipping).await.unwrap();
        assert!(receipt.model_watermark_discontinuous, "{receipt:?}");
        assert_eq!(receipt.model_sesno, Some(20), "回执带读到的现值");
        let row = watermark(&db, 8000).await;
        assert_eq!(row.model_sesno, Some(20), "水位原地");
        assert_eq!(row.model_generator, None, "落款随水位一起没盖");
        assert_eq!(row.model_roots_observed_at, Some(26), "观测照常落");
        let mut contiguous = end();
        contiguous.model_base_sesno = Some(20);
        let receipt = commit_tail(&db, &contiguous).await.unwrap();
        assert!(!receipt.model_watermark_discontinuous, "{receipt:?}");
        assert_eq!(receipt.model_sesno, Some(26));
        assert_eq!(watermark(&db, 8000).await.model_sesno, Some(26));

        db.query("CREATE dbnum_watermark:8001 SET dbnum=8001, applied_sesno=26;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut zero_based = TaskEnd {
            dbnum: 8001,
            model_base_sesno: Some(0),
            ..end()
        };
        let receipt = commit_tail(&db, &zero_based).await.unwrap();
        assert_eq!(receipt.model_sesno, Some(26));
        assert_eq!(watermark(&db, 8001).await.model_sesno, Some(26));

        db.query("UPDATE dbnum_watermark:8001 SET model_sesno = 10;")
            .await
            .unwrap()
            .check()
            .unwrap();
        zero_based.model_base_sesno = Some(15);
        let receipt = commit_tail(&db, &zero_based).await.unwrap();
        assert!(receipt.model_watermark_discontinuous, "{receipt:?}");
        assert_eq!(watermark(&db, 8001).await.model_sesno, Some(10));
        zero_based.model_base_sesno = Some(10);
        let receipt = commit_tail(&db, &zero_based).await.unwrap();
        assert!(!receipt.model_watermark_discontinuous, "{receipt:?}");
        assert_eq!(watermark(&db, 8001).await.model_sesno, Some(26));
    }

    #[tokio::test]
    async fn zero_base_without_full_enumeration_preserves_generator_debt() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET applied_sesno=26, model_sesno=0, model_generator='old';")
            .await.unwrap().check().unwrap();
        let mut job = end();
        job.model.as_mut().unwrap().whole_library = false;
        let receipt = commit_tail(&db, &job).await.unwrap();
        assert!(receipt.model_watermark_advanced);
        assert_eq!(
            watermark(&db, 8000).await.model_generator.as_deref(),
            Some("old")
        );
    }

    #[tokio::test]
    async fn narrow_work_does_not_erase_generator_debt() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=25,model_generator='old';").await.unwrap().check().unwrap();
        let mut narrow = end();
        narrow.model_base_sesno = Some(25);
        assert!(
            commit_tail(&db, &narrow)
                .await
                .unwrap()
                .model_watermark_advanced
        );
        assert_eq!(
            watermark(&db, 8000).await.model_generator.as_deref(),
            Some("old")
        );
        assert!(
            !commit_tail(&db, &end())
                .await
                .unwrap()
                .model_watermark_advanced
        );
        assert_eq!(
            watermark(&db, 8000).await.model_generator.as_deref(),
            Some(TEST_GENERATOR)
        );
    }

    #[test]
    fn the_model_stamp_carries_the_generator_fingerprint() {
        let sql = render_tail(&end());
        assert!(
            sql.contains(&format!("model_generator = '{TEST_GENERATOR}'")),
            "{sql}"
        );
        let stamp = sql.find("model_sesno = math::max").expect("model stamp");
        let generator = sql.find("model_generator = '").expect("generator stamp");
        assert!(
            stamp < generator,
            "落款跟在水位之后、同一句 UPDATE 里: {sql}"
        );
        let mut failed = end();
        failed.model.as_mut().expect("model outcome").all_roots_ok = false;
        let sql = render_tail(&failed);
        assert!(!sql.contains("model_generator"), "模型没成不盖落款: {sql}");
    }

    #[tokio::test]
    async fn model_sesno_and_finished_land_in_one_state_revision() {
        let db = database().await;
        mark_writing_on(&db, 8000, 25, 26, WriteIntent::ApplyWindow)
            .await
            .unwrap();
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=25, state_revision=7;")
            .await
            .unwrap()
            .check()
            .unwrap();

        let receipt = commit_tail(&db, &end()).await.unwrap();
        assert_eq!(receipt.model_sesno, Some(26));

        let row = watermark(&db, 8000).await;
        assert!(receipt.model_watermark_advanced);
        let same = commit_tail(&db, &end()).await.unwrap();
        assert!(!same.model_watermark_advanced);
        assert_eq!(row.model_sesno, Some(26), "模型水位盖上");
        assert_eq!(row.state_revision, Some(8), "一个任务只前进一格 state_revision");
        let status: Option<String> = db
            .query("SELECT VALUE status FROM ONLY dbnum_write_state:8000;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(status.as_deref(), Some("finished"), "写入标记同一笔收");
    }

    #[tokio::test]
    async fn the_data_gate_holds_back_the_model_watermark() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=12, model_sesno=12;")
            .await
            .unwrap()
            .check()
            .unwrap();

        let receipt = commit_tail(&db, &end()).await.unwrap();
        assert!(receipt.blocked_by_data);
        assert_eq!(receipt.model_sesno, None);

        let row = watermark(&db, 8000).await;
        assert_eq!(row.model_sesno, Some(12), "水位一格都没动");
        assert_eq!(row.state_revision, None);
    }

    #[tokio::test]
    async fn a_failed_model_leaves_the_watermark_behind_but_records_the_roots() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut end = end();
        end.model = Some(TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: false,
            dead_roots: 1,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        });
        let receipt = commit_tail(&db, &end).await.unwrap();
        assert_eq!(
            receipt,
            TaskEndReceipt {
                model_watermark_advanced: false,
                model_sesno: None,
                blocked_by_data: false,
                model_watermark_discontinuous: false,
            }
        );

        let row = watermark(&db, 8000).await;
        assert_eq!(row.model_sesno, Some(20), "模型没成，水位原地");
        assert_eq!(row.model_dead_roots, Some(1), "观测照记");
        assert_eq!(row.model_roots_observed_at, Some(26));
        assert_eq!(row.state_revision, Some(1));
    }

    #[tokio::test]
    async fn a_model_only_tail_is_the_marker_and_the_watermark_and_still_stamps() {
        let db = database().await;
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=20;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let end = end();
        let sql = render_tail(&end);
        let statements = sql
            .match_indices(';')
            .filter(|(i, _)| {
                sql[i + 1..]
                    .chars()
                    .next()
                    .is_none_or(|c| c == '\n' || c == '\r')
            })
            .count();
        assert_eq!(
            statements, 4,
            "BEGIN / write_state / UPDATE / COMMIT 四句：{sql}"
        );
        assert!(
            !sql.contains("storage_version"),
            "task end 不再写数据库架构版本：{sql}"
        );

        let receipt = commit_tail(&db, &end).await.unwrap();
        assert_eq!(
            receipt,
            TaskEndReceipt {
                model_watermark_advanced: true,
                model_sesno: Some(26),
                blocked_by_data: false,
                model_watermark_discontinuous: false,
            }
        );
        let row = watermark(&db, 8000).await;
        assert_eq!(row.model_sesno, Some(26));
    }
}
