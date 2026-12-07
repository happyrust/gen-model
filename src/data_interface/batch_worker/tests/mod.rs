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
    increment: &crate::data_interface::increment_host::IncrementHost,
    dbnum: u32,
    end_sesno: i32,
    limit: usize,
) -> DataFailureBooking {
    let run = increment.note_whole_library_failure_with_limit(dbnum, end_sesno, "3 根生成失败", limit);
    let (booking, cause) = capped_booking(
        DataFailureBooking::Untouched,
        crate::data_interface::increment_host::BatchIntent::ModelOnly,
        Some(&run),
    );
    if booking == DataFailureBooking::Record {
        let message = whole_library_cap_message(dbnum, run, "3 根生成失败");
        increment.record_batch_failure(
            dbnum,
            end_sesno,
            &message,
            cause,
            crate::data_interface::increment_host::DataPhase::Design,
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

mod part1;
mod part2;
