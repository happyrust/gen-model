//! 房间子域启动生命周期编排。

use crate::fast_model::batch_queue::BatchQueue;
use crate::fast_model::room_resident::StartupInitOutcome;

/// 启动时优先补齐中断的房间重初始化，再进入逐库房间更新检查。
pub async fn check_and_init_rooms_at_startup(
    outcome: &StartupInitOutcome,
    increment: &dyn BatchQueue,
) {
    if crate::fast_model::room_reinit::complete_at_startup(outcome).await {
        return;
    }
    crate::fast_model::room_sync::room_recompute::run_startup_room_check(outcome, increment).await;
}
