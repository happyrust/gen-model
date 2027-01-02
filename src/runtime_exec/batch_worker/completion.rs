//! 数据批次收尾。兜底只能关闭写入标记，不能代替完整提交清理跨库交接。
use super::{ManualUpdateStatus, status_after_link_lost_task_end};
use crate::sul_db_link::is_link_lost;
use aios_increment::model_completion::{ModelProgress, ModelPendingReason};
use aios_increment::task_end::{TaskEnd, TaskEndReceipt};

/// ADR-073 D3：以再次开工时的持久标记为准，提交报错不等于事务一定未落库。
pub(super) const RECOVERY_NOTE: &str = "下次开工若写入标记仍为 writing，将整库重新初始化";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskCompletion {
    ModelStamped,
    WatermarkBlocked,
    Committed,
    MarkerOnly,
    LinkLost,
    Unconfirmed,
}

impl TaskCompletion {
    pub(super) fn committed(self) -> bool {
        matches!(self, Self::Committed | Self::ModelStamped | Self::WatermarkBlocked)
    }

    pub(super) fn can_clear_handoff(self) -> bool {
        matches!(self, Self::Committed | Self::ModelStamped)
    }

    pub(super) fn can_read_verdict(self) -> bool {
        self != Self::LinkLost
    }
}

/// 主提交普通失败时只尝试一次不带水位的兜底。断链后本任务不再发起数据库操作。
pub(super) async fn finish<Fut>(
    end: TaskEnd,
    progress: &mut ModelProgress,
    status: &mut ManualUpdateStatus,
    warnings: &mut Vec<String>,
    mut commit: impl FnMut(TaskEnd, &'static str) -> Fut,
) -> TaskCompletion
where
    Fut: std::future::Future<Output = anyhow::Result<TaskEndReceipt>>,
{
    let requested_stamp = end.model_stamps();
    let TaskEnd {
        dbnum,
        target_sesno,
        model_base_sesno,
        ..
    } = end;
    let committed = commit(end, "收尾那一笔").await;
    if committed.is_err() && progress.model_scope.is_some() {
        progress.model_pending_reason = Some(ModelPendingReason::CommitUnconfirmed);
        progress.model_watermark_advanced = None;
    }
    match committed {
        Ok(receipt) => {
            if progress.model_scope.is_some() {
                progress.model_watermark_advanced = Some(receipt.model_watermark_advanced);
            }
            if receipt.blocked_by_data {
                progress.model_pending_reason = Some(ModelPendingReason::BlockedByData);
                warnings.push(format!(
                    "模型水位被数据水位闸挡下（applied_sesno < {target_sesno}），这一版 model_sesno 未盖 dbnum={dbnum}"
                ));
            }
            // ADR-092 D3：模型左端越过库上模型水位时拒绝盖模型水位。
            if receipt.model_watermark_discontinuous {
                progress.model_pending_reason = Some(ModelPendingReason::WatermarkDiscontinuous);
                warnings.push(format!(
                    "model_watermark_discontinuous：任务模型左端 {model_base_sesno:?} \
                         越过库上 model_sesno={:?}，模型水位与落款未盖 dbnum={}",
                    receipt.model_sesno, dbnum
                ));
            }
            if receipt.blocked_by_data || receipt.model_watermark_discontinuous {
                if !progress.explicit_delivery_without_stamp() {
                    *status = status_after_link_lost_task_end(*status);
                }
                return TaskCompletion::WatermarkBlocked;
            }
            if requested_stamp {
                if receipt.model_sesno.is_some_and(|sesno| sesno >= target_sesno) {
                    return TaskCompletion::ModelStamped;
                }
                *status = ManualUpdateStatus::Partial;
                progress.model_pending_reason = Some(ModelPendingReason::CommitUnconfirmed);
                warnings.push(format!("模型水位未确认到目标会话 {target_sesno}，dbnum={dbnum}"));
                return TaskCompletion::WatermarkBlocked;
            }
            return TaskCompletion::Committed;
        }
        Err(error) if error.is::<aios_increment::task_end::VerificationCommitUnknown>() => {
            *status = status_after_link_lost_task_end(*status);
            warnings.push(format!("收尾响应不明，不重发或覆盖原提交标记 dbnum={dbnum}。{RECOVERY_NOTE}"));
            return TaskCompletion::Unconfirmed;
        }
        Err(error) if is_link_lost(&error) => {
            *status = status_after_link_lost_task_end(*status);
            warnings.push(format!(
                "任务收尾断链，写入标记未确认 dbnum={dbnum}。{RECOVERY_NOTE}。{error:#}"
            ));
            return TaskCompletion::LinkLost;
        }
        Err(error) => {
            *status = ManualUpdateStatus::Partial;
            warnings.push(format!(
                "任务收尾那一笔未落（模型水位随之未盖） dbnum={dbnum}: {error:#}"
            ));
        }
    }

    let marker_only = TaskEnd {
        dbnum,
        target_sesno,
        data: None,
        target_time: None,
        model: None,
        model_base_sesno: None,
    };
    match commit(marker_only, "写入标记兜底").await {
        Ok(_) => TaskCompletion::MarkerOnly,
        Err(error) => {
            warnings.push(format!(
                "写入标记未收口 dbnum={dbnum}。{RECOVERY_NOTE}。{error:#}"
            ));
            if is_link_lost(&error) {
                TaskCompletion::LinkLost
            } else {
                TaskCompletion::Unconfirmed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sul_db_link::{LinkHandle, LinkLost};

    fn end() -> TaskEnd {
        TaskEnd {
            dbnum: 7935,
            target_sesno: 9,
            target_time: Some("time".into()),
            data: None,
            model: Some(Default::default()),
            model_base_sesno: Some(5),
        }
    }

    fn lost() -> anyhow::Error {
        let (link, manual) = LinkHandle::manual(std::time::Duration::ZERO);
        manual.down();
        LinkLost::from_status(&link.current(), "task_end").into()
    }

    #[tokio::test]
    async fn committed_receipt_never_retries_even_when_the_watermark_is_blocked() {
        for discontinuous in [false, true] {
            let mut calls = 0;
            let mut status = ManualUpdateStatus::Success;
            let mut warnings = Vec::new();
            let outcome = finish(end(), &mut Default::default(), &mut status, &mut warnings, |task, _| {
                calls += 1;
                async move {
                    assert!(task.model.is_some());
                    Ok(TaskEndReceipt {
                        model_watermark_discontinuous: discontinuous,
                        ..Default::default()
                    })
                }
            })
            .await;
            assert_eq!(calls, 1);
            assert!(outcome.committed() && outcome.can_read_verdict());
            assert_eq!(outcome.can_clear_handoff(), !discontinuous);
            assert_eq!(
                status,
                if discontinuous {
                    ManualUpdateStatus::Partial
                } else {
                    ManualUpdateStatus::Success
                }
            );
            assert_eq!(warnings.len(), usize::from(discontinuous));
        }
    }

    #[test]
    fn verification_requires_the_primary_commit_with_or_without_a_model_stamp() {
        use TaskCompletion::*;
        for result in [Committed, ModelStamped] {
            assert!(result.committed());
        }
        for result in [MarkerOnly, LinkLost, Unconfirmed] {
            assert!(!result.committed());
        }
    }

    #[tokio::test]
    async fn only_a_confirmed_stamp_counts_as_model_delivery() {
        for observed in [None, Some(8), Some(9), Some(10)] {
            let mut task = end();
            task.model.as_mut().unwrap().all_roots_ok = true;
            let mut status = ManualUpdateStatus::Success;
            let mut warnings = Vec::new();
            let outcome = finish(task, &mut Default::default(), &mut status, &mut warnings, |_, _| async move {
                Ok(TaskEndReceipt { model_sesno: observed, ..Default::default() })
            }).await;
            if observed.is_some_and(|value| value >= 9) {
                assert_eq!(outcome, TaskCompletion::ModelStamped);
                assert!(outcome.committed() && outcome.can_clear_handoff());
                assert_eq!(status, ManualUpdateStatus::Success);
                assert!(warnings.is_empty());
            } else {
                assert_eq!(outcome, TaskCompletion::WatermarkBlocked);
                assert!(!outcome.can_clear_handoff());
                assert_eq!(status, ManualUpdateStatus::Partial);
                assert_eq!(warnings.len(), 1);
            }
        }
    }

    #[tokio::test]
    async fn ambiguous_verification_commit_does_not_close_the_marker_or_resend() {
        let mut calls = 0;
        let mut status = ManualUpdateStatus::Success;
        let mut warnings = Vec::new();
        let outcome = finish(end(), &mut Default::default(), &mut status, &mut warnings, |_, _| {
            calls += 1;
            std::future::ready(Err(anyhow::Error::new(aios_increment::task_end::VerificationCommitUnknown)))
        }).await;
        assert_eq!(calls, 1);
        assert_eq!(outcome, TaskCompletion::Unconfirmed);
        assert_eq!(status, ManualUpdateStatus::Partial);
    }

    #[tokio::test]
    async fn lost_primary_preserves_failure_and_stops_all_follow_up_io() {
        let mut calls = 0;
        let mut status = ManualUpdateStatus::Failed;
        let mut warnings = Vec::new();
        let outcome = finish(end(), &mut Default::default(), &mut status, &mut warnings, |_, _| {
            calls += 1;
            std::future::ready(Err(lost()))
        })
        .await;
        assert_eq!(calls, 1);
        assert_eq!(status, ManualUpdateStatus::Failed);
        assert_eq!(outcome, TaskCompletion::LinkLost);
        assert!(!outcome.can_clear_handoff() && !outcome.can_read_verdict());
        assert!(warnings[0].contains("整库重新初始化"));
    }

    #[tokio::test]
    async fn fallback_only_closes_the_marker_and_never_releases_handoff() {
        for expected in [
            TaskCompletion::MarkerOnly,
            TaskCompletion::Unconfirmed,
            TaskCompletion::LinkLost,
        ] {
            let mut calls = 0;
            let mut status = ManualUpdateStatus::Success;
            let mut warnings = Vec::new();
            let actual = finish(end(), &mut Default::default(), &mut status, &mut warnings, |task, _| {
                calls += 1;
                let attempt = calls;
                async move {
                    if attempt == 1 {
                        anyhow::bail!("primary");
                    }
                    assert_eq!((task.dbnum, task.target_sesno), (7935, 9));
                    assert!(task.model.is_none() && task.data.is_none());
                    assert!(task.target_time.is_none() && task.model_base_sesno.is_none());
                    match expected {
                        TaskCompletion::MarkerOnly => Ok(TaskEndReceipt::default()),
                        TaskCompletion::LinkLost => Err(lost()),
                        _ => anyhow::bail!("fallback"),
                    }
                }
            })
            .await;
            assert_eq!(calls, 2);
            assert_eq!(actual, expected);
            assert_eq!(status, ManualUpdateStatus::Partial);
            assert!(!actual.can_clear_handoff());
            assert_eq!(
                actual.can_read_verdict(),
                expected != TaskCompletion::LinkLost
            );
            assert!(warnings[0].contains("primary"));
            if expected == TaskCompletion::MarkerOnly {
                assert_eq!(warnings.len(), 1);
            } else {
                assert!(warnings[1].contains("仍为 writing，将整库重新初始化"));
            }
        }
    }
}
