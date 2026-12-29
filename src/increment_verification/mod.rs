//! Committed-window verification. Only the capture stage may read current rows.
//! TTY and isolated diagnosis consume immutable evidence, never the live overlay.
mod audit;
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

pub(crate) use audit::{Delivery, Receipt};
pub use diagnose::diagnose_in_child;
pub use store::{DetailFilter, Filter, Service};
pub use tty::login_only;
pub(crate) use types::Scope;
pub use types::{Policy, ScopeMode};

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
    source: Option<FrozenSource>,
    session_seal: Option<session::SessionSeal>,
}

pub(crate) async fn freeze(
    env: TaskEnv<'_>,
    job: &FrozenBatch,
    source: Option<&FrozenSource>,
    increment: &crate::runtime_exec::increment_host::IncrementHost,
) -> Result<Option<Frozen>, String> {
    if !env.store_mode.is_durable()
        || !job.db_type.eq_ignore_ascii_case("DESI")
        || !matches!(
            job.intent,
            BatchIntent::ApplyWindow | BatchIntent::ModelOnly
        )
    {
        return Ok(None);
    }
    let site = Service::of(env.db_option);
    let policy = match site.policy_on(env.db).await {
        Ok(p) if p.admits(job.dbnum) => p,
        Ok(_) => return Ok(None),
        Err(_) => return Err(site.site),
    };
    if policy.scope_mode == ScopeMode::Monitored {
        use crate::e3d_direct::update_scope::resolve_configured_update_scope;
        use crate::runtime_exec::increment_manager::in_scope_with;
        let scope = resolve_configured_update_scope(env.db_option, None)
            .await
            .map_err(|_| site.site.clone())?;
        if scope.warning().is_some() && !scope.admits("DESI", job.dbnum) {
            return Err(site.site);
        }
        if !in_scope_with(
            increment,
            env.db_option,
            &scope,
            &job.project,
            "DESI",
            job.dbnum,
        ) {
            return Ok(None);
        }
    }
    // The next Design login can update the head descriptor during model generation.
    // Keep its original bytes alongside the frozen input before handing off the task.
    let session_seal = source.and_then(|s| session::SessionSeal::capture(s).ok());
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
    Ok(Some(Frozen {
        site,
        policy,
        scope,
        dependencies,
        source: source.cloned(),
        session_seal,
    }))
}

// The UI's merged_sesnos excludes sessions already observed while a task was
// queued. Verification needs every retained session in the committed window.
fn committed_window(
    chain: impl IntoIterator<Item = u32>,
    first: i32,
    end: i32,
) -> Option<(i32, Vec<u32>)> {
    if first <= 0 || end < first {
        return None;
    }
    let mut previous = None;
    let mut sessions = Vec::new();
    for n in chain {
        // An out-of-order entry below `first` must not replace the baseline.
        if sessions
            .last()
            .copied()
            .or(previous)
            .is_some_and(|last| n <= last)
        {
            return None;
        }
        if n > end as u32 {
            break;
        }
        if n < first as u32 {
            previous = Some(n);
        } else {
            sessions.push(n);
        }
    }
    if sessions.first() != Some(&(first as u32)) || sessions.last() != Some(&(end as u32)) {
        return None;
    }
    Some((previous? as i32, sessions))
}

impl Frozen {
    pub(crate) fn include(&mut self, mut planned: Scope) {
        planned.problems.append(&mut self.scope.problems);
        self.scope = planned;
    }

    pub(crate) fn outbox(
        mut self,
        job: &FrozenBatch,
        end: Option<i32>,
        result: &DataBatchTaskResult,
    ) -> Option<VerificationOutbox> {
        let end = end?;
        let batch = result
            .batch
            .as_ref()
            .filter(|b| b.status == BatchStatus::Applied);
        let model_only = job.intent == BatchIntent::ModelOnly || result.batch.is_none();
        if result.model_phase == crate::runtime_exec::batch_worker::ModelPhase::Skipped
            || result.model_phase
                == crate::runtime_exec::batch_worker::ModelPhase::ClosedByInitialization
            || (!model_only && batch.is_none())
            || (model_only
                && result.units.is_empty()
                && job.regen_roots.is_empty()
                && self.scope.roots.is_empty()
                && self.scope.targets.is_empty())
        {
            return None;
        }
        // Empty receipts alone are insufficient: deletions have no generated units.
        if !model_only
            && self.scope.no_model_work
            && self.scope.problems.is_empty()
            && self.scope.roots.is_empty()
            && self.scope.targets.is_empty()
            && self.scope.removed_roots.is_empty()
            && job.regen_roots.is_empty()
            && result.units.is_empty()
            && result.model_progress.model_scope
                == Some(aios_increment::model_completion::ModelScope::Window)
            && result.model_progress.complete()
            && result.model_progress.model_pending_reason.is_none()
            && result.model_progress.model_deferred_roots.unwrap_or_default() == 0
        {
            return None;
        }
        if result
            .model_progress
            .model_deferred_roots
            .unwrap_or_default()
            > 0
        {
            self.scope
                .problems
                .insert("存在受类型限制而未交付的根，不能确认完整覆盖".into());
        }
        if result.model_progress.model_execution
            == Some(aios_increment::model_completion::ModelExecution::Failed)
        {
            self.scope
                .problems
                .insert("原模型任务存在未完成工作，需核对本批回执".into());
        }
        let source = self.source.as_ref();
        let (start, sessions) = if let Some(b) = batch {
            source
                .and_then(|s| s.session_chain().ok())
                .and_then(|chain| {
                    committed_window(chain.into_iter().map(|s| s.sesno), b.start_sesno, end)
                })
                .unwrap_or_else(|| {
                    self.scope
                        .problems
                        .insert("无法核实已提交窗口的完整会话链".into());
                    (b.start_sesno.saturating_sub(1), Vec::new())
                })
        } else {
            (job.model_start_sesno.unwrap_or(end), Vec::new())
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
            .filter(|s| s.dbnum() == job.dbnum as i32)
            .and_then(|s| session::pin_commit(s, self.session_seal, end as u32).ok());
        let (pinned, session_seal) = match pinned {
            Some((source, seal)) => (Some(source), seal),
            None => (None, None),
        };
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
            session_seal,
            dependencies: self.dependencies,
            sessions,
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

// Recovery may already be queued when a large first capture finishes. Keep
// the per-library guard until the same capture budget is spent. Releasing it
// at the recovery polling threshold lets a queued login advance the watermark.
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
    fn monitored_gate_respects_the_mdb_and_runtime_watch_limits() {
        use crate::e3d_direct::update_scope::UpdateScope;
        use crate::runtime_exec::increment_host::IncrementHost;
        let host = IncrementHost::for_tests();
        let option = aios_core::options::DbOption::default();
        let project = &option.project_name;
        let scope = UpdateScope::for_tests("ALL", &[8000, 8001]);
        let allowed = |n| {
            crate::runtime_exec::increment_manager::in_scope_with(
                &host, &option, &scope, project, "DESI", n,
            )
        };
        assert!(allowed(8000) && allowed(8001));
        assert!(!allowed(8002));
        host.set_watch_policy(vec![8000], aios_increment::scope::Origin::Cli);
        assert!(allowed(8000) && !allowed(8001));
    }

    #[test]
    fn applied_data_without_model_execution_never_creates_a_ticket() {
        let job = FrozenBatch {
            task_id: "skipped".into(),
            project: "Fixture".into(),
            dbnum: 8000,
            db_type: "DESI".into(),
            phase: aios_increment::DataPhase::Design,
            epoch_id: 1,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: Some(725),
            path: PathBuf::new(),
            file_name: String::new(),
            start_sesno: 726,
            end_sesno: 727,
            previous_observed_sesno: 725,
            frozen_source_token: None,
            reinit_cause: None,
            regen_roots: vec![],
            catalogue_stamps: Default::default(),
        };
        let mut result =
            crate::runtime_exec::batch_worker::failed_window_result(&job, &mut vec![], "test");
        result.batch.as_mut().unwrap().status = BatchStatus::Applied;
        for phase in [
            crate::runtime_exec::batch_worker::ModelPhase::Skipped,
            crate::runtime_exec::batch_worker::ModelPhase::ClosedByInitialization,
        ] {
            result.model_phase = phase;
            let frozen = Frozen {
                site: Service::new("Fixture", "ALL", "test"),
                policy: test_ticket().policy,
                dependencies: Default::default(),
                scope: Default::default(),
                source: None,
                session_seal: None,
            };
            assert!(frozen.outbox(&job, Some(727), &result).is_none());
        }
    }

    #[test]
    fn committed_sessions_include_previously_observed_saves_and_preserve_merge_gaps() {
        assert_eq!(
            committed_window([270, 271, 272, 273], 271, 272),
            Some((270, vec![271, 272]))
        );
        assert_eq!(
            committed_window([288, 289, 290], 289, 289),
            Some((288, vec![289]))
        );
        assert_eq!(
            committed_window([265, 271, 275, 276], 271, 275),
            Some((265, vec![271, 275]))
        );
        for chain in [
            vec![270, 272],
            vec![270, 271],
            vec![270, 271, 271, 272],
            vec![271, 272],
        ] {
            assert!(committed_window(chain, 271, 272).is_none());
        }
    }

    #[test]
    fn a_regressing_session_chain_cannot_reassign_the_predecessor() {
        for chain in [
            vec![270, 271, 269, 272],
            vec![270, 271, 272, 270],
            vec![270, 270, 271, 272],
        ] {
            assert_eq!(
                committed_window(chain.iter().copied(), 271, 272),
                None,
                "{chain:?}"
            );
        }
        assert_eq!(
            committed_window([288, 289, 290], 289, 290),
            Some((288, vec![289, 290]))
        );
    }

    #[test]
    fn outbox_preserves_committed_save_when_observation_advanced() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("ams8000_0001");
        let zip = std::fs::File::open(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sessions/ams8000-equi-move-chain/db8000-sesno725-731.zip"),
        )?;
        let mut archive = zip::ZipArchive::new(zip)?;
        std::io::copy(
            &mut archive.by_name("final/ams8000_0001")?,
            &mut std::fs::File::create(&source)?,
        )?;
        let pinned = FrozenSource::capture(&source)?;
        let seal = session::SessionSeal::capture(&pinned)?;
        let job = FrozenBatch {
            task_id: "fixture".into(),
            project: "Fixture".into(),
            dbnum: 8000,
            db_type: "DESI".into(),
            phase: aios_increment::DataPhase::Design,
            epoch_id: 1,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: Some(724),
            path: source,
            file_name: String::new(),
            start_sesno: 725,
            end_sesno: 731,
            previous_observed_sesno: 726,
            frozen_source_token: None,
            reinit_cause: None,
            regen_roots: vec![],
            catalogue_stamps: Default::default(),
        };
        let mut result =
            crate::runtime_exec::batch_worker::failed_window_result(&job, &mut vec![], "test");
        let b = result.batch.as_mut().unwrap();
        b.status = BatchStatus::Applied;
        result.model_phase = crate::runtime_exec::batch_worker::ModelPhase::Executed;
        b.start_sesno = 726;
        b.end_sesno = 727;
        b.model_base_sesno = Some(725);
        b.merged_sesnos = vec![727];
        let frozen = Frozen {
            site: Service::new("Fixture", "ALL", "test"),
            policy: test_ticket().policy,
            dependencies: Default::default(),
            scope: Default::default(),
            source: Some(pinned),
            session_seal: Some(seal),
        };
        let outbox = frozen.outbox(&job, Some(727), &result).unwrap();
        let ticket = store::ticket(&outbox.job_key, &outbox.payload)?;
        assert_eq!((ticket.start, ticket.end, ticket.base), (725, 727, 725));
        assert_eq!(ticket.sessions, [726, 727]);
        assert_eq!(result.batch.unwrap().merged_sesnos, [727]);
        assert!(ticket.scope.problems.is_empty());
        assert!(ticket.session_seal.is_some());
        let source = FrozenSource::from_commit_token_json(&ticket.source_token)?;
        assert_eq!(source.target_sesno(), 727);
        Ok(())
    }

    #[test]
    fn completed_no_geometry_plan_skips_rvm_but_retains_cleanup_and_uncertainty() {
        use crate::model_domain::model_update_plan::{ModelUpdatePlan, ModelWorkAction, ModelWorkItem};
        use aios_increment::model_completion::{ModelExecution, ModelScope};
        let job = FrozenBatch {
            task_id: "rename".into(),
            project: "Fixture".into(),
            dbnum: 8000,
            db_type: "DESI".into(),
            phase: aios_increment::DataPhase::Design,
            epoch_id: 1,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            path: PathBuf::new(),
            file_name: String::new(),
            start_sesno: 1938,
            end_sesno: 1940,
            previous_observed_sesno: 1937,
            frozen_source_token: None,
            reinit_cause: None,
            regen_roots: vec![],
            catalogue_stamps: Default::default(),
        };
        let mut result =
            crate::runtime_exec::batch_worker::failed_window_result(&job, &mut vec![], "test");
        let data = result.batch.as_mut().unwrap();
        data.status = BatchStatus::Applied;
        data.start_sesno = 1938;
        data.end_sesno = 1940;
        data.model_base_sesno = Some(1937);
        result.model_phase = crate::runtime_exec::batch_worker::ModelPhase::Executed;
        result.model_progress.model_scope = Some(ModelScope::Window);
        result.model_progress.model_execution = Some(ModelExecution::Complete);
        let ticket = |plan: &ModelUpdatePlan, result: &DataBatchTaskResult| {
            let mut scope = Scope::default();
            scope.record_window(&Default::default(), plan);
            let frozen = Frozen {
                site: Service::new("Fixture", "ALL", "test"),
                policy: test_ticket().policy,
                dependencies: Default::default(),
                scope,
                source: None,
                session_seal: None,
            };
            frozen.outbox(&job, Some(1940), result)
        };
        let mut plan = ModelUpdatePlan::default();
        assert!(ticket(&plan, &result).is_some());
        plan.window_planned = true;
        assert!(ticket(&plan, &result).is_none());
        plan.credential_advance_degraded = Some("unresolved".into());
        assert!(ticket(&plan, &result).is_some());
        plan.credential_advance_degraded = None;
        result.model_progress.model_execution = Some(ModelExecution::Failed);
        assert!(ticket(&plan, &result).is_some());
        result.model_progress.model_execution = Some(ModelExecution::Complete);
        plan.cross_db_elements.insert(8001, vec!["24385/7".into()]);
        assert!(ticket(&plan, &result).is_some());
        plan.cross_db_elements.clear();
        plan.work_items.push(ModelWorkItem {
            dbnum: 8000,
            db_type: "DESI".into(),
            source_end_sesno: 1940,
            action: ModelWorkAction::DeleteCleanup,
            target_refno: "24384/103787".into(),
            noun: "FRMW".into(),
        });
        plan.work_items[0].action = ModelWorkAction::RoomOnly;
        assert!(ticket(&plan, &result).is_none());
        for action in [ModelWorkAction::Transform, ModelWorkAction::RegenRoot] {
            plan.work_items[0].action = action;
            assert!(ticket(&plan, &result).is_some());
        }
        plan.work_items[0].action = ModelWorkAction::DeleteCleanup;
        let key = ticket(&plan, &result).expect("deletions require residual checks");
        let saved = store::ticket(&key.job_key, &key.payload).unwrap();
        assert!(saved.scope.removed_roots.contains("24384/103787"));
    }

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
            source: None,
            session_seal: None,
        };
        assert!(frozen().outbox(&job, Some(727), &result).is_none());
        let b = result.batch.as_mut().unwrap();
        b.status = BatchStatus::Applied;
        result.model_phase = crate::runtime_exec::batch_worker::ModelPhase::Executed;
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
        let job = f.outbox(&job, Some(727), &result).unwrap();
        let t = store::ticket(&job.job_key, &job.payload).unwrap();
        assert_eq!((t.start, t.end, t.base), (725, 727, 724));
        assert!(t.sessions.is_empty());
        assert!(t.scope.problems.contains("无法核实已提交窗口的完整会话链"));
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
        assert!(planned.outbox(&replay, Some(727), &result).is_none());
        result.model_phase = crate::runtime_exec::batch_worker::ModelPhase::Executed;
        assert!(frozen().outbox(&replay, Some(727), &result).is_none());
        let mut planned = frozen();
        planned.scope.targets.insert("24384/22".into());
        assert!(planned.outbox(&replay, Some(727), &result).is_some());
    }
}
