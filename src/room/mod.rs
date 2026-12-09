//! 房间计算、规则、准入闸与整库重建的统一深模块。

pub mod gate;
pub mod lifecycle;
pub mod rebuild;
pub mod rules;

pub use crate::fast_model::room_sync::{room_read_through, room_recompute, room_reverse};
pub use crate::fast_model::{
    room_anchor_sync, room_load, room_model, room_predicate, room_reinit, room_resident,
    room_topology,
};
pub use crate::model_domain::unit_room_snapshot;
