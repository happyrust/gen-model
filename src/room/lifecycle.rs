//! 房间子域启动生命周期编排。

use crate::fast_model::batch_queue::BatchQueue;
use crate::room::resident::StartupInitOutcome;

/// 启动时优先补齐中断的房间重初始化，再进入逐库房间更新检查。
pub async fn check_and_init_rooms_at_startup(
    outcome: &StartupInitOutcome,
    increment: &dyn BatchQueue,
) {
    if crate::room::reinit::complete_at_startup(outcome).await {
        return;
    }
    crate::room::recompute::run_startup_room_check(outcome, increment).await;
}
