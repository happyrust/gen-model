//! 只有实际执行且覆盖了计划的模型任务才能申请推进水位。
//! 任务是否履约和整库是否追平分别报告。
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelScope {
    ExplicitRoots,
    Window,
    WholeLibrary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelExecution {
    Deferred,
    Complete,
    Incomplete,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPendingReason {
    Disabled,
    TypeRestricted,
    DataNotApplied,
    WindowRemainder,
    RootFailure,
    NotDurable,
    RoomFailure,
    HandoffPending,
    BlockedByData,
    WatermarkDiscontinuous,
    CommitUnconfirmed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProgress {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_scope: Option<ModelScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_execution: Option<ModelExecution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_watermark_advanced: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_deferred_roots: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_pending_reason: Option<ModelPendingReason>,
}

#[derive(Default, Debug)]
pub struct ModelWork {
    pub executed: bool,
    pub planned: usize,
    pub generated: usize,
    pub deferred: usize,
    pub failed: bool,
    pub pending: Option<ModelPendingReason>,
}

impl ModelWork {
    pub fn evaluate(&self, scope: ModelScope, durable: bool, rooms_ok: bool) -> ModelProgress {
        use ModelPendingReason::*;
        let (execution, reason) = if !self.executed {
            (ModelExecution::Deferred, self.pending.or(Some(Disabled)))
        } else if !durable {
            (ModelExecution::Failed, Some(NotDurable))
        } else if !rooms_ok {
            (ModelExecution::Failed, Some(RoomFailure))
        } else if self.failed || self.generated != self.planned {
            (ModelExecution::Failed, Some(RootFailure))
        } else if let Some(reason) = self.pending {
            (ModelExecution::Incomplete, Some(reason))
        } else if self.deferred > 0 {
            (ModelExecution::Incomplete, Some(TypeRestricted))
        } else {
            (ModelExecution::Complete, None)
        };
        ModelProgress {
            model_scope: Some(scope),
            model_execution: Some(execution),
            model_watermark_advanced: Some(false),
            model_deferred_roots: Some(self.deferred),
            model_pending_reason: reason,
        }
    }
}

impl ModelProgress {
    pub fn complete(&self) -> bool {
        self.model_execution == Some(ModelExecution::Complete)
    }

    pub fn requires_watermark(&self) -> bool {
        self.model_scope != Some(ModelScope::ExplicitRoots)
    }

    /// 指定根全部落盘后可以单独交付。整库水位被拒仍需披露，交接也要保留。
    pub fn explicit_delivery_without_stamp(&self) -> bool {
        use ModelPendingReason::*;
        self.complete()
            && !self.requires_watermark()
            && matches!(self.model_pending_reason, Some(BlockedByData | WatermarkDiscontinuous))
    }

    pub fn waiting_for_input(&self) -> bool {
        use ModelPendingReason::*;
        matches!(
            self.model_pending_reason,
            Some(Disabled | TypeRestricted | BlockedByData | WatermarkDiscontinuous)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_verified_empty_plan_can_stamp_without_roots() {
        let mut work = ModelWork::default();
        let check = |work: &ModelWork| work.evaluate(ModelScope::Window, true, true);
        assert_eq!(
            check(&work).model_pending_reason,
            Some(ModelPendingReason::Disabled)
        );
        work.executed = true;
        assert!(check(&work).complete());
        work.deferred = 1;
        assert_eq!(
            check(&work).model_pending_reason,
            Some(ModelPendingReason::TypeRestricted)
        );
        work.planned = 1;
        assert_eq!(check(&work).model_execution, Some(ModelExecution::Failed));
        work.generated = 1;
        assert!(!check(&work).complete());
        work.deferred = 0;
        assert!(
            !work
                .evaluate(ModelScope::WholeLibrary, false, true)
                .complete()
        );
        assert!(
            !work
                .evaluate(ModelScope::WholeLibrary, true, false)
                .complete()
        );
        assert!(check(&work).complete());
    }

    #[test]
    fn absent_fields_are_compatible_with_old_receipts() {
        let progress: ModelProgress = serde_json::from_str("{}").unwrap();
        assert_eq!(serde_json::to_string(&progress).unwrap(), "{}");
        assert!(!progress.complete());
    }
}
