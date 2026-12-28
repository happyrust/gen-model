//! Committed-window verification. Only the capture stage may read current rows.
//! TTY and isolated diagnosis consume immutable evidence, never the live overlay.
mod capture;
mod compare;
mod diagnose;
mod geometry;
mod native;
mod session;
mod store;
mod tty;
mod types;
mod worker;

pub use diagnose::diagnose_in_child;
pub use store::{DetailFilter, Filter, Service};
pub use tty::login_only;
pub use types::Policy;
pub(crate) use types::Scope;

use crate::runtime_exec::{
    batch_types::{BatchStatus, UnitGenStatus},
    batch_worker::DataBatchTaskResult,
    task_context::TaskEnv,
};
use aios_e3d_record::frozen_source::FrozenSource;
use aios_increment::{BatchIntent, FrozenBatch, task_end::VerificationOutbox};
use anyhow::Context;
use futures::FutureExt;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use surrealdb::{Surreal, engine::any::Any};
use types::*;

type Db = Surreal<Any>;

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
fn test_ticket() -> Ticket {
    let site = Service::new("Fixture", "ALL", "test");
    Ticket {
        key: digest("fixture"),
        site: site.site,
        project: site.project,
        mdb: site.mdb,
        task_id: "increment".into(),
        dbnum: 8000,
        start: 725,
        end: 727,
        sessions: vec![726, 727],
        base: 725,
        source_token: String::new(),
        session_seal: None,
        dependencies: Map::new(),
        generator: crate::model::generator_identity::generator_fingerprint().into(),
        rules: RULES.into(),
        policy: Policy {
            enabled: true,
            dbnums: [8000].into(),
            revision: 1,
            ..Default::default()
        },
        scope: Scope::default(),
        model_only: false,
        changed_count: 1,
    }
}

pub(crate) struct Frozen {
    site: Service,
    policy: Policy,
    dependencies: Map<String>,
    scope: Scope,
}

pub(crate) async fn freeze(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    warnings: &mut Vec<String>,
) -> Option<Frozen> {
    if !env.store_mode.is_durable()
        || !job.db_type.eq_ignore_ascii_case("DESI")
        || !matches!(
            job.intent,
            BatchIntent::ApplyWindow | BatchIntent::ModelOnly
        )
    {
        return None;
    }
    let site = Service::of(env.db_option);
    let policy = match site.policy_on(env.db).await {
        Ok(p) if p.admits(job.dbnum) => p,
        Ok(_) => return None,
        Err(_) => {
            warnings.push("RVM 校核开关暂时不可读，无法确认本批是否需要验证".into());
            return None;
        }
    };
    let mut scope = Scope::default();
    if env.data_face.is_read_through() {
        scope
            .problems
            .insert("当前数据面按需读取，不能证明所有属性已持久化".into());
    }
    let dbnum = job.dbnum;
    let started = std::time::Instant::now();
    let dependencies = match tokio::task::spawn_blocking(move || capture::dependencies(dbnum)).await
    {
        Ok(Ok(pins)) => pins,
        _ => {
            scope
                .problems
                .insert("未能冻结 MDB 成员和目录、字典版本".into());
            Map::new()
        }
    };
    println!(
        "[RVM] dbnum={dbnum} dependencies={} freeze_ms={}",
        dependencies.len(),
        started.elapsed().as_millis()
    );
    Some(Frozen {
        site,
        policy,
        scope,
        dependencies,
    })
}

impl Frozen {
    pub(crate) fn include(&mut self, mut planned: Scope) {
        planned.problems.append(&mut self.scope.problems);
        self.scope = planned;
    }

    pub(crate) fn outbox(
        mut self,
        job: &FrozenBatch,
        source: Option<&FrozenSource>,
        end: Option<i32>,
        result: &DataBatchTaskResult,
    ) -> Option<VerificationOutbox> {
        let end = end?;
        let batch = result
            .batch
            .as_ref()
            .filter(|b| b.status == BatchStatus::Applied);
        let model_only = job.intent == BatchIntent::ModelOnly || result.batch.is_none();
        if (!model_only && batch.is_none())
            || (model_only
                && (result.model_phase == crate::runtime_exec::batch_worker::ModelPhase::Skipped
                    || (result.units.is_empty()
                        && job.regen_roots.is_empty()
                        && self.scope.roots.is_empty()
                        && self.scope.targets.is_empty())))
        {
            return None;
        }
        // Batch receipts store the first *included* session. The comparison
        // needs the immediately preceding retained session, even after MERGE.
        let start = if let Some(b) = batch {
            let first = b.start_sesno;
            let previous = source
                .and_then(|s| s.session_chain().ok())
                .and_then(|chain| {
                    chain
                        .into_iter()
                        .map(|stamp| stamp.sesno as i32)
                        .filter(|n| *n < first)
                        .max()
                });
            previous.unwrap_or_else(|| first.saturating_sub(1))
        } else {
            job.model_start_sesno.unwrap_or(end)
        };
        let base = batch
            .and_then(|b| b.model_base_sesno)
            .or(job.model_start_sesno)
            .unwrap_or(start);
        let mut add_root = |raw: &str| {
            if let Some(r) = parse_ref(raw) {
                self.scope.roots.insert(id_of(r));
            } else {
                self.scope.problems.insert("根清单有无效 RefNo".into());
            }
        };
        for root in &job.regen_roots {
            add_root(&root.refno);
        }
        for unit in &result.units {
            add_root(&unit.root_refno);
        }
        for unit in &result.units {
            if unit.status == UnitGenStatus::Failed {
                self.scope
                    .problems
                    .insert(format!("根 {} 没有成功落库回执", unit.root_refno));
            }
        }
        for s in [start, base] {
            if s > 0 && s < end {
                self.scope.windows.insert((s as u32, end as u32));
            }
        }
        if !model_only && self.scope.windows.is_empty() {
            self.scope
                .problems
                .insert("数据增量缺少可核实的前后会话".into());
        }
        let pinned = source
            .and_then(|s| s.reopen_verified_at(end as u32).ok())
            .filter(|s| s.dbnum() == job.dbnum as i32);
        let source_token = pinned
            .as_ref()
            .and_then(|s| s.commit_token_json().ok())
            .unwrap_or_default();
        let identity = pinned.as_ref().map(FrozenSource::identity_digest);
        if source_token.is_empty() {
            self.scope.problems.insert("无有效的增量源版本凭据".into());
        }
        let key = digest(
            json!([
                &self.site.site,
                job.task_id,
                job.dbnum,
                job.epoch_id,
                start,
                end,
                base,
                identity
            ])
            .to_string(),
        );
        let ticket = Ticket {
            key: key.clone(),
            site: self.site.site.clone(),
            project: self.site.project,
            mdb: self.site.mdb,
            task_id: job.task_id.clone(),
            dbnum: job.dbnum,
            start,
            end,
            base,
            source_token,
            session_seal: pinned
                .as_ref()
                .and_then(|s| session::SessionSeal::capture(s).ok()),
            dependencies: self.dependencies,
            sessions: batch
                .map(|b| {
                    b.merged_sesnos
                        .iter()
                        .copied()
                        .filter(|s| *s <= end as u32)
                        .collect()
                })
                .unwrap_or_default(),
            generator: crate::model::generator_identity::generator_fingerprint().into(),
            policy: self.policy,
            rules: RULES.into(),
            scope: self.scope,
            model_only,
            changed_count: batch.map_or(0, |b| b.changed_elements),
        };
        // Large frozen manifests are written before the tiny transactional pointer.
        let payload = store::encode_ticket(ticket);
        Some(VerificationOutbox {
            job_key: key,
            site: self.site.site,
            task_id: job.task_id.clone(),
            dbnum: job.dbnum,
            start_sesno: start,
            end_sesno: end,
            revision: payload.0,
            payload: payload.1,
        })
    }
}

/// Transfer the guard without a gap. The task can return immediately and a
/// subsequent writer to this dbnum cannot overtake evidence capture.
pub(crate) fn capture_committed(
    db: Db,
    job: VerificationOutbox,
    guard: tokio::sync::OwnedMutexGuard<()>,
) {
    let started = std::time::Instant::now();
    tokio::spawn(async move {
        let future = async {
            let persisted = store::get_job(&db, &job.site, &job.job_key)
                .await?
                .context("任务未持久化")?;
            if persisted.status != "capturing" {
                return Ok(());
            }
            let t = store::ticket(&job.job_key, &persisted.payload)?;
            anyhow::ensure!(
                t.site == job.site && t.dbnum == job.dbnum && t.end == job.end_sesno,
                "任务归属不一致"
            );
            capture::persist(&db, &t).await
        };
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            std::panic::AssertUnwindSafe(future).catch_unwind(),
        )
        .await;
        drop(guard);
        println!(
            "[RVM] dbnum={} capture_lock_ms={}",
            job.dbnum,
            started.elapsed().as_millis()
        );
        if !matches!(result, Ok(Ok(Ok(())))) {
            log::warn!(
                "RVM 校核 dbnum={} 首次取证未完成，将校验提交标记后补采",
                job.dbnum
            );
            let _=db.query("UPDATE type::thing('rvm_increment_job',$key) SET note='首次取证未完成，等待同版补采'
                WHERE status='capturing' AND attempt=1;").bind(("key",job.job_key)).await;
        }
        worker::wake();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn truncated_window_uses_its_commit_and_keeps_planned_removals() {
        use crate::model_domain::model_update_plan::{ModelWorkAction, ModelWorkItem};
        let job = FrozenBatch {
            task_id: "fixture".into(),
            project: "Fixture".into(),
            dbnum: 8000,
            db_type: "DESI".into(),
            phase: aios_increment::DataPhase::Design,
            epoch_id: 1,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: Some(724),
            path: PathBuf::new(),
            file_name: String::new(),
            start_sesno: 725,
            end_sesno: 731,
            previous_observed_sesno: 725,
            frozen_source_token: None,
            reinit_cause: None,
            regen_roots: vec![],
            catalogue_stamps: Default::default(),
        };
        let mut result =
            crate::runtime_exec::batch_worker::failed_window_result(&job, &mut vec![], "test");
        let frozen = || Frozen {
            site: Service::new("Fixture", "ALL", "test"),
            policy: test_ticket().policy,
            dependencies: Default::default(),
            scope: Default::default(),
        };
        assert!(frozen().outbox(&job, None, Some(727), &result).is_none());
        let b = result.batch.as_mut().unwrap();
        b.status = BatchStatus::Applied;
        b.start_sesno = 726;
        b.end_sesno = 727;
        b.model_base_sesno = Some(724);
        b.merged_sesnos = vec![726, 727, 730];
        let mut planned = Scope::default();
        planned.record_work(
            &[ModelWorkItem {
                dbnum: 8000,
                db_type: "DESI".into(),
                source_end_sesno: 727,
                action: ModelWorkAction::DeleteCleanup,
                target_refno: "24384/22".into(),
                noun: "EQUI".into(),
            }],
            &[(8001, vec!["24385/51".into()])].into(),
        );
        let mut f = frozen();
        f.include(planned);
        let mut replay = job.clone();
        let job = f.outbox(&job, None, Some(727), &result).unwrap();
        let t = store::ticket(&job.job_key, &job.payload).unwrap();
        assert_eq!((t.start, t.end, t.base), (725, 727, 724));
        assert_eq!(t.sessions, [726, 727]);
        assert_eq!(
            t.scope.windows,
            std::collections::BTreeSet::from([(724, 727), (725, 727)])
        );
        assert!(t.scope.removed_roots.contains("24384/22") && t.scope.targets.contains("24384/22"));
        assert!(t.scope.cross_db[&8001].contains("24385/51"));
        assert!(!t.scope.problems.is_empty());
        replay.intent = BatchIntent::ModelOnly;
        result.batch = None;
        let mut planned = frozen();
        planned.scope.targets.insert("24384/22".into());
        result.model_phase = crate::runtime_exec::batch_worker::ModelPhase::Skipped;
        assert!(planned.outbox(&replay, None, Some(727), &result).is_none());
        result.model_phase = crate::runtime_exec::batch_worker::ModelPhase::Executed;
        assert!(frozen().outbox(&replay, None, Some(727), &result).is_none());
        let mut planned = frozen();
        planned.scope.targets.insert("24384/22".into());
        assert!(planned.outbox(&replay, None, Some(727), &result).is_some());
    }
}
