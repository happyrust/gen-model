//! 空间查询、校核与派生计算。

pub mod aabb_transform;
pub mod aabb_refresh;
pub mod pbs_rebuild;
pub mod cal_model;
pub mod persist;
pub mod aabb_tree;
pub mod state;
pub mod branches;
pub mod query;
/// 每根 BRAN 的直管段并集盒（`nearby/branches` 补没加载过的邻管）。
pub mod tube_index;
pub mod discipline;
pub mod rooms;
pub mod room_range;
/// `spatial/rooms?member_counts=1`：每间在册房间的归属构件数（Spec 038）。
pub mod room_counts;
pub mod member_epoch;
/// 房间层级树 `tubes=1` 的直段来源（方案 B）：按 BRAN 单元从投影 / `tubi_relate` 取隐式管身记录。
pub mod tree_tubes;
/// 房间层级树（plant3d-web ADR 0068）：`nearby/tree` 与 `rooms/{refno}/tree` 的聚合。
pub mod tree_view;
pub mod centerline;
pub mod support;
pub mod insulation;
pub mod clearance;
pub mod branch_structure;
/// 两条 BRAN 直管身之间的解析外表面净距（plant3d-web #61）。
pub mod pipe_clearance;
/// 三维模型规则校验引擎骨架与原语（GitHub #175/#176/#177）：表驱动规则 + BRAN 拓扑链 + 房间语义。
pub mod rule_check;
pub mod envelope_candidates;
