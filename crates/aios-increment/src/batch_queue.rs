use crate::phase::DataPhase;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchState {
    Queued,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchIntent {
    ApplyWindow,
    Reinitialize,
    ModelOnly,
}

impl BatchIntent {
    /// ModelOnly 未指定起点也表示整库。普通数据窗的 None 表示没有附加模型请求。
    pub(crate) fn model_floor(self, floor: Option<i32>) -> Option<i32> {
        match self {
            Self::ModelOnly => Some(floor.unwrap_or(0).max(0)),
            Self::Reinitialize | Self::ApplyWindow => floor.map(|v| v.max(0)),
        }
    }

    /// 只有显式合入的模型请求能把普通数据窗提升为整库重算。
    /// 模型水位表中尚未建模的 0 不在这里参与判断。
    pub fn requests_full_model(self, model_start_sesno: Option<i32>) -> bool {
        match self {
            Self::ModelOnly => model_start_sesno.is_none_or(|floor| floor <= 0),
            Self::Reinitialize | Self::ApplyWindow => model_start_sesno.is_some_and(|floor| floor <= 0),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApplyWindow => "apply_window",
            Self::Reinitialize => "reinitialize",
            Self::ModelOnly => "model_only",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataBatch {
    pub dbnum: u32,
    pub phase: DataPhase,
    pub epoch_id: u64,
    pub db_type: String,
    pub intent: BatchIntent,
    pub model_start_sesno: Option<i32>,
    pub start_sesno: i32,
    pub end_sesno: i32,
    pub previous_observed_sesno: i32,
    pub state: BatchState,
    pub held: bool,
    pub reinit_requested: bool,
    pub startup_essential: bool,
    pub startup_room: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    New,
    Merged,
    AlreadyCovered,
    BehindRunning,
}

pub(crate) fn earliest_floor(left: Option<i32>, right: Option<i32>) -> Option<i32> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

fn covers(start_sesno: i32, end_sesno: i32) -> bool {
    start_sesno <= end_sesno
}

#[allow(clippy::too_many_arguments)]
pub fn enqueue(
    queue: &mut Vec<DataBatch>,
    dbnum: u32,
    db_type: &str,
    applied_sesno: i32,
    file_latest_sesno: i32,
    previous_observed_sesno: i32,
    model_start_sesno: Option<i32>,
    hold: bool,
    intent: BatchIntent,
    reinit_requested: bool,
    phase: DataPhase,
    epoch_id: u64,
) -> Enqueued {
    let reinit_requested = reinit_requested && intent == BatchIntent::Reinitialize;
    let model_start_sesno = intent.model_floor(model_start_sesno);
    let running_end = queue
        .iter()
        .find(|b| b.dbnum == dbnum && b.state == BatchState::Running)
        .map(|b| b.end_sesno);
    if let Some(queued) = queue
        .iter_mut()
        .find(|b| b.dbnum == dbnum && b.state == BatchState::Queued)
    {
        let previous_model_start = queued.model_start_sesno;
        if !hold || queued.startup_room {
            queued.held = false;
        }
        // 模型请求的零轮次不能改写数据阶段，旧轮次余量不能覆盖新的登记。
        // A duplicate scan of the data already in flight must not attach
        // its epoch to the deferred model half. New data still joins normally.
        let covered_data = intent == BatchIntent::ApplyWindow
            && queued.intent == BatchIntent::ModelOnly
            && applied_sesno.max(running_end.unwrap_or(applied_sesno))
                >= queued.end_sesno.max(file_latest_sesno);
        if !covered_data
            && (epoch_id > queued.epoch_id
                || (epoch_id == queued.epoch_id
                    && (epoch_id != 0 || queued.intent == BatchIntent::ModelOnly)))
        {
            queued.phase = phase;
            queued.epoch_id = epoch_id;
        }
        // Preserve earliest baseline observation before subsequent coalescing triggers.
        queued.previous_observed_sesno =
            queued.previous_observed_sesno.min(previous_observed_sesno);
        queued.model_start_sesno = earliest_floor(
            queued.intent.model_floor(previous_model_start),
            model_start_sesno,
        );
        if intent == BatchIntent::Reinitialize {
            let start_sesno = reinitialize_start(file_latest_sesno);
            let changed = previous_model_start != queued.model_start_sesno
                || queued.intent != intent
                || queued.start_sesno != start_sesno
                || queued.end_sesno != file_latest_sesno
                || (reinit_requested && !queued.reinit_requested);
            queued.intent = intent;
            queued.start_sesno = start_sesno;
            queued.end_sesno = file_latest_sesno;
            queued.reinit_requested |= reinit_requested;
            return if changed {
                Enqueued::Merged
            } else {
                Enqueued::AlreadyCovered
            };
        }
        if queued.intent == BatchIntent::Reinitialize {
            if file_latest_sesno > queued.end_sesno {
                queued.start_sesno = reinitialize_start(file_latest_sesno);
                queued.end_sesno = file_latest_sesno;
                return Enqueued::Merged;
            }
            return if previous_model_start != queued.model_start_sesno {
                Enqueued::Merged
            } else {
                Enqueued::AlreadyCovered
            };
        }
        if intent == BatchIntent::ApplyWindow && queued.intent == BatchIntent::ModelOnly {
            let next_start = applied_sesno
                .saturating_add(1)
                .max(running_end.map_or(i32::MIN, |end| end.saturating_add(1)));
            let next_end = queued.end_sesno.max(file_latest_sesno);
            if !covers(next_start, next_end) {
                if let Some(floor) = queued.model_start_sesno {
                    queued.start_sesno = floor.saturating_add(1).min(queued.end_sesno);
                }
                return if previous_model_start != queued.model_start_sesno {
                    Enqueued::Merged
                } else {
                    Enqueued::AlreadyCovered
                };
            }
            queued.intent = BatchIntent::ApplyWindow;
            queued.start_sesno = next_start;
            queued.end_sesno = next_end;
            return Enqueued::Merged;
        }
        if intent == BatchIntent::ModelOnly && queued.intent == BatchIntent::ModelOnly {
            let previous_range = (queued.start_sesno, queued.end_sesno);
            let next_end = queued.end_sesno.max(file_latest_sesno);
            queued.start_sesno = queued
                .model_start_sesno
                .unwrap_or(applied_sesno)
                .saturating_add(1)
                .min(next_end);
            queued.end_sesno = next_end;
            return if previous_range != (queued.start_sesno, queued.end_sesno)
                || previous_model_start != queued.model_start_sesno
            {
                Enqueued::Merged
            } else {
                Enqueued::AlreadyCovered
            };
        }
        // 两种入队顺序都要保留较新的目标会话。
        if file_latest_sesno > queued.end_sesno {
            queued.end_sesno = file_latest_sesno;
            return Enqueued::Merged;
        }
        return if previous_model_start != queued.model_start_sesno {
            Enqueued::Merged
        } else {
            Enqueued::AlreadyCovered
        };
    }

    // 数据窗已经在运行或已提交时，显式的模型范围仍须排在它后面。
    let intent = if intent == BatchIntent::ApplyWindow
        && model_start_sesno.is_some()
        && running_end.unwrap_or(applied_sesno) >= file_latest_sesno
    {
        BatchIntent::ModelOnly
    } else {
        intent
    };
    let effective_end_sesno = if intent == BatchIntent::ModelOnly {
        running_end
            .map(|end| end.max(file_latest_sesno))
            .unwrap_or(file_latest_sesno)
    } else {
        file_latest_sesno
    };

    let (start_sesno, outcome) = match (running_end, intent) {
        (Some(_), BatchIntent::Reinitialize) => (
            reinitialize_start(file_latest_sesno),
            Enqueued::BehindRunning,
        ),
        (None, BatchIntent::Reinitialize) => (reinitialize_start(file_latest_sesno), Enqueued::New),
        (Some(end), BatchIntent::ApplyWindow) => (end.saturating_add(1), Enqueued::BehindRunning),
        (None, BatchIntent::ApplyWindow) => (applied_sesno.saturating_add(1), Enqueued::New),
        (Some(_), BatchIntent::ModelOnly) => (
            model_start_sesno.unwrap_or(applied_sesno).saturating_add(1),
            Enqueued::BehindRunning,
        ),
        (None, BatchIntent::ModelOnly) => (
            model_start_sesno.unwrap_or(applied_sesno).saturating_add(1),
            Enqueued::New,
        ),
    };
    if !covers(start_sesno, effective_end_sesno) {
        return Enqueued::AlreadyCovered;
    }
    queue.push(DataBatch {
        dbnum,
        phase,
        epoch_id,
        db_type: db_type.to_owned(),
        intent,
        model_start_sesno,
        start_sesno,
        end_sesno: effective_end_sesno,
        previous_observed_sesno,
        state: BatchState::Queued,
        held: hold,
        reinit_requested,
        startup_essential: false,
        startup_room: false,
    });
    outcome
}

fn reinitialize_start(file_latest_sesno: i32) -> i32 {
    if file_latest_sesno == 0 { 0 } else { 1 }
}

pub fn is_essential_first_load(batch: &DataBatch) -> bool {
    batch.phase == DataPhase::Meta
        && batch.intent == BatchIntent::ApplyWindow
        && batch.start_sesno == 1
}

pub fn is_manual_meta_reinit(batch: &DataBatch) -> bool {
    batch.phase == DataPhase::Meta
        && batch.intent == BatchIntent::Reinitialize
        && batch.reinit_requested
}

pub fn mark_startup_essential(queue: &mut [DataBatch], dbnum: u32) -> bool {
    let Some(row) = queue
        .iter_mut()
        .find(|b| b.dbnum == dbnum && b.state == BatchState::Queued && b.phase == DataPhase::Meta)
    else {
        return false;
    };
    row.startup_essential = true;
    row.held = false;
    true
}

pub fn is_startup_room(batch: &DataBatch) -> bool {
    batch.startup_room && batch.phase == DataPhase::Design
}

pub fn mark_startup_room(queue: &mut [DataBatch], dbnum: u32) -> bool {
    let Some(row) = queue.iter_mut().find(|b| {
        b.dbnum == dbnum && b.state == BatchState::Queued && b.phase == DataPhase::Design
    }) else {
        return false;
    };
    row.startup_room = true;
    row.held = false;
    true
}

pub fn freeze_next(queue: &mut [DataBatch], paused: bool) -> Option<usize> {
    match freeze_next_concurrent(queue, paused, true, |_| false, |_| true) {
        NextDispatch::Freeze(index) => Some(index),
        NextDispatch::HeadNeedsExclusive | NextDispatch::Idle => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextDispatch {
    Freeze(usize),
    HeadNeedsExclusive,
    Idle,
}

pub fn freeze_next_concurrent(
    queue: &mut [DataBatch],
    paused: bool,
    in_flight_empty: bool,
    is_exclusive: impl Fn(&DataBatch) -> bool,
    is_eligible: impl Fn(&DataBatch) -> bool,
) -> NextDispatch {
    freeze_next_with_pause_exemptions(
        queue,
        paused,
        in_flight_empty,
        is_exclusive,
        is_eligible,
        |_| false,
    )
}

pub fn freeze_next_with_pause_exemptions(
    queue: &mut [DataBatch],
    paused: bool,
    in_flight_empty: bool,
    is_exclusive: impl Fn(&DataBatch) -> bool,
    is_eligible: impl Fn(&DataBatch) -> bool,
    is_pause_exempt: impl Fn(&DataBatch) -> bool,
) -> NextDispatch {
    let running_dbnums: Vec<u32> = queue
        .iter()
        .filter(|b| b.state == BatchState::Running)
        .map(|b| b.dbnum)
        .collect();
    for index in 0..queue.len() {
        if queue[index].state != BatchState::Queued {
            continue;
        }
        if paused && !is_pause_exempt(&queue[index]) {
            continue;
        }
        if queue[index].held || !is_eligible(&queue[index]) {
            continue;
        }
        if running_dbnums.contains(&queue[index].dbnum) {
            continue;
        }
        if is_exclusive(&queue[index]) && !in_flight_empty {
            return NextDispatch::HeadNeedsExclusive;
        }
        queue[index].state = BatchState::Running;
        return NextDispatch::Freeze(index);
    }
    NextDispatch::Idle
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queued(dbnum: u32, start: i32, end: i32) -> DataBatch {
        DataBatch {
            dbnum,
            phase: DataPhase::Design,
            epoch_id: 1,
            db_type: "DESI".to_owned(),
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            start_sesno: start,
            end_sesno: end,
            previous_observed_sesno: start - 1,
            state: BatchState::Queued,
            held: false,
            reinit_requested: false,
            startup_essential: false,
            startup_room: false,
        }
    }

    fn held(dbnum: u32, start: i32, end: i32) -> DataBatch {
        DataBatch {
            held: true,
            ..queued(dbnum, start, end)
        }
    }

    fn live_trigger(
        queue: &mut Vec<DataBatch>,
        dbnum: u32,
        db_type: &str,
        applied_sesno: i32,
        file_latest_sesno: i32,
    ) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            db_type,
            applied_sesno,
            file_latest_sesno,
            applied_sesno,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::of_db_type(db_type),
            1,
        )
    }

    fn sweep(
        queue: &mut Vec<DataBatch>,
        dbnum: u32,
        db_type: &str,
        applied_sesno: i32,
        file_latest_sesno: i32,
    ) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            db_type,
            applied_sesno,
            file_latest_sesno,
            applied_sesno,
            None,
            true,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::of_db_type(db_type),
            1,
        )
    }

    fn reinitialize(queue: &mut Vec<DataBatch>, dbnum: u32, applied: i32, latest: i32) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            "DESI",
            applied,
            latest,
            applied,
            None,
            false,
            BatchIntent::Reinitialize,
            false,
            DataPhase::Design,
            1,
        )
    }

    fn manual_reinitialize(
        queue: &mut Vec<DataBatch>,
        dbnum: u32,
        applied: i32,
        latest: i32,
    ) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            "DESI",
            applied,
            latest,
            applied,
            None,
            false,
            BatchIntent::Reinitialize,
            true,
            DataPhase::Design,
            1,
        )
    }

    fn model_only(queue: &mut Vec<DataBatch>, dbnum: u32, start: i32, target: i32) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            "DESI",
            target,
            target,
            target,
            Some(start),
            false,
            BatchIntent::ModelOnly,
            false,
            DataPhase::Design,
            1,
        )
    }

    #[test]
    fn apply_window_upgrading_queued_model_only_starts_after_running_end() {
        let mut running = queued(7, 100, 120);
        running.intent = BatchIntent::ModelOnly;
        running.model_start_sesno = Some(99);
        running.state = BatchState::Running;
        let mut behind = queued(7, 120, 120);
        behind.intent = BatchIntent::ModelOnly;
        behind.model_start_sesno = Some(120);
        let mut queue = vec![running, behind];

        live_trigger(&mut queue, 7, "DESI", 99, 130);

        let row = queue
            .iter()
            .find(|b| b.state == BatchState::Queued)
            .unwrap();
        assert_eq!(row.intent, BatchIntent::ApplyWindow);
        assert_eq!((row.start_sesno, row.end_sesno), (121, 130));
    }

    #[test]
    fn phase_barrier_selects_meta_even_when_design_was_discovered_first() {
        let design = queued(8000, 2, 4);
        let mut catalogue = queued(7000, 1, 3);
        catalogue.phase = DataPhase::Catalogue;
        catalogue.db_type = "CATA".into();
        let mut meta = queued(8191, 1, 1);
        meta.phase = DataPhase::Meta;
        meta.db_type = "SYST".into();
        let mut queue = vec![design, catalogue, meta];
        let dispatch = freeze_next_concurrent(
            &mut queue,
            false,
            true,
            |batch| batch.phase != DataPhase::Design,
            |batch| batch.phase == DataPhase::Meta,
        );
        assert_eq!(dispatch, NextDispatch::Freeze(2));
        assert_eq!(queue[2].state, BatchState::Running);
        assert_eq!(queue[0].state, BatchState::Queued);
        assert_eq!(queue[1].state, BatchState::Queued);
    }

    #[test]
    fn a_manual_reinitialize_request_survives_merges_and_only_rides_the_reinitialize_intent() {
        let mut queue = Vec::new();
        assert_eq!(manual_reinitialize(&mut queue, 7997, 42, 50), Enqueued::New);
        assert!(queue[0].reinit_requested);
        assert_eq!(reinitialize(&mut queue, 7997, 42, 50), Enqueued::AlreadyCovered);
        assert!(queue[0].reinit_requested);
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 42, 53), Enqueued::Merged);
        assert_eq!(queue[0].intent, BatchIntent::Reinitialize);
        assert!(queue[0].reinit_requested);

        let mut auto_first = Vec::new();
        assert_eq!(reinitialize(&mut auto_first, 8000, 20, 26), Enqueued::New);
        assert!(!auto_first[0].reinit_requested);
        assert_eq!(manual_reinitialize(&mut auto_first, 8000, 20, 26), Enqueued::Merged);
        assert!(auto_first[0].reinit_requested);
        assert_eq!(manual_reinitialize(&mut auto_first, 8000, 20, 26), Enqueued::AlreadyCovered);

        let mut plain = Vec::new();
        assert_eq!(
            enqueue(
                &mut plain,
                7998,
                "DESI",
                10,
                12,
                10,
                None,
                false,
                BatchIntent::ApplyWindow,
                true,
                DataPhase::Design,
                1,
            ),
            Enqueued::New
        );
        assert!(!plain[0].reinit_requested);

        let mut behind = vec![DataBatch {
            state: BatchState::Running,
            ..queued(7999, 1, 50)
        }];
        assert_eq!(manual_reinitialize(&mut behind, 7999, 42, 50), Enqueued::BehindRunning);
        assert!(behind[1].reinit_requested);
    }

    #[test]
    fn mixed_intents_preserve_the_earliest_model_gap() {
        let mut model_then_data = Vec::new();
        assert_eq!(model_only(&mut model_then_data, 7997, 4, 10), Enqueued::New);
        assert_eq!(live_trigger(&mut model_then_data, 7997, "DESI", 8, 12), Enqueued::Merged);
        assert_eq!(model_then_data[0].intent, BatchIntent::ApplyWindow);
        assert_eq!(model_then_data[0].model_start_sesno, Some(4));
        assert_eq!((model_then_data[0].start_sesno, model_then_data[0].end_sesno), (9, 12));

        let mut data_then_model = Vec::new();
        live_trigger(&mut data_then_model, 7997, "DESI", 8, 12);
        assert_eq!(model_only(&mut data_then_model, 7997, 3, 8), Enqueued::Merged);
        assert_eq!(data_then_model[0].intent, BatchIntent::ApplyWindow);
        assert_eq!(data_then_model[0].model_start_sesno, Some(3));
        assert_eq!((data_then_model[0].start_sesno, data_then_model[0].end_sesno), (9, 12));
    }

    #[test]
    fn mixed_requests_keep_the_later_target_in_both_orders() {
        let mut first = Vec::new();
        live_trigger(&mut first, 7997, "DESI", 10, 12);
        assert_eq!(model_only(&mut first, 7997, 0, 15), Enqueued::Merged);
        let mut second = Vec::new();
        model_only(&mut second, 7997, 0, 15);
        live_trigger(&mut second, 7997, "DESI", 10, 12);
        assert_eq!(first, second);
        assert_eq!((first[0].start_sesno, first[0].end_sesno), (11, 15));
        assert_eq!(first[0].model_start_sesno, Some(0));
    }

    #[test]
    fn reinitialize_keeps_the_independent_model_floor() {
        let mut queue = Vec::new();
        model_only(&mut queue, 7997, 7, 10);
        assert_eq!(reinitialize(&mut queue, 7997, 10, 12), Enqueued::Merged);
        assert_eq!(queue[0].intent, BatchIntent::Reinitialize);
        assert_eq!(queue[0].model_start_sesno, Some(7));
        assert_eq!((queue[0].start_sesno, queue[0].end_sesno), (1, 12));
    }

    #[test]
    fn a_running_target_is_frozen_and_reinitialize_stays_isolated() {
        let mut queue = Vec::new();
        live_trigger(&mut queue, 7997, "DESI", 0, 10);
        assert_eq!(freeze_next(&mut queue, false), Some(0));
        assert_eq!(model_only(&mut queue, 7997, 2, 10), Enqueued::BehindRunning);
        assert_eq!((queue[1].start_sesno, queue[1].end_sesno), (3, 10));

        let mut q2 = Vec::new();
        live_trigger(&mut q2, 8000, "DESI", 432, 438);
        assert_eq!(freeze_next(&mut q2, false), Some(0));
        assert_eq!(model_only(&mut q2, 8000, 432, 434), Enqueued::BehindRunning);
        assert_eq!((q2[1].start_sesno, q2[1].end_sesno), (433, 438));

        let mut q3 = Vec::new();
        live_trigger(&mut q3, 7997, "DESI", 8, 12);
        live_trigger(&mut q3, 8000, "DESI", 20, 30);
        assert_eq!(reinitialize(&mut q3, 7997, 10, 14), Enqueued::Merged);
        assert_eq!(q3[1], queued(8000, 21, 30));
    }

    #[test]
    fn reinitialize_reaches_zero_promotes_queued_and_survives_running() {
        let mut zero = Vec::new();
        assert_eq!(reinitialize(&mut zero, 7997, 42, 0), Enqueued::New);
        assert_eq!((zero[0].start_sesno, zero[0].end_sesno), (0, 0));

        let mut promoted = vec![queued(7997, 43, 50)];
        assert_eq!(reinitialize(&mut promoted, 7997, 42, 7), Enqueued::Merged);
        assert_eq!((promoted[0].start_sesno, promoted[0].end_sesno), (1, 7));

        let mut behind = vec![DataBatch {
            state: BatchState::Running,
            ..queued(7997, 1, 50)
        }];
        assert_eq!(reinitialize(&mut behind, 7997, 42, 0), Enqueued::BehindRunning);
        assert_eq!((behind[1].start_sesno, behind[1].end_sesno), (0, 0));
    }

    #[test]
    fn baseline_merge_and_two_row_cap_invariants() {
        let mut queue = Vec::new();
        enqueue(&mut queue, 7997, "DESI", 1023, 1034, 1030, None, false, BatchIntent::ApplyWindow, false, DataPhase::Design, 1);
        enqueue(&mut queue, 7997, "DESI", 1023, 1041, 1034, None, false, BatchIntent::ApplyWindow, false, DataPhase::Design, 1);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].end_sesno, 1041);
        assert_eq!(queue[0].previous_observed_sesno, 1030);
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1030), Enqueued::AlreadyCovered);

        freeze_next(&mut queue, false).unwrap();
        for target in [1044, 1050, 1051] {
            live_trigger(&mut queue, 7997, "DESI", 1023, target);
        }
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[1].end_sesno, 1051);
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1030), Enqueued::AlreadyCovered);

        let mut empty = Vec::new();
        assert_eq!(live_trigger(&mut empty, 7997, "DESI", 1034, 1034), Enqueued::AlreadyCovered);
        assert!(empty.is_empty());
    }

    #[test]
    fn concurrent_dispatch_held_and_pause_exemptions() {
        let mut queue = vec![queued(7997, 1024, 1038), queued(8000, 812, 830)];
        assert_eq!(freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true), NextDispatch::Freeze(0));
        live_trigger(&mut queue, 7997, "DESI", 1023, 1041);
        assert_eq!(freeze_next_concurrent(&mut queue, false, false, |_| false, |_| true), NextDispatch::Freeze(1));
        assert_eq!(freeze_next_concurrent(&mut queue, false, false, |_| false, |_| true), NextDispatch::Idle);

        let is_syst = |b: &DataBatch| b.db_type == "SYST";
        let mut excl = vec![
            DataBatch {
                phase: DataPhase::Meta,
                db_type: "SYST".into(),
                ..queued(8191, 5, 9)
            },
            queued(7997, 1024, 1038),
        ];
        assert_eq!(freeze_next_concurrent(&mut excl, false, false, is_syst, |_| true), NextDispatch::HeadNeedsExclusive);
        assert_eq!(freeze_next_concurrent(&mut excl, false, true, is_syst, |_| true), NextDispatch::Freeze(0));

        let mut swept = Vec::new();
        sweep(&mut swept, 7997, "DESI", 102, 132);
        live_trigger(&mut swept, 8000, "DESI", 34, 40);
        assert_eq!(freeze_next_concurrent(&mut swept, false, true, |_| false, |_| true), NextDispatch::Freeze(1));
        live_trigger(&mut swept, 7997, "DESI", 102, 132);
        assert!(!swept[0].held);
        sweep(&mut swept, 7997, "DESI", 102, 140);
        assert!(!swept[0].held);
        assert_eq!(swept[0].end_sesno, 140);
    }

    #[test]
    fn essential_and_startup_room_and_pause_exemptions() {
        let meta = |start: i32, end: i32| DataBatch {
            phase: DataPhase::Meta,
            db_type: "SYST".into(),
            ..queued(8191, start, end)
        };
        assert!(is_essential_first_load(&meta(1, 1512)));
        assert!(!is_essential_first_load(&meta(1457, 1512)));
        assert!(!is_essential_first_load(&DataBatch {
            intent: BatchIntent::Reinitialize,
            ..meta(1, 1512)
        }));
        assert!(!is_essential_first_load(&queued(8000, 1, 40)));

        let meta_reinit = |requested: bool| DataBatch {
            phase: DataPhase::Meta,
            db_type: "SYST".into(),
            intent: BatchIntent::Reinitialize,
            reinit_requested: requested,
            ..queued(8191, 1, 1512)
        };
        assert!(is_manual_meta_reinit(&meta_reinit(true)));
        assert!(!is_manual_meta_reinit(&meta_reinit(false)));

        let mut queue = vec![
            DataBatch { phase: DataPhase::Meta, db_type: "SYST".into(), ..held(8191, 1457, 1512) },
            held(7997, 0, 50),
        ];
        assert!(mark_startup_essential(&mut queue, 8191));
        assert!(!mark_startup_essential(&mut queue, 7997));
        assert!(!mark_startup_room(&mut queue, 8191));
        assert!(mark_startup_room(&mut queue, 7997));
        assert!(is_startup_room(&queue[1]));

        let mut paused = vec![queued(7997, 1, 92), queued(8000, 1, 40)];
        assert_eq!(
            freeze_next_with_pause_exemptions(&mut paused, true, true, |_| false, |_| true, |b| b.dbnum == 8000),
            NextDispatch::Freeze(1)
        );
        assert_eq!(
            freeze_next_with_pause_exemptions(&mut paused, false, true, |_| false, |_| true, |_| unreachable!()),
            NextDispatch::Freeze(0)
        );
    }

    #[test]
    fn targeted_model_only_coalescing_at_same_end_never_inverts_range() {
        let mut queue = vec![DataBatch {
            dbnum: 8301,
            phase: DataPhase::Design,
            epoch_id: 0,
            db_type: "DESI".into(),
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(330),
            start_sesno: 330,
            end_sesno: 330,
            previous_observed_sesno: 330,
            state: BatchState::Queued,
            held: false,
            reinit_requested: false,
            startup_essential: false,
            startup_room: false,
        }];
        let outcome = enqueue(
            &mut queue,
            8301,
            "DESI",
            330,
            330,
            330,
            Some(330),
            false,
            BatchIntent::ModelOnly,
            false,
            DataPhase::Design,
            0,
        );
        assert_eq!(outcome, Enqueued::AlreadyCovered);
        assert_eq!(queue[0].start_sesno, 330);
        assert_eq!(queue[0].end_sesno, 330);
        assert!(queue[0].start_sesno <= queue[0].end_sesno);
    }

    #[test]
    fn stale_apply_window_does_not_upgrade_queued_model_only_into_inverted_range() {
        let mut queue = vec![DataBatch {
            dbnum: 8301,
            phase: DataPhase::Design,
            epoch_id: 0,
            db_type: "DESI".into(),
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(319),
            start_sesno: 320,
            end_sesno: 330,
            previous_observed_sesno: 330,
            state: BatchState::Queued,
            held: false,
            reinit_requested: false,
            startup_essential: false,
            startup_room: false,
        }];
        let outcome = enqueue(
            &mut queue,
            8301,
            "DESI",
            330,
            330,
            330,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Design,
            0,
        );
        assert_eq!(outcome, Enqueued::AlreadyCovered);
        assert_eq!(queue[0].intent, BatchIntent::ModelOnly);
        assert_eq!(queue[0].start_sesno, 320);
        assert_eq!(queue[0].end_sesno, 330);
    }
}
