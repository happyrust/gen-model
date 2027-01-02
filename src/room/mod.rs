//! 房间计算、规则与准入闸的统一深模块。

pub mod gate;
pub mod pending;
pub mod lifecycle;
pub mod rules;
pub mod edge_recompute;
pub mod predicate;
pub mod strength;
pub(crate) mod memberships;
/// 自动复核与整库只读几何对比。
pub mod audit;
pub mod audit_ledger;
pub mod model;
pub mod topology;
pub mod load;
pub mod resident;
pub mod anchor_sync;
pub mod reinit;
pub mod read_through;
/// 面板自身的变化 → 本库整库房间归属重算（`RoomOnly`，d-819 / ADR-073 D13）：变更集里的房间定义族
/// 与开工前对齐换代两条触发，任务在本批根刷盘之后、收尾之前用现有几何重写两张边。
pub mod recompute;
/// 反向传播（ADR-073 D13 反查）：面板变了 → 拿新盒查全局树 / 管身（谁进来）+ 库上名下的成员边（谁离开）→ 折成本库受影响的根，整库重算降为兜底。
pub mod reverse;

pub use crate::model_domain::unit_room_snapshot;
