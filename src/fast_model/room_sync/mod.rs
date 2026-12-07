//! 房间增量：整库重算、反向传播、读透（自 `data_interface` 迁出，plan 2026-12-07 dissolve-data-interface Wave 4）。

pub mod room_read_through;
/// 面板自身的变化 → 本库整库房间归属重算（`RoomOnly`，d-819 / ADR-073 D13）：变更集里的房间定义族
/// 与开工前对齐换代两条触发，任务在本批根刷盘之后、收尾之前用现有几何重写两张边。
pub mod room_recompute;
/// 反向传播（ADR-073 D13 反查）：面板变了 → 拿新盒查全局树 / 管身（谁进来）+ 库上名下的成员边（谁离开）→ 折成本库受影响的根，整库重算降为兜底。
pub mod room_reverse;
