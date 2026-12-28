use super::*;

fn unit(root: &str, status: UnitGenStatus) -> ModelUnitResult {
    ModelUnitResult {
        dbnum: 8000,
        root_refno: root.into(),
        noun: "EQUI".into(),
        status,
        attempts: 1,
        message: None,
        old_owner: None,
        new_owner: None,
        kind: UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    }
}

/// 一次整库重排败在还会重试的根上之后，`run_one_batch` 收口时做的那几步（记一次、过上限、到上限就记进失败账）。
async fn settle_whole_library_failure(
    increment: &crate::runtime_exec::increment_host::IncrementHost,
    dbnum: u32,
    end_sesno: i32,
    limit: usize,
) -> DataFailureBooking {
    let run = increment.note_whole_library_failure_with_limit(dbnum, end_sesno, "3 根生成失败", limit);
    let (booking, cause) = capped_booking(
        DataFailureBooking::Untouched,
        crate::runtime_exec::increment_host::BatchIntent::ModelOnly,
        Some(&run),
    );
    if booking == DataFailureBooking::Record {
        let message = whole_library_cap_message(dbnum, run, "3 根生成失败");
        increment.record_batch_failure(
            dbnum,
            end_sesno,
            &message,
            cause,
            crate::runtime_exec::increment_host::DataPhase::Design,
        );
    }
    booking
}

fn unit_task(attempts: u32, root_refno: &str) -> UnitTask {
    UnitTask {
        dbnum: 8191,
        root_refno: root_refno.into(),
        noun: "BRAN".into(),
        source_end_sesno: 42,
        attempts,
        old_owner: None,
        new_owner: None,
        transform: None,
        unit_publish: None,
    }
}

fn model_receipt_fixture() -> DataBatchTaskResult {
    DataBatchTaskResult {
        project: "AvevaMarineSample".into(),
        status: ManualUpdateStatus::Success,
        batch: None,
        units: Vec::new(),
        warnings: Vec::new(),
        model_progress: Default::default(),
        model_verdict: Some("in_sync".into()),
        model_caught_up_at: Some("2026-09-05T17:01:43Z".into()),
        remainder_task_id: None,
        source_handoff: None,
        keep_marker: false,
        model_phase: ModelPhase::Skipped,
        rvm_verification: None,
        model_execution: ModelExecution::default(),
        room_recompute: None,
        room_generation_at_start: None,
        room_calculator: None,
        consumed_handoff_generation: None,
    }
}

#[test]
fn verification_and_model_receipts_agree_on_execution_and_commit() {
    let mut result = model_receipt_fixture();
    result.model_execution.planned = Some(Default::default());
    result.model_progress.model_execution = Some(aios_increment::model_completion::ModelExecution::Complete);
    result.model_execution.stamped = true;
    assert!(!result.delivery_confirmed());
    result.model_phase = ModelPhase::Executed;
    assert!(result.delivery_confirmed());
    result.model_execution.planned = None;
    assert!(!result.delivery_confirmed());
    result.model_execution.planned = Some(Default::default());
    result.model_execution.stamped = false;
    assert!(!result.delivery_confirmed());
    result.model_progress.model_scope = Some(aios_increment::model_completion::ModelScope::ExplicitRoots);
    result.model_progress.model_pending_reason = Some(aios_increment::model_completion::ModelPendingReason::WatermarkDiscontinuous);
    assert!(result.delivery_confirmed());
}

#[test]
fn verification_receipt_separates_data_subwindows_and_failed_commits() {
    use crate::increment_verification::{Delivery, Receipt};
    let mut result = model_receipt_fixture();
    let receipt = Receipt {
        site: "fixture".into(), dbnum: 8000, revision: Some(1), end_sesno: Some(727),
        delivery: Delivery::Expected, job_key: Some("test".into()), reason: None,
    };
    let state = |result: &mut DataBatchTaskResult, committed, durable| {
        result.record_verification(receipt.clone(), committed, durable);
        result.rvm_verification.take().unwrap().delivery
    };
    assert_eq!(state(&mut result, true, false), Delivery::Deferred);
    result.model_phase = ModelPhase::Executed;
    assert_eq!(state(&mut result, true, true), Delivery::Partial);
    result.model_execution.planned = Some(Default::default());
    result.model_progress.model_pending_reason = Some(aios_increment::model_completion::ModelPendingReason::WindowRemainder);
    assert_eq!(state(&mut result, false, true), Delivery::Unconfirmed);
    assert_eq!(state(&mut result, true, true), Delivery::Expected);
    assert_eq!(state(&mut result, true, false), Delivery::Partial);
    result.model_progress.model_deferred_roots = Some(1);
    assert_eq!(state(&mut result, true, true), Delivery::Partial);
    result.model_progress = Default::default();
    result.model_progress.model_execution = Some(aios_increment::model_completion::ModelExecution::Complete);
    result.model_execution.stamped = true;
    let skipped = Receipt { job_key: None, ..receipt };
    result.record_verification(skipped, true, true);
    let saved = result.rvm_verification.unwrap();
    assert_eq!(saved.delivery, Delivery::Skipped);
    assert!(saved.reason.is_some());
}

#[test]
fn verification_rejects_a_different_root_and_does_not_credit_deferred_work() {
    use aios_increment::model_completion::ModelExecution as Execution;
    use crate::increment_verification::{Delivery, Receipt};
    use crate::runtime_exec::batch_types::FrozenModelRoots;

    let mut result = model_receipt_fixture();
    result.model_phase = ModelPhase::Executed;
    result.model_execution.planned = Some(FrozenModelRoots::new([(8000, "24384/1".into())]));
    result.model_execution.stamped = true;
    result.model_progress.model_execution = Some(Execution::Complete);
    let classify = |r: &mut DataBatchTaskResult| {
        let ticket = Receipt {
            site: "fixture".into(), dbnum: 8000, revision: Some(1), end_sesno: Some(727),
            delivery: Delivery::Expected, job_key: Some("test".into()), reason: None,
        };
        r.record_verification(ticket, true, true);
        r.rvm_verification.take().unwrap().delivery
    };
    result.units = vec![unit("24384/2", UnitGenStatus::Generated)];
    assert_eq!(classify(&mut result), Delivery::Partial);
    result.units = vec![unit("24384/1", UnitGenStatus::Generated)];
    assert_eq!(classify(&mut result), Delivery::Expected);
    result.model_progress.model_execution = Some(Execution::Deferred);
    assert_eq!(classify(&mut result), Delivery::Deferred);
    result.model_progress.model_execution = Some(Execution::Complete);
    result.keep_marker = true;
    assert_eq!(classify(&mut result), Delivery::Partial);
}

mod part1;
mod part2;
