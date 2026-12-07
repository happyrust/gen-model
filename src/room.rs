//! 房间计算与编排领域统一入口门面。
//! 为分散在 `fast_model::room_*`、`fast_model::room_sync::room_*` 与 `model_domain::unit_room_snapshot` 下的
//! 11 个房间相关模块提供集中导航和再导出入口，保持原有物理路径与回归护栏零破坏。

pub use crate::fast_model::room_sync::{room_read_through, room_recompute, room_reverse};
pub use crate::model_domain::unit_room_snapshot;
pub use crate::fast_model::{
    room_anchor_sync, room_load, room_model, room_predicate, room_reinit, room_resident,
    room_topology,
};
