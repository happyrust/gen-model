//! 数据批次队列的合并与冻结规则（ADR-011 §5 / §6）。
//! 这里只有纯逻辑：一条数据批次长什么样、一次新触发落在已有队列上会怎样、下一条该取谁。
//! **「同一 dbnum 排队中合并、运行中冻结」是领域规则，不是 HTTP 层的事**——手动触发与

/// 队列项的两种活着的状态。终态不留在队列里，它们进任务注册表的历史。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchState {
    Queued,
    Running,
}

/// 数据批次的执行意图。普通窗口由会话号覆盖关系合并；重建是控制意图，不能被
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchIntent {
    ApplyWindow,
    Reinitialize,
    ModelOnly,
}

impl BatchIntent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApplyWindow => "apply_window",
            Self::Reinitialize => "reinitialize",
            Self::ModelOnly => "model_only",
        }
    }
}

/// 一个 dbnum 在一个会话号区间上的一次数据应用——词表里的「数据批次」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataBatch {
    pub dbnum: u32,
    pub phase: crate::data_interface::initialization_phase::DataPhase,
    pub epoch_id: u64,
    pub db_type: String,
    pub intent: BatchIntent,
    /// Earliest model-completion watermark that this Task must recover from.
    pub model_start_sesno: Option<i32>,
    /// 闭区间左端，等于入队时的水位 + 1。
    pub start_sesno: i32,
    /// 闭区间右端。**排队期间它是「入队时观察到的预期上界」，不是冻结值**——
    pub end_sesno: i32,
    /// `merged_sesnos` 的基线：本次触发**登记观察之前**的上一次扫描观察值
    pub previous_observed_sesno: i32,
    pub state: BatchState,
    /// 挂起：入了队、占着位、但**不派发**，等这个 dbnum 真的来一次增量再放行。
    /// 只有重扫（启动重建队列、范围刷新、共享盘补挂）排出来的行会挂起，而且只在
    /// `startup_autorun` 关着时。它兑现的是「启动不自动跑积压，增量触发了再跑」：
    /// 放行不需要单独一步：同 dbnum 的下一次真实触发会并进这一行（见
    pub held: bool,
    /// 人工「重新解析」（`POST /dbnums/{dbnum}/data/reinitialize`，2026-09-10 重新计算契约 C2）：
    /// 这条 `Reinitialize` 行是**人要求**清库重建的，不是回退检测排出来的。它一路带到冻结点，
    /// `execute_one_dbnum` 据它把清库规则多认一种触发源（人工 ∧ 无身份歧义 → 清库）；
    /// 回退那一种照旧不靠它。合并时 OR：人说过的话不因为后来的自动触发被冲掉。
    /// 只对 `Reinitialize` 有意义，其余意图恒 `false`。
    pub reinit_requested: bool,
    /// 启动必做（ADR-110）：站点启动那一轮排出来的必备数据库（Meta）行——启动的「必备数据」那一步出结论之前，
    /// 开关，也不看 `startup_autorun`。后来的触发并进这一行时不动它；出了结论以后新排的行不带，照原来的规矩
    /// （首载放行、人工重新初始化放行、增量窗口听开关）。
    pub startup_essential: bool,
    /// 启动房间初始化：站点配置了房间时，含房设计库（`room_dbnums`）在启动期间必须将其
    /// `pe`、属性与三维模型完整落库（[`mark_startup_room`]）。带着它的行不挂起，队列暂停时
    pub startup_room: bool,
}

/// 一次入队的落点。调用方拿它写日志或发事件，不必自己再判一遍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    /// 队列里没有这个 dbnum，新排一条。
    New,
    /// 并进已排队的那条，只把目标会话号推高（词表里的「并入会话」）。
    Merged,
    /// 已排队的那条已经覆盖了这次触发，什么都不用做。
    AlreadyCovered,
    /// 正在跑的那条已经冻结，另起一条排在它后面。
    BehindRunning,
}

/// 一条队列行的会话区间恒为非空：`start_sesno <= end_sesno`。
fn covers(start_sesno: i32, end_sesno: i32) -> bool { start_sesno <= end_sesno }

/// 把一次「dbnum 的文件会话号到了 `file_latest_sesno`」的发现放进队列。
/// `applied_sesno` 是当前水位，只在真的要新排一条时用来定左端。
/// 三条规则，顺序不能换：
/// 1. 同 dbnum 已有排队项 → 合并，**只推高不降低**；
/// 2. 否则同 dbnum 正在跑 → 那条已冻结，新排一条接在它的右端之后；
/// 因此同一个 dbnum 在队列里**最多占两行**（一行运行中、一行排队中），
/// `reinit_requested` 只随 `Reinitialize` 意图有意义（见 [`DataBatch::reinit_requested`]）：
/// 并进已排队的重建行时 OR 上去，第一次翻成真算一次 `Merged`（面板与回执要看见它）。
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
    phase: crate::data_interface::initialization_phase::DataPhase,
    epoch_id: u64,
) -> Enqueued {
    let reinit_requested = reinit_requested && intent == BatchIntent::Reinitialize;
    if let Some(queued) = queue
        .iter_mut()
        .find(|b| b.dbnum == dbnum && b.state == BatchState::Queued)
    {
        let previous_model_start = queued.model_start_sesno;
        if !hold || queued.startup_room {
            queued.held = false;
        }
        queued.phase = phase;
        queued.epoch_id = epoch_id;
        // 基线只认最早的那次观察：并入的触发都发生在首次入队之后，它们的
        queued.previous_observed_sesno =
            queued.previous_observed_sesno.min(previous_observed_sesno);
        queued.model_start_sesno = match (queued.model_start_sesno, model_start_sesno) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (left, right) => left.or(right),
        };
        if intent == BatchIntent::Reinitialize {
            let start_sesno = reinitialize_start(file_latest_sesno);
            let changed = queued.intent != intent
                || queued.start_sesno != start_sesno
                || queued.end_sesno != file_latest_sesno
                || (reinit_requested && !queued.reinit_requested);
            queued.intent = intent;
            queued.model_start_sesno = Some(0);
            queued.start_sesno = start_sesno;
            queued.end_sesno = file_latest_sesno;
            queued.reinit_requested |= reinit_requested;
            return if changed {
                Enqueued::Merged
            } else {
                Enqueued::AlreadyCovered
            };
        }
        // 重建已经排队时，后来的普通保存只更新它观察到的文件右端，不得把控制
        // 意图降回普通窗口；冻结点仍会按最新文件身份重新裁决。
        if queued.intent == BatchIntent::Reinitialize {
            if file_latest_sesno > queued.end_sesno {
                queued.start_sesno = reinitialize_start(file_latest_sesno);
                queued.end_sesno = file_latest_sesno;
                return Enqueued::Merged;
            }
            return Enqueued::AlreadyCovered;
        }
        if intent == BatchIntent::ApplyWindow && queued.intent == BatchIntent::ModelOnly {
            queued.intent = BatchIntent::ApplyWindow;
            queued.start_sesno = applied_sesno + 1;
            queued.end_sesno = queued.end_sesno.max(file_latest_sesno);
            return Enqueued::Merged;
        }
        if intent == BatchIntent::ModelOnly {
            if queued.intent == BatchIntent::ModelOnly {
                let previous_range = (queued.start_sesno, queued.end_sesno);
                queued.start_sesno = queued
                    .model_start_sesno
                    .unwrap_or(applied_sesno)
                    .saturating_add(1);
                queued.end_sesno = queued.end_sesno.max(file_latest_sesno);
                return if previous_range != (queued.start_sesno, queued.end_sesno)
                    || previous_model_start != queued.model_start_sesno
                {
                    Enqueued::Merged
                } else {
                    Enqueued::AlreadyCovered
                };
            }
            return if previous_model_start != queued.model_start_sesno {
                Enqueued::Merged
            } else {
                Enqueued::AlreadyCovered
            };
        }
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

    let running_end = queue
        .iter()
        .find(|b| b.dbnum == dbnum && b.state == BatchState::Running)
        .map(|b| b.end_sesno);
    // A model recovery discovered while a newer data task is running must target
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
        (Some(end), BatchIntent::ApplyWindow) => (end + 1, Enqueued::BehindRunning),
        (None, BatchIntent::ApplyWindow) => (applied_sesno + 1, Enqueued::New),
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
        model_start_sesno: if intent == BatchIntent::Reinitialize {
            Some(0)
        } else {
            model_start_sesno
        },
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

/// Meta 库（SYST / DICT / COMM / MISC / GLB / GLOB）从没应用过的首载窗口（ADR-107）：队列暂停时照样出队。
/// 普通窗口的左端恒为入队时的水位 + 1，左端为 1 就是水位 0；初始化过的库的增量窗口与回退重建
/// （`Reinitialize`）都不算，仍听暂停。
pub fn is_essential_first_load(batch: &DataBatch) -> bool {
    batch.phase == crate::data_interface::initialization_phase::DataPhase::Meta
        && batch.intent == BatchIntent::ApplyWindow
        && batch.start_sesno == 1
}

/// 人工点名的 Meta 库重新解析（ADR-108，部署面板「项目管理」页）：队列暂停时照样出队。
/// 回退检测排出来的 `Reinitialize`（`reinit_requested = false`）与设计库的人工重新解析都不算，仍听暂停。
pub fn is_manual_meta_reinit(batch: &DataBatch) -> bool {
    batch.phase == crate::data_interface::initialization_phase::DataPhase::Meta
        && batch.intent == BatchIntent::Reinitialize
        && batch.reinit_requested
}

/// 把这个库排队中的那一行标成「启动必做」并放行它的挂起（ADR-110，见 [`DataBatch::startup_essential`]）。
pub fn mark_startup_essential(queue: &mut [DataBatch], dbnum: u32) -> bool {
    let Some(row) = queue.iter_mut().find(|b| {
        b.dbnum == dbnum
            && b.state == BatchState::Queued
            && b.phase == crate::data_interface::initialization_phase::DataPhase::Meta
    }) else {
        return false;
    };
    row.startup_essential = true;
    row.held = false;
    true
}

/// 含房设计库是否标记为启动期必做落库（[`DataBatch::startup_room`]）。
pub fn is_startup_room(batch: &DataBatch) -> bool {
    batch.startup_room
        && batch.phase == crate::data_interface::initialization_phase::DataPhase::Design
}

/// 把这个库排队中的那一行标成「启动房间落库」并放行它的挂起（只认 `Design` 相排队行）。
pub fn mark_startup_room(queue: &mut [DataBatch], dbnum: u32) -> bool {
    let Some(row) = queue.iter_mut().find(|b| {
        b.dbnum == dbnum
            && b.state == BatchState::Queued
            && b.phase == crate::data_interface::initialization_phase::DataPhase::Design
    }) else {
        return false;
    };
    row.startup_room = true;
    row.held = false;
    true
}

/// FIFO 出队并冻结：取最早入队的那条排队项，转 `Running`，返回它的下标。
pub fn freeze_next(queue: &mut [DataBatch], paused: bool) -> Option<usize> {
    match freeze_next_concurrent(queue, paused, true, |_| false, |_| true) {
        NextDispatch::Freeze(index) => Some(index),
        NextDispatch::HeadNeedsExclusive | NextDispatch::Idle => None,
    }
}

/// 并发派发时一次出队判定的结果（ADR-011 2026-08-09 修订）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextDispatch {
    /// 冻结了下标处的排队行，可以派发。
    Freeze(usize),
    /// FIFO 首个可跑行要求独占，但还有在飞批次：不越过它派发后面的行，
    HeadNeedsExclusive,
    /// 没有可派发的排队行（空队列 / 暂停 / 可跑行的 dbnum 都还在跑）。
    Idle,
}

/// 并发口径的 FIFO 出队并冻结（ADR-011 2026-08-09 修订）。
/// 1. **同 dbnum 恒串行**：dbnum 已有运行中行的排队行（BehindRunning 排出来的）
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

/// [`freeze_next_concurrent`] 加一条暂停时的例外（Spec 041：人确认后节点带出的入库批次）。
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
        if is_exclusive(&queue[index]) {
            if !in_flight_empty {
                return NextDispatch::HeadNeedsExclusive;
            }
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
            phase: crate::data_interface::initialization_phase::DataPhase::Design,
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
        DataBatch { held: true,..queued(dbnum, start, end) }
    }

    #[test]
    fn phase_barrier_selects_meta_even_when_design_was_discovered_first() {
        let mut design = queued(8000, 2, 4);
        design.phase = crate::data_interface::initialization_phase::DataPhase::Design;
        let mut catalogue = queued(7000, 1, 3);
        catalogue.phase = crate::data_interface::initialization_phase::DataPhase::Catalogue;
        catalogue.db_type = "CATA".into();
        let mut meta = queued(8191, 1, 1);
        meta.phase = crate::data_interface::initialization_phase::DataPhase::Meta;
        meta.db_type = "SYST".into();
        let mut queue = vec![design, catalogue, meta];
        let dispatch = freeze_next_concurrent(
            &mut queue,
            false,
            true,
            &|batch: &DataBatch| {
                batch.phase != crate::data_interface::initialization_phase::DataPhase::Design
            },
            |batch| batch.phase == crate::data_interface::initialization_phase::DataPhase::Meta,
        );
        assert_eq!(dispatch, NextDispatch::Freeze(2));
        assert_eq!(queue[2].state, BatchState::Running);
        assert_eq!(queue[0].state, BatchState::Queued);
        assert_eq!(queue[1].state, BatchState::Queued);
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
            crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type),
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
            crate::data_interface::initialization_phase::DataPhase::of_db_type(db_type),
            1,
        )
    }

    fn reinitialize(queue: &mut Vec<DataBatch>, dbnum: u32, applied_sesno: i32, file_latest_sesno: i32) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            "DESI",
            applied_sesno,
            file_latest_sesno,
            applied_sesno,
            Some(0),
            false,
            BatchIntent::Reinitialize,
            false,
            crate::data_interface::initialization_phase::DataPhase::Design,
            1,
        )
    }

    /// 人工「重新解析」：与 [`reinitialize`] 同一条入队路，只多一个 `reinit_requested = true`。
    fn manual_reinitialize(
        queue: &mut Vec<DataBatch>,
        dbnum: u32,
        applied_sesno: i32,
        file_latest_sesno: i32,
    ) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            "DESI",
            applied_sesno,
            file_latest_sesno,
            applied_sesno,
            Some(0),
            false,
            BatchIntent::Reinitialize,
            true,
            crate::data_interface::initialization_phase::DataPhase::Design,
            1,
        )
    }

    /// 自动触发被冲掉；只对 `Reinitialize` 有意义——普通窗口带着它也恒 false。
    #[test]
    fn a_manual_reinitialize_request_survives_merges_and_only_rides_the_reinitialize_intent() {
        let mut queue = Vec::new();
        assert_eq!(manual_reinitialize(&mut queue, 7997, 42, 50), Enqueued::New);
        assert!(queue[0].reinit_requested);
        assert_eq!(queue[0].intent, BatchIntent::Reinitialize);
        assert_eq!(reinitialize(&mut queue, 7997, 42, 50), Enqueued::AlreadyCovered);
        assert!(queue[0].reinit_requested, "自动触发不得冲掉人说过的话");
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 42, 53), Enqueued::Merged);
        assert_eq!(queue[0].intent, BatchIntent::Reinitialize);
        assert!(queue[0].reinit_requested);
        let mut auto_first = Vec::new();
        assert_eq!(reinitialize(&mut auto_first, 8000, 20, 26), Enqueued::New);
        assert!(!auto_first[0].reinit_requested);
        assert_eq!(manual_reinitialize(&mut auto_first, 8000, 20, 26), Enqueued::Merged);
        assert!(auto_first[0].reinit_requested);
        assert_eq!(manual_reinitialize(&mut auto_first, 8000, 20, 26), Enqueued::AlreadyCovered, "同样的话说第二遍不算变化");

        // 标记只随 Reinitialize：普通窗口带着 true 入队，行上仍是 false。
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
                crate::data_interface::initialization_phase::DataPhase::Design,
                1,
            ),
            Enqueued::New
        );
        assert!(!plain[0].reinit_requested);
        let mut behind = vec![DataBatch { state: BatchState::Running,..queued(7999, 1, 50) }];
        assert_eq!(manual_reinitialize(&mut behind, 7999, 42, 50), Enqueued::BehindRunning);
        assert!(behind[1].reinit_requested);
    }

    fn model_only(queue: &mut Vec<DataBatch>, dbnum: u32, model_start_sesno: i32, target_sesno: i32) -> Enqueued {
        enqueue(
            queue,
            dbnum,
            "DESI",
            target_sesno,
            target_sesno,
            target_sesno,
            Some(model_start_sesno),
            false,
            BatchIntent::ModelOnly,
            false,
            crate::data_interface::initialization_phase::DataPhase::Design,
            1,
        )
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
    fn reinitialize_dominates_model_only_and_resets_the_model_floor() {
        let mut queue = Vec::new();
        model_only(&mut queue, 7997, 7, 10);
        assert_eq!(reinitialize(&mut queue, 7997, 10, 12), Enqueued::Merged);
        assert_eq!(queue[0].intent, BatchIntent::Reinitialize);
        assert_eq!(queue[0].model_start_sesno, Some(0));
        assert_eq!((queue[0].start_sesno, queue[0].end_sesno), (1, 12));
    }

    #[test]
    fn a_running_target_is_frozen_while_model_recovery_queues_behind_it() {
        let mut queue = Vec::new();
        live_trigger(&mut queue, 7997, "DESI", 0, 10);
        assert_eq!(freeze_next(&mut queue, false), Some(0));
        assert_eq!(model_only(&mut queue, 7997, 2, 10), Enqueued::BehindRunning);
        assert_eq!(queue[0].end_sesno, 10);
        assert_eq!(queue[1].intent, BatchIntent::ModelOnly);
        assert_eq!(queue[1].model_start_sesno, Some(2));
        assert_eq!((queue[1].start_sesno, queue[1].end_sesno), (3, 10));
    }

    #[test]
    fn model_recovery_behind_newer_data_uses_the_running_generation() {
        let mut queue = Vec::new();
        live_trigger(&mut queue, 8000, "DESI", 432, 438);
        assert_eq!(freeze_next(&mut queue, false), Some(0));
        assert_eq!(model_only(&mut queue, 8000, 432, 434), Enqueued::BehindRunning);
        assert_eq!(queue[1].intent, BatchIntent::ModelOnly);
        assert_eq!(queue[1].model_start_sesno, Some(432));
        assert_eq!((queue[1].start_sesno, queue[1].end_sesno), (433, 438));
    }

    #[test]
    fn reinitialize_reaches_zero_promotes_queued_and_survives_running_coverage() {
        let mut zero = Vec::new();
        assert_eq!(reinitialize(&mut zero, 7997, 42, 0), Enqueued::New);
        assert_eq!((zero[0].start_sesno, zero[0].end_sesno), (0, 0));
        assert_eq!(zero[0].intent, BatchIntent::Reinitialize);
        let mut promoted = vec![queued(7997, 43, 50)];
        assert_eq!(reinitialize(&mut promoted, 7997, 42, 7), Enqueued::Merged);
        assert_eq!((promoted[0].start_sesno, promoted[0].end_sesno), (1, 7));
        assert_eq!(promoted[0].intent, BatchIntent::Reinitialize);
        let mut behind = vec![DataBatch { state: BatchState::Running,..queued(7997, 1, 50) }];
        assert_eq!(reinitialize(&mut behind, 7997, 42, 0), Enqueued::BehindRunning);
        assert_eq!(behind.len(), 2);
        assert_eq!((behind[1].start_sesno, behind[1].end_sesno), (0, 0));
        assert_eq!(behind[1].intent, BatchIntent::Reinitialize);
    }

    /// C2-4 / 核对表 R6（新架构口径）：全量重建只吞**本 dbnum** 的待办，
    /// 别的 dbnum 排着的活儿一行不动。
    /// 矩阵旧落点钉的是队列表按 dbnum 删五行；表退役后等价语义是入队侧的
    /// intent 吞并——`enqueue` 的合并查找本来就被 `b.dbnum == dbnum` 限定，
    #[test]
    fn reinitialize_only_absorbs_its_own_dbnums_queued_work() {
        let mut queue = Vec::new();
        live_trigger(&mut queue, 7997, "DESI", 8, 12);
        live_trigger(&mut queue, 8000, "DESI", 20, 30);
        assert_eq!(reinitialize(&mut queue, 7997, 10, 14), Enqueued::Merged);
        assert_eq!(queue[0].intent, BatchIntent::Reinitialize);
        assert_eq!(queue[1], queued(8000, 21, 30), "别的 dbnum 的排队项必须原样留下");
    }

    #[test]
    fn a_new_dbnum_starts_one_row_from_the_watermark() {
        let mut queue = Vec::new();
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1034), Enqueued::New);
        assert_eq!(queue, vec![queued(7997, 1024, 1034)]);
    }

    #[test]
    fn the_baseline_freezes_at_the_earliest_observation() {
        let mut queue = Vec::new();
        enqueue(
            &mut queue,
            7997,
            "DESI",
            1023,
            1034,
            1030,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            crate::data_interface::initialization_phase::DataPhase::Design,
            1,
        );
        assert_eq!(queue[0].previous_observed_sesno, 1030, "入队时冻结基线");
        enqueue(
            &mut queue,
            7997,
            "DESI",
            1023,
            1041,
            1034,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            crate::data_interface::initialization_phase::DataPhase::Design,
            1,
        );
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].end_sesno, 1041, "右端照常推高");
        assert_eq!(queue[0].previous_observed_sesno, 1030, "基线只认最早那一次观察");
    }

    #[test]
    fn repeated_saves_merge_into_the_queued_row() {
        let mut queue = vec![queued(7997, 1024, 1034)];
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1041), Enqueued::Merged);
        assert_eq!(queue.len(), 1, "合并不该多排一行");
        assert_eq!(queue[0].end_sesno, 1041);
        assert_eq!(queue[0].start_sesno, 1024, "左端是入队时定的，合并不动它");
    }

    #[test]
    fn merging_never_lowers_the_target() {
        let mut queue = vec![queued(7997, 1024, 1041)];
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1030), Enqueued::AlreadyCovered);
        assert_eq!(queue[0].end_sesno, 1041, "水位只前进不后退，目标也一样");
    }

    #[test]
    fn a_running_batch_is_frozen_so_the_new_sessions_queue_behind_it() {
        let mut queue = vec![queued(7997, 1024, 1038)];
        freeze_next(&mut queue, false).expect("有一条排队项");
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1041), Enqueued::BehindRunning);
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].end_sesno, 1038, "入队合并不再动运行中那条；真正的冻结值由执行侧重扫经 record_frozen_end 回写");
        assert_eq!(
            queue[1],
            DataBatch { previous_observed_sesno: 1023,..queued(7997, 1039, 1041) },
            "新的一条从运行中那条的右端之后接上，不重叠"
        );
    }

    #[test]
    fn a_rescan_that_does_not_pass_the_running_end_never_queues_an_inverted_row() {
        let mut queue = vec![queued(7997, 1024, 1038)];
        freeze_next(&mut queue, false).expect("有一条排队项");
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1030), Enqueued::AlreadyCovered);
        assert_eq!(queue.len(), 1, "不该多排一条读不通的幽灵行");
    }

    #[test]
    fn a_watermark_already_covering_the_file_never_queues_an_empty_row() {
        let mut queue = Vec::new();
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1034, 1034), Enqueued::AlreadyCovered);
        assert!(queue.is_empty(), "start=1035 > end=1034，空区间不入队");
    }

    #[test]
    fn one_dbnum_occupies_at_most_two_rows() {
        let mut queue = vec![queued(7997, 1024, 1038)];
        freeze_next(&mut queue, false).unwrap();
        live_trigger(&mut queue, 7997, "DESI", 1023, 1041);
        for target in [1044, 1050, 1051] {
            live_trigger(&mut queue, 7997, "DESI", 1023, target);
        }
        assert_eq!(queue.len(), 2, "再密集的保存也只塌成运行中 + 排队中两行");
        assert_eq!(queue[1].end_sesno, 1051);
    }

    #[test]
    fn freezing_takes_the_oldest_queued_row_first() {
        let mut queue = vec![queued(7997, 1, 5), queued(8000, 1, 3), queued(7999, 1, 9)];
        assert_eq!(freeze_next(&mut queue, false), Some(0));
        assert_eq!(freeze_next(&mut queue, false), Some(1), "跳过已经在跑的那条");
        assert_eq!(queue[0].state, BatchState::Running);
        assert_eq!(queue[2].state, BatchState::Queued, "第三条还没轮到");
    }

    #[test]
    fn nothing_to_freeze_when_every_row_is_running() {
        let mut queue = vec![queued(7997, 1, 5)];
        freeze_next(&mut queue, false).unwrap();
        assert_eq!(freeze_next(&mut queue, false), None);
    }

    #[test]
    fn pausing_stops_dequeuing_but_leaves_the_running_row_alone() {
        let mut queue = vec![queued(7997, 1024, 1038), queued(8000, 812, 830)];
        freeze_next(&mut queue, false).unwrap();
        assert_eq!(freeze_next(&mut queue, true), None, "暂停期间不再出队");
        assert_eq!(queue[0].state, BatchState::Running, "正在跑的那条会跑完为止——服务端没有中止接口");
        assert_eq!(queue[1].state, BatchState::Queued);
        assert_eq!(freeze_next(&mut queue, false), Some(1), "恢复后接着出队");
    }

    #[test]
    fn a_paused_queue_still_accepts_new_work() {
        let mut queue = vec![queued(7997, 1024, 1038)];
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 1023, 1041), Enqueued::Merged, "暂停挡的是出队，不是入队；水位差摆在那儿，活迟早要干");
    }

    #[test]
    fn different_dbnums_never_merge() {
        let mut queue = Vec::new();
        live_trigger(&mut queue, 7997, "DESI", 0, 10);
        assert_eq!(live_trigger(&mut queue, 8000, "DESI", 0, 20), Enqueued::New);
        assert_eq!(queue.len(), 2);
    }

    /// 并发派发规则 1：同 dbnum 恒串行。7997 在跑时它的 BehindRunning 行必须被
    /// 跳过，让 8000 先走；7997 收口后那行才轮得到。
    #[test]
    fn concurrent_dispatch_never_runs_one_dbnum_twice() {
        let mut queue = vec![queued(7997, 1024, 1038), queued(8000, 812, 830)];
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true),
            NextDispatch::Freeze(0)
        );
        // 7997 在跑期间新保存排出 BehindRunning 行。
        live_trigger(&mut queue, 7997, "DESI", 1023, 1041);
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, false, |_| false, |_| true),
            NextDispatch::Freeze(1),
            "7997 的后继行必须被跳过，8000 先走"
        );
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, false, |_| false, |_| true),
            NextDispatch::Idle,
            "唯一剩下的排队行属于在跑的 dbnum，本轮无事可派"
        );
    }

    #[test]
    fn an_exclusive_head_waits_for_the_pool_and_is_never_overtaken() {
        let is_syst = |b: &DataBatch| b.db_type == "SYST";
        let mut queue = vec![
            DataBatch {
                dbnum: 8191,
                phase: crate::data_interface::initialization_phase::DataPhase::Meta,
                epoch_id: 1,
                db_type: "SYST".to_owned(),
                intent: BatchIntent::ApplyWindow,
                model_start_sesno: None,
                start_sesno: 5,
                end_sesno: 9,
                previous_observed_sesno: 4,
                state: BatchState::Queued,
                held: false,
                reinit_requested: false,
                startup_essential: false,
                startup_room: false,
            },
            queued(7997, 1024, 1038),
        ];
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, false, is_syst, |_| true),
            NextDispatch::HeadNeedsExclusive,
            "独占行在飞非空时既不冻结自己也不放行后面的 DESI 行"
        );
        assert_eq!(queue[0].state, BatchState::Queued, "独占行原地等待");
        assert_eq!(queue[1].state, BatchState::Queued, "后面的行不得越过它");
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, is_syst, |_| true),
            NextDispatch::Freeze(0),
            "在飞排空后独占行按原 FIFO 位置出队"
        );
    }

    #[test]
    fn serial_freeze_next_is_the_degenerate_case_of_concurrent_dispatch() {
        let mut serial = vec![queued(7997, 1, 5), queued(8000, 1, 3)];
        let mut concurrent = serial.clone();
        assert_eq!(freeze_next(&mut serial, false), Some(0));
        assert_eq!(
            freeze_next_concurrent(&mut concurrent, false, true, |_| false, |_| true),
            NextDispatch::Freeze(0)
        );
        assert_eq!(serial, concurrent);
    }

    #[test]
    fn a_swept_row_is_queued_but_never_dispatched() {
        let mut queue = Vec::new();
        assert_eq!(sweep(&mut queue, 7997, "DESI", 102, 132), Enqueued::New);
        assert_eq!(queue, vec![held(7997, 103, 132)]);
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true),
            NextDispatch::Idle,
            "挂起行不出队"
        );
        assert_eq!(queue[0].state, BatchState::Queued, "也不该被改成运行中");
    }

    #[test]
    fn a_real_trigger_releases_the_backlog_and_merges_it_into_one_run() {
        let mut queue = Vec::new();
        sweep(&mut queue, 7997, "DESI", 102, 132);
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 102, 133), Enqueued::Merged);
        assert_eq!(queue, vec![queued(7997, 103, 133)]);
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true),
            NextDispatch::Freeze(0)
        );
    }

    #[test]
    fn a_trigger_without_new_sessions_still_releases_the_hold() {
        let mut queue = Vec::new();
        sweep(&mut queue, 7997, "DESI", 102, 132);
        assert_eq!(live_trigger(&mut queue, 7997, "DESI", 102, 132), Enqueued::AlreadyCovered);
        assert!(!queue[0].held, "迟到的事件也证明有人在动这个库");
    }

    /// 放行是**按 dbnum**的：一个库被动了，不代表其余的库该跟着开跑。
    #[test]
    fn releasing_one_dbnum_leaves_the_others_held() {
        let mut queue = Vec::new();
        sweep(&mut queue, 7997, "DESI", 102, 132);
        sweep(&mut queue, 8000, "DESI", 34, 35);
        live_trigger(&mut queue, 7997, "DESI", 102, 133);
        assert_eq!(queue[1], held(8000, 35, 35), "8000 没人动，继续挂着");
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true),
            NextDispatch::Freeze(0),
            "被放行的 7997 出队"
        );
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true),
            NextDispatch::Idle,
            "只剩挂起的 8000，无事可派"
        );
    }

    /// 启动挂起的 7997 就能把之后所有真实增量全堵死。
    #[test]
    fn a_held_head_never_blocks_the_live_rows_behind_it() {
        let mut queue = Vec::new();
        sweep(&mut queue, 7997, "DESI", 102, 132);
        live_trigger(&mut queue, 8000, "DESI", 34, 40);
        assert_eq!(
            freeze_next_concurrent(&mut queue, false, true, |_| false, |_| true),
            NextDispatch::Freeze(1),
            "队首挂着的 7997 要被跳过，8000 直接走"
        );
    }

    #[test]
    fn a_later_sweep_cannot_re_hold_a_released_row() {
        let mut queue = Vec::new();
        live_trigger(&mut queue, 7997, "DESI", 102, 132);
        sweep(&mut queue, 7997, "DESI", 102, 140);
        assert!(!queue[0].held, "放行是单向的");
        assert_eq!(queue[0].end_sesno, 140, "但目标照样被推高");
    }

    #[test]
    fn a_paused_queue_releases_only_the_exempt_rows() {
        let mut queue = vec![queued(7997, 1, 92), queued(8000, 1, 40)];
        assert_eq!(
            freeze_next_with_pause_exemptions(&mut queue, true, true, |_| false, |_| true, |_| false),
            NextDispatch::Idle,
            "暂停、谁都没有例外：一条不出队"
        );
        assert!(queue.iter().all(|b| b.state == BatchState::Queued));
        assert_eq!(
            freeze_next_concurrent(&mut queue, true, true, |_| false, |_| true),
            NextDispatch::Idle,
            "旧入口就是「谁都没有例外」"
        );
        assert_eq!(
            freeze_next_with_pause_exemptions(
                &mut queue,
                true,
                true,
                |_| false,
                |_| true,
                |b| b.dbnum == 8000
            ),
            NextDispatch::Freeze(1),
            "带例外的 8000 出队，排在前面没有例外的 7997 不算队首"
        );
        assert_eq!(queue[0].state, BatchState::Queued, "7997 照旧排着");
        let mut queue = vec![held(7997, 1, 92)];
        assert_eq!(
            freeze_next_with_pause_exemptions(&mut queue, true, true, |_| false, |_| true, |_| true),
            NextDispatch::Idle,
            "挂起行有例外也不出队：放行挂起行是入队那一侧的事"
        );
    }

    /// ADR-107：只有 Meta 库从没应用过的首载窗口算「必备首载」；Meta 的增量窗口、回退重建与设计库首载都不算。
    #[test]
    fn only_never_applied_meta_windows_are_essential_first_loads() {
        use crate::data_interface::initialization_phase::DataPhase;
        let meta = |start: i32, end: i32| DataBatch {
            phase: DataPhase::Meta,
            db_type: "SYST".into(),
            ..queued(8191, start, end)
        };
        assert!(is_essential_first_load(&meta(1, 1512)));
        assert!(!is_essential_first_load(&meta(1457, 1512)), "初始化过的库的增量窗口");
        assert!(
            !is_essential_first_load(&DataBatch { intent: BatchIntent::Reinitialize,..meta(1, 1512) }),
            "回退重建"
        );
        assert!(!is_essential_first_load(&queued(8000, 1, 40)), "设计库首载");
    }

    #[test]
    fn the_startup_mark_releases_held_meta_rows_and_survives_merges() {
        use crate::data_interface::initialization_phase::DataPhase;
        let meta_held = |dbnum: u32, start: i32, end: i32| DataBatch {
            phase: DataPhase::Meta,
            db_type: "SYST".into(),
            ..held(dbnum, start, end)
        };
        let mut queue = vec![meta_held(8191, 1457, 1512), held(8000, 1, 40)];
        assert!(mark_startup_essential(&mut queue, 8191));
        assert!(queue[0].startup_essential && !queue[0].held, "标上并放行");
        assert!(!mark_startup_essential(&mut queue, 8000), "设计库的行不认");
        assert!(queue[1].held && !queue[1].startup_essential, "设计库照旧挂着");
        assert!(!mark_startup_essential(&mut queue, 9999), "队里没有的库");
        let outcome = enqueue(
            &mut queue,
            8191,
            "SYST",
            1456,
            1515,
            1512,
            None,
            true,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Meta,
            1,
        );
        assert_eq!(outcome, Enqueued::Merged);
        assert_eq!((queue[0].start_sesno, queue[0].end_sesno), (1457, 1515));
        assert!(queue[0].startup_essential && !queue[0].held);
        let mut running = vec![DataBatch { state: BatchState::Running,..meta_held(8191, 1457, 1512) }];
        assert!(!mark_startup_essential(&mut running, 8191));
        assert!(!running[0].startup_essential);
        let mut fresh = Vec::new();
        enqueue(
            &mut fresh,
            8190,
            "COMM",
            0,
            1,
            0,
            None,
            true,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Meta,
            1,
        );
        assert!(!fresh[0].startup_essential && fresh[0].held);
    }

    #[test]
    fn the_startup_room_mark_releases_held_design_rows_and_survives_merges() {
        use crate::data_interface::initialization_phase::DataPhase;
        let meta_held = DataBatch { phase: DataPhase::Meta, db_type: "SYST".into(),..held(8191, 1, 10) };
        let mut queue = vec![meta_held, held(7997, 0, 50)];
        assert!(!mark_startup_room(&mut queue, 8191), "Meta 行不认 startup_room");
        assert!(mark_startup_room(&mut queue, 7997));
        assert!(queue[1].startup_room && !queue[1].held, "含房 Design 应放行挂起");
        assert!(is_startup_room(&queue[1]));
        let outcome = enqueue(
            &mut queue,
            7997,
            "DESI",
            0,
            55,
            50,
            None,
            true,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Design,
            2,
        );
        assert_eq!(outcome, Enqueued::Merged);
        assert!(queue[1].startup_room && !queue[1].held, "重扫合并后不应重新挂起");
    }

    #[test]
    fn only_manual_meta_reinitializations_count_as_manual_meta_reinit() {
        use crate::data_interface::initialization_phase::DataPhase;
        let meta_reinit = |requested: bool| DataBatch {
            phase: DataPhase::Meta,
            db_type: "SYST".into(),
            intent: BatchIntent::Reinitialize,
            reinit_requested: requested,
            ..queued(8191, 1, 1512)
        };
        assert!(is_manual_meta_reinit(&meta_reinit(true)));
        assert!(!is_manual_meta_reinit(&meta_reinit(false)), "回退检测排出来的重建");
        assert!(
            !is_manual_meta_reinit(&DataBatch {
                intent: BatchIntent::Reinitialize,
                reinit_requested: true,
                ..queued(7997, 1, 40)
            }),
            "设计库的人工重新解析"
        );
        assert!(
            !is_manual_meta_reinit(&DataBatch { phase: DataPhase::Meta, db_type: "SYST".into(),..queued(8191, 1, 1512) }),
            "Meta 首载归 is_essential_first_load"
        );
    }

    #[test]
    fn under_pause_the_earlier_phase_goes_and_the_same_phase_waits() {
        use crate::data_interface::initialization_phase::DataPhase;
        let mut tagged = queued(7997, 1, 92);
        tagged.phase = DataPhase::Design;
        let mut prerequisite = queued(1112, 1, 7);
        prerequisite.phase = DataPhase::Catalogue;
        let mut sibling = queued(8000, 1, 40);
        sibling.phase = DataPhase::Design;
        let mut queue = vec![sibling, tagged, prerequisite];
        let exempt = |b: &DataBatch| b.dbnum == 7997 || b.phase < DataPhase::Design;
        let phase_open = |open: DataPhase| move |b: &DataBatch| b.phase == open;
        assert_eq!(
            freeze_next_with_pause_exemptions(
                &mut queue,
                true,
                true,
                |_| false,
                phase_open(DataPhase::Catalogue),
                exempt
            ),
            NextDispatch::Freeze(2),
            "元件库阶段：前置库 1112 出队"
        );
        queue.remove(2);
        assert_eq!(
            freeze_next_with_pause_exemptions(
                &mut queue,
                true,
                true,
                |_| false,
                phase_open(DataPhase::Design),
                exempt
            ),
            NextDispatch::Freeze(1),
            "设计库阶段：带例外的 7997 出队，排在它前面的 8000 不动"
        );
        queue.remove(1);
        assert_eq!(
            freeze_next_with_pause_exemptions(
                &mut queue,
                true,
                true,
                |_| false,
                phase_open(DataPhase::Design),
                exempt
            ),
            NextDispatch::Idle,
            "同阶段没有例外的 8000 等恢复"
        );
    }

    #[test]
    fn without_a_pause_the_exemption_is_never_asked() {
        let mut queue = vec![queued(7997, 1, 92), queued(8000, 1, 40)];
        assert_eq!(
            freeze_next_with_pause_exemptions(
                &mut queue,
                false,
                true,
                |_| false,
                |_| true,
                |_| -> bool { unreachable!("没暂停时不该问暂停例外") }
            ),
            NextDispatch::Freeze(0)
        );
        assert_eq!(
            freeze_next_with_pause_exemptions(
                &mut queue,
                false,
                true,
                |_| false,
                |_| true,
                |_| -> bool { unreachable!("没暂停时不该问暂停例外") }
            ),
            NextDispatch::Freeze(1)
        );
    }
}
