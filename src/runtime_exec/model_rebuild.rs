//! 指定 dbnum 全量模型重建：排一条起点为 0 的 `ModelOnly` 任务进共享队列（「从没追平过」那一档，
//! 任务按 `DbSet@T` 枚举出该库**全部**权威生成根重算，ADR-079），由数据批次 worker 按普通任务执行——
//! 生成、合块落库、空间树就地收敛、房间段、收尾盖章（含库级目录落款）全在那条任务里（ADR-071 / ADR-072）。

use aios_core::{RefnoEnum, SUL_DB};

pub use super::increment_host::rebuild::{ModelRebuildReceipt, active_for_dbnum};
use super::increment_host::{Enqueued, rebuild};
use crate::runtime_exec::db_manager_host::AiosDBManager;

/// 整库重排这个能力被配置关掉了（`model_full_rebuild_enabled = false`）。
/// 以前它是一句 `anyhow::bail!("model_full_rebuild_enabled=false")` 的裸字符串，
#[derive(Debug, Clone, Copy)]
pub struct ModelFullRebuildDisabled;

impl std::fmt::Display for ModelFullRebuildDisabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "model_full_rebuild_enabled=false: 本进程按配置不提供整库模型重排"
        )
    }
}

impl std::error::Error for ModelFullRebuildDisabled {}

pub async fn reject_ensure_during_rebuild(root: RefnoEnum) -> anyhow::Result<()> {
    // 按需 ensure 是用户面热路径：没有在飞重建就不付这次数据库往返。
    if !rebuild::any_active() {
        return Ok(());
    }
    let mut response = SUL_DB
        .query(format!("SELECT VALUE dbnum FROM {};", root.to_pe_key()))
        .await?
        .check()?;
    let dbnums: Vec<u32> = response.take(0)?;
    if let Some(dbnum) = dbnums.first().copied()
        && rebuild::is_active(dbnum)
    {
        anyhow::bail!(
            crate::runtime_exec::batch_types::ModelGenerationInProgress {
                root_refno: root.to_pdms_str(),
            }
        );
    }
    Ok(())
}

pub async fn start(mgr: &AiosDBManager, dbnum: u32) -> anyhow::Result<ModelRebuildReceipt> {
    if !crate::options::model_full_rebuild_enabled() {
        anyhow::bail!(ModelFullRebuildDisabled);
    }
    if !mgr.increment.watch_admits(dbnum) {
        anyhow::bail!(mgr.increment.watch_excluded_reason(dbnum));
    }
    let _admission = rebuild::admission_lock(dbnum).lock_owned().await;
    // 同版本共用枚举和任务号。文件在执行期间前进，新目标仍可进入后继。
    let version =
        tokio::task::spawn_blocking(move || crate::model::source::latest_source_version(dbnum))
            .await
            .map_err(|error| {
                anyhow::anyhow!("model rebuild dbnum={dbnum} source read panicked: {error}")
            })??;
    let latest = i32::try_from(version.sesno)?;
    if let Some(receipt) = rebuild::matching_receipt(&version, latest) {
        return Ok(receipt);
    }
    let roots =
        crate::model::window_root_plan::enumerate_target_roots(dbnum, version.sesno).await?;
    let found = crate::runtime_exec::increment_host::DiscoveredBatch {
        project: mgr.db_option.project_name.clone(),
        dbnum,
        db_type: version.db_type.clone(),
        phase: crate::runtime_exec::increment_host::DataPhase::Design,
        epoch_id: 0,
        intent: crate::runtime_exec::increment_host::BatchIntent::ModelOnly,
        // 起点 0 = 整库重排（ADR-079）：任务按「从没追平过」那一档把 `DbSet@T` 上的每个根都重算，
        model_start_sesno: Some(0),
        file_name: version
            .file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: version.file.clone(),
        applied_sesno: latest,
        file_latest_sesno: latest,
        previous_observed_sesno: latest,
        first_pending_sesno_time: None,
        file_latest_sesno_time: version.session_time.clone(),
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: std::collections::BTreeMap::new(),
    };
    let (outcome, task_id) =
        rebuild::enqueue_full(&mgr.increment, &found, version, Some(roots.len()))?;
    let receipt = ModelRebuildReceipt {
        task_id,
        dbnum,
        expected_roots: roots.len(),
        state: match outcome {
            Enqueued::New => "new",
            _ => "merged",
        },
    };
    println!(
        "整库模型重建已受理 dbnum={dbnum} roots={} target={latest} outcome={outcome:?} task={}",
        roots.len(),
        receipt.task_id
    );
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn concurrent_rebuild_admissions_are_serialized_per_dbnum_and_released_on_drop() {
        let first = super::rebuild::admission_lock(8000).lock_owned().await;
        assert!(
            super::rebuild::admission_lock(8000)
                .try_lock_owned()
                .is_err()
        );
        assert!(
            super::rebuild::admission_lock(7997)
                .try_lock_owned()
                .is_ok()
        );
        drop(first);
        assert!(
            super::rebuild::admission_lock(8000)
                .try_lock_owned()
                .is_ok()
        );
    }

    #[test]
    fn full_rebuild_follows_absorption_and_remainders_after_old_rows_are_evicted() {
        use super::*;
        use crate::model::source::SourceVersion;
        use crate::runtime_exec::increment_host::{BatchIntent, ControlPlaneConfig, DataPhase};
        use crate::runtime_exec::increment_host::{DiscoveredBatch, IncrementHost};
        use crate::store_ops::task_registry::TaskRegistry;
        use crate::sul_db_link::LinkHandle;
        use rebuild::{enqueue_full, task_ended};

        let registry = Box::leak(Box::new(TaskRegistry::default()));
        let host = IncrementHost::new(
            ControlPlaneConfig {
                startup_autorun: true,
                ..Default::default()
            },
            LinkHandle::always_open_for_tests(),
            registry,
        );
        let dbnum = 907_131;
        let mut version = SourceVersion {
            dbnum,
            db_type: "DESI".into(),
            file: "design".into(),
            sesno: 90,
            session_time: None,
        };
        let mut found = DiscoveredBatch {
            project: "test".into(),
            dbnum,
            db_type: version.db_type.clone(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(0),
            path: version.file.clone(),
            file_name: "design".into(),
            applied_sesno: 90,
            file_latest_sesno: 90,
            previous_observed_sesno: 90,
            first_pending_sesno_time: None,
            file_latest_sesno_time: None,
            reinit_requested: false,
            regen_roots: vec![],
            catalogue_stamps: Default::default(),
        };
        let mut data = found.clone();
        data.intent = BatchIntent::ApplyWindow;
        data.applied_sesno = 39;
        let _ = host.enqueue(&data, false);
        let job = host.freeze_next().expect("running full window");
        let (_, old) = enqueue_full(&host, &found, version.clone(), None).unwrap();
        assert_ne!(old, job.task_id);
        let (outcome, joined) = enqueue_full(&host, &found, version.clone(), Some(953)).unwrap();
        assert_eq!(outcome, Enqueued::AlreadyCovered);
        assert_eq!(joined, old);
        assert_eq!(active_for_dbnum(dbnum).unwrap().expected_roots, 953);

        // 后到的数据窗合入模型任务，冻结到 91 时两者都由运行行覆盖。
        data.file_latest_sesno = 91;
        assert_eq!(host.enqueue(&data, false).info.task_id, old);
        for i in 0..1000 {
            registry.insert_queued_batch(
                &format!("pressure-{i}"),
                "test",
                i,
                "DESI",
                1,
                None,
                2,
                None,
            );
        }
        let _ = host.record_frozen_end(dbnum, 91, None);
        assert!(registry.get(&old).is_none(), "超容时刚结束的旧行立即被淘汰");
        assert_eq!(active_for_dbnum(dbnum).unwrap().task_id, job.task_id);
        let (_, joined) = enqueue_full(&host, &found, version.clone(), None).unwrap();
        assert_eq!(joined, job.task_id);
        assert_eq!(host.snapshot().len(), 1);

        let next = crate::runtime_exec::batch_worker::requeue_window_remainder(&host, &job, 60, 91)
            .expect("remainder");
        task_ended(dbnum, &job.task_id, None);
        host.finish(dbnum);
        assert_eq!(active_for_dbnum(dbnum).unwrap().task_id, next);
        let resumed = host.freeze_next().unwrap();
        assert_eq!(resumed.task_id, next);
        let (_, joined) = enqueue_full(&host, &found, version.clone(), Some(953)).unwrap();
        assert_eq!(joined, next);
        assert_eq!(host.snapshot().len(), 1);
        assert!(rebuild::matching_receipt(&version, 91).is_none());

        // 同库的新源可以再排，旧任务结束或迟到的交接不能覆盖它。
        version.sesno = 92;
        found.file_latest_sesno = 92;
        found.applied_sesno = 92;
        let (_, last) = enqueue_full(&host, &found, version, Some(954)).unwrap();
        assert_ne!(last, next);
        task_ended(dbnum, &next, Some(&old));
        task_ended(dbnum, &next, None);
        assert_eq!(active_for_dbnum(dbnum).unwrap().task_id, last);
        task_ended(dbnum, &last, None);
        assert!(active_for_dbnum(dbnum).is_none());
    }

    #[test]
    fn rebuild_enqueues_one_model_only_task_and_never_mutates_the_database() {
        let source = include_str!("model_rebuild.rs");
        let start = source
            .split_once("pub async fn start(")
            .expect("start exists")
            .1
            .split_once("#[cfg(test)]")
            .expect("tests follow")
            .0;
        assert!(start.contains("BatchIntent::ModelOnly"));
        assert!(start.contains("enumerate_target_roots("));
        assert!(start.contains("enqueue_full("));
        let admission = include_str!("increment_host/rebuild.rs");
        assert!(admission.contains("increment.enqueue(found, false)"));
        for forbidden in [
            "advance_applied",
            "wipe_dbnum",
            "delete_model",
            "model_update_pending",
            "SUL_DB",
        ] {
            assert!(!start.contains(forbidden), "start 不该出现 {forbidden}");
        }
    }
}
