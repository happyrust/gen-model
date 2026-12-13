//! 任务级房间重算准入：开工时采集一次准入依据，任务主体完成后据实际工作项判决一次。

use super::{
    AckedRoot, DurableAlignment, PanelSwap, RoomRecomputeRequest, acked_roots_for_task,
    decide_request, durable_alignment, parked_for_task, swaps_for_task,
};
use crate::model_domain::model_update_plan::ModelWorkItem;
use crate::room::edge_recompute::TaskRoomCalculator;
use crate::room::resident::RoomReferenceRefresh;
use crate::room::reverse::RoomRoots;

/// 一个任务的房间准入快照。字段私有：执行体只能经 [`Self::prepare`] / [`Self::disabled`] 得到它，
/// 经 [`Self::into_request`] 用掉它一次。快照是按顺序采集的数据集合，不是跨存储的原子快照。
#[derive(Debug)]
pub(crate) struct TaskRoomAdmission {
    alignment: Option<DurableAlignment>,
    parked: Vec<RoomRoots>,
    swaps: Vec<PanelSwap>,
    acked: Vec<AckedRoot>,
}

impl TaskRoomAdmission {
    /// 必须在冻好任务计算器之后、任务主体开始之前调用：推迟到判决时再采集，会读到任务执行期间
    /// 新产生的代号或 ACK。已对齐且无欠账时这里会清掉本库停放槽里的过期段。
    pub(crate) async fn prepare(dbnum: u32, rooms: &TaskRoomCalculator) -> Self {
        let alignment = durable_alignment(dbnum, rooms.generation()).await;
        let parked = parked_for_task(dbnum, alignment.as_ref());
        let swaps = swaps_for_task(alignment.as_ref());
        let acked = acked_roots_for_task(dbnum, alignment.as_ref());
        Self { alignment, parked, swaps, acked }
    }

    /// 不访问持久层、停放槽与投影的空快照。工作项与刷新回执仍可触发重算。
    pub(crate) fn disabled() -> Self {
        Self {
            alignment: None,
            parked: Vec::new(),
            swaps: Vec::new(),
            acked: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_parts(
        alignment: Option<DurableAlignment>,
        parked: Vec<RoomRoots>,
        swaps: Vec<PanelSwap>,
        acked: Vec<AckedRoot>,
    ) -> Self {
        Self { alignment, parked, swaps, acked }
    }

    pub(crate) fn into_request(
        self,
        side_actions: &[ModelWorkItem],
        refresh: Option<&RoomReferenceRefresh>,
    ) -> Option<RoomRecomputeRequest> {
        decide_request(
            side_actions,
            refresh,
            self.alignment.as_ref(),
            &self.swaps,
            &self.parked,
            &self.acked,
        )
    }
}
