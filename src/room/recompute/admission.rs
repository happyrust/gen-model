//! 任务级房间重算准入：开工时采集一次准入依据，任务主体完成后据实际工作项判决一次。

use super::{
    AckedRoot, DurableAlignment, PanelSwap, RoomRecomputeRequest, RoomRecomputeScope,
    acked_roots_for_task, durable_alignment, parked_for_task, swaps_for_task,
};
use crate::model::memory_store::ModelMemoryStore;
use crate::model_domain::model_update_plan::{ModelWorkAction, ModelWorkItem};
use crate::room::edge_recompute::TaskRoomCalculator;
use crate::room::resident::RoomReferenceRefresh;
use crate::room::reverse::RoomRoots;
use e3d_io::refno::RefNo;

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
        Self {
            alignment,
            parked,
            swaps,
            acked,
        }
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

    /// 任务触发只读开工快照。无对齐信息时，工作项与刷新回执仍可要求整库重算。
    pub(crate) fn into_request(
        self,
        side_actions: &[ModelWorkItem],
        refresh: Option<&RoomReferenceRefresh>,
    ) -> Option<RoomRecomputeRequest> {
        let mut reasons = Vec::new();
        if side_actions
            .iter()
            .any(|item| item.action == ModelWorkAction::RoomOnly)
        {
            reasons.push(
                "本窗变更集碰到房间定义族（PANE / FRMW / SBFR / CWALL / CFLOOR）".to_string(),
            );
        }
        if let Some(RoomReferenceRefresh::Rebuilt {
            generation_changed: true,
            diff,
            ..
        }) = refresh
        {
            reasons.push(format!(
                "开工前对齐换了房间代号{}",
                diff.as_deref()
                    .map(|diff| format!("（在册视图之差 {diff}）"))
                    .unwrap_or_default()
            ));
        }
        let scope = self.scope(&mut reasons);
        append_targeted_reasons(&scope, &mut reasons);
        if reasons.is_empty() {
            return None;
        }
        Some(RoomRecomputeRequest {
            reason: reasons.join("；"),
            scope,
        })
    }

    fn scope(&self, reasons: &mut Vec<String>) -> RoomRecomputeScope {
        let Some(alignment) = &self.alignment else {
            return RoomRecomputeScope::WholeLibrary;
        };
        if let Some(owed) = alignment.owed() {
            reasons.push(owed);
        } else if !reasons.is_empty() {
            // 已对齐时，工作项和参照换代说不出受影响的根，整库覆盖旧 ACK 点名的根。
            return RoomRecomputeScope::WholeLibrary;
        }
        let (scope, unaccounted) =
            alignment.recompute_scope(&self.swaps, &self.parked, &self.acked);
        if !unaccounted.is_empty() {
            reasons.push(format!(
                "库上记着盖章之后按 {} 代写过边（{}）既不在准入链上、也不是本进程这一世写的（重启前写的，那几根的 ACK 已丢，点名点不到）——整库",
                unaccounted.len(),
                unaccounted
                    .iter()
                    .map(|generation| generation.chars().take(12).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("、")
            ));
        }
        scope
    }
}

fn append_targeted_reasons(scope: &RoomRecomputeScope, reasons: &mut Vec<String>) {
    let RoomRecomputeScope::Targeted {
        swaps: used_swaps,
        parked: used,
        stale_roots,
        ..
    } = scope
    else {
        return;
    };
    if !stale_roots.is_empty() {
        reasons.push(format!(
            "投影里 {} 根的 ACK 房间代号不在准入链上（库上盖章之后中间那一代生成的，F3），点名重算：例如 {}",
            stale_roots.len(),
            stale_roots
                .iter()
                .take(5)
                .map(RefNo::to_string)
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if !used_swaps.is_empty() {
        reasons.push(format!(
            "沿换代段账本接了 {} 段：{}",
            used_swaps.len(),
            used_swaps
                .iter()
                .map(PanelSwap::summary)
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
    if !used.is_empty() {
        reasons.push(format!(
            "别的库的面板变化停放到本库 {} 段：{}",
            used.len(),
            used.iter()
                .map(RoomRoots::summary)
                .collect::<Vec<_>>()
                .join("、")
        ));
    }
}

#[cfg(test)]
impl TaskRoomAdmission {
    pub(crate) fn for_alignment(alignment: &DurableAlignment) -> Self {
        Self {
            alignment: Some(alignment.clone()),
            ..Self::disabled()
        }
    }

    pub(crate) fn with_acks(mut self, acked: impl Into<Vec<AckedRoot>>) -> Self {
        self.acked = acked.into();
        self
    }

    pub(super) fn with_swaps(mut self, swaps: &[PanelSwap]) -> Self {
        self.swaps = swaps.to_vec();
        self
    }

    pub(super) fn with_parked(mut self, parked: &[RoomRoots]) -> Self {
        self.parked = parked.to_vec();
        self
    }
}

// 测试只替换存储句柄，仍经过真实水位解析、投影 ACK 筛选和准入时序。作用域随异步任务结束。
#[cfg(test)]
tokio::task_local! {
    pub(crate) static ADMISSION_INPUTS: (
        surrealdb::Surreal<surrealdb::engine::any::Any>,
        std::sync::Arc<ModelMemoryStore>,
    );
}

pub(super) async fn read_state(
    dbnum: u32,
) -> anyhow::Result<Option<crate::store_ops::dbnum_state::DbnumState>> {
    #[cfg(test)]
    if let Ok(db) = ADMISSION_INPUTS.try_with(|(db, _)| db.clone()) {
        return crate::store_ops::dbnum_state::read_on(&db, dbnum).await;
    }
    crate::store_ops::dbnum_state::read(dbnum).await
}

pub(super) fn with_store<T>(read: impl FnOnce(&ModelMemoryStore) -> T) -> T {
    #[cfg(test)]
    if let Ok(store) = ADMISSION_INPUTS.try_with(|(_, store)| store.clone()) {
        return read(&store);
    }
    read(ModelMemoryStore::global())
}
