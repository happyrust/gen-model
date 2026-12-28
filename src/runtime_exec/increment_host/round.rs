//! 一次活动闸内的入队与记账。调用方先复判候选并选定清单，闸内禁止异步等待。
use super::*;
use std::collections::BTreeMap;
use std::sync::MutexGuard;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoundSource {
    Discovery { hold: bool },
    Manual,
    Node,
    StartupRoom,
}

impl IncrementHost {
    /// 新清单的计数在安装时完成，只有并入已有清单时才按首次入轮增记。
    pub(crate) fn enqueue_round(
        &self,
        _activation: &MutexGuard<'_, ()>,
        epoch_id: u64,
        extend: bool,
        source: RoundSource,
        rows: impl IntoIterator<Item = DiscoveredBatch>,
        mut observe: impl FnMut(&DiscoveredBatch, EnqueueOutcome),
    ) {
        let hold = matches!(source, RoundSource::Discovery { hold: true });
        let discovery = matches!(source, RoundSource::Discovery { .. });
        let startup_pending = discovery && self.essential_startup_pending();
        let mut adopted = Vec::new();
        let mut retried = BTreeMap::<u32, i32>::new();
        let mut startup_marked = false;
        for mut found in rows {
            found.epoch_id = epoch_id;
            let dbnum = found.dbnum;
            let outcome = self.enqueue(&found, hold);
            // 仅由正在执行的任务覆盖时没有排队行，不能借它清失败账。
            if outcome.info.position > 0 {
                let marked = match source {
                    RoundSource::Discovery { .. } => {
                        let essential = aios_increment::essential::is_startup_must(startup_pending, found.phase)
                            && self.mark_startup_essential(dbnum);
                        essential || self.is_queued_startup_room(dbnum)
                    }
                    RoundSource::StartupRoom => self.mark_startup_room(dbnum),
                    RoundSource::Manual | RoundSource::Node => false,
                };
                startup_marked |= marked;
                if extend && outcome.entered_epoch && outcome.info.epoch_id == epoch_id {
                    adopted.push((found.phase, hold && !marked));
                }
                if source == RoundSource::Manual || (extend && source != RoundSource::Node) {
                    retried
                        .entry(dbnum)
                        .and_modify(|end| *end = (*end).max(found.file_latest_sesno))
                        .or_insert(found.file_latest_sesno);
                }
            }
            observe(&found, outcome);
        }
        if !adopted.is_empty() {
            self.plane.adopt_rows(epoch_id, adopted);
        }
        // 计数已接住屏障，再处理本库阻断。只有人工重试能主动清空失败记录。
        for (dbnum, end) in retried {
            if source == RoundSource::Manual {
                self.reset_batch_failure(dbnum);
            } else if self.is_batch_failure_blocked_for_end(dbnum, end) {
                continue;
            }
            if extend {
                let lifted = self.lift_scoped_blockers(epoch_id, dbnum);
                if lifted > 0 {
                    crate::runtime_exec::sweep_log::note(format!(
                        "[{source:?}] 库 {dbnum} 已重新入队，解除轮次 {epoch_id} 的 {lifted} 条本库阻断"
                    ));
                }
            }
        }
        if source == RoundSource::StartupRoom || (discovery && (startup_marked || self.has_queued_startup_room()))
        {
            self.arm_phase();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(dbnum: u32, intent: BatchIntent, end: i32) -> DiscoveredBatch {
        DiscoveredBatch {
            project: "AMS".into(),
            dbnum,
            db_type: "DESI".into(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent,
            model_start_sesno: (intent == BatchIntent::ModelOnly).then_some(10),
            path: format!("ams{dbnum}_0001").into(),
            file_name: format!("ams{dbnum}_0001"),
            applied_sesno: 12,
            file_latest_sesno: end,
            previous_observed_sesno: 12,
            first_pending_sesno_time: None,
            file_latest_sesno_time: None,
            reinit_requested: false,
            regen_roots: vec![],
            catalogue_stamps: Default::default(),
        }
    }
    fn host() -> IncrementHost {
        IncrementHost::new(
            ControlPlaneConfig {
                startup_autorun: true,
                ..Default::default()
            },
            LinkHandle::always_open_for_tests(),
            Box::leak(Box::new(TaskRegistry::default())),
        )
    }
    #[test]
    fn all_entries_adopt_once_even_when_an_independent_model_row_already_exists() {
        for source in [
            RoundSource::Discovery { hold: false },
            RoundSource::Manual,
            RoundSource::Node,
            RoundSource::StartupRoom,
        ] {
            let h = host();
            let epoch = h.begin_discovery();
            h.install_manifest(epoch, [DataPhase::Design], false, []);
            let first = row(7997, BatchIntent::ApplyWindow, 13);
            {
                let gate = h.epoch_activation_guard();
                h.enqueue_round(&gate, epoch, false, source, [first.clone()], |_, _| {});
            }
            assert_eq!(h.initialization_snapshot().phases["design"].pending, 1);
            assert_eq!(h.freeze_next().unwrap().dbnum, 7997);
            let model = h.enqueue(&row(8000, BatchIntent::ModelOnly, 12), false);
            assert_eq!(model.info.epoch_id, 0);
            assert_eq!(h.initialization_snapshot().phases["design"].pending, 0);
            for _ in 0..2 {
                let gate = h.epoch_activation_guard();
                h.enqueue_round(
                    &gate,
                    epoch,
                    true,
                    source,
                    [row(8000, BatchIntent::ApplyWindow, 14), first.clone()],
                    |_, _| {},
                );
                let snap = h.initialization_snapshot();
                let phase = &snap.phases["design"];
                assert_eq!((phase.total, phase.pending, phase.running), (2, 1, 1), "{source:?}");
                assert!(!snap.data_ready);
            }
            h.finish(7997);
            let job = h.freeze_next().unwrap();
            assert_eq!(job.task_id, model.info.task_id);
            assert_eq!(job.model_start_sesno, Some(10));
            h.finish(8000);
            assert!(h.data_ready());
        }
    }
    #[test]
    fn only_an_explicit_queued_retry_resets_a_failure() {
        for source in [
            RoundSource::Node,
            RoundSource::Discovery { hold: false },
            RoundSource::StartupRoom,
            RoundSource::Manual,
        ] {
            let h = host();
            let epoch = h.begin_discovery();
            h.install_manifest(epoch, [], false, []);
            let gate = h.epoch_activation_guard();
            h.enqueue_round(
                &gate,
                epoch,
                true,
                source,
                [row(8000, BatchIntent::ApplyWindow, 13)],
                |_, _| {
                    h.record_batch_failure(8000, 13, "data", ParkCause::DataBatch, DataPhase::Design);
                },
            );
            assert_eq!(
                h.is_batch_failure_blocked_for_end(8000, 13),
                source != RoundSource::Manual
            );
            assert_eq!(h.initialization_snapshot().phases["design"].pending, 1);
        }
    }
    #[test]
    fn startup_metadata_can_run_while_design_waits_for_manual_trigger() {
        let h = IncrementHost::new(
            ControlPlaneConfig {
                startup_autorun: false,
                ..Default::default()
            },
            LinkHandle::always_open_for_tests(),
            Box::leak(Box::new(TaskRegistry::default())),
        );
        h.begin_essential_startup();
        let mut meta = row(8191, BatchIntent::ApplyWindow, 13);
        meta.phase = DataPhase::Meta;
        meta.db_type = "SYST".into();
        let epoch = h.begin_discovery();
        h.install_manifest(epoch, [], true, []);
        {
            let gate = h.epoch_activation_guard();
            h.enqueue_round(
                &gate,
                epoch,
                true,
                RoundSource::Discovery { hold: true },
                [row(7997, BatchIntent::ApplyWindow, 13), meta],
                |_, _| {},
            );
        }
        assert!(!h.is_auto_work_armed());
        let snap = h.initialization_snapshot();
        assert_eq!(snap.phases["meta"].pending, 1);
        assert_eq!(snap.phases["design"].pending, 1);
        assert_eq!(h.freeze_next().unwrap().dbnum, 8191);
        h.finish(8191);
        assert!(h.freeze_next().is_none());
    }
}
