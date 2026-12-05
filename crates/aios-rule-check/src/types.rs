use std::collections::HashSet;

use aios_core::{RefU64, RefnoEnum};
use glam::Vec3;
use parry3d::bounding_volume::Aabb;
use serde::Serialize;

pub const SPEC_VALUE_OTHER: i64 = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitRoot {
    pub refno: RefU64,
    pub noun: String,
    pub name: String,
}

pub trait ElementAttributes: Send + Sync {
    fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
        self.unit_root_of(refno)
            .filter(|unit| unit.noun == "BRAN")
            .map(|unit| unit.refno)
    }
    fn dbnum_of(&self, refno: RefU64) -> Option<u32>;
    fn name_of(&self, refno: RefU64) -> Option<String>;
    fn spec_value_of(&self, _refno: RefU64) -> i64 {
        SPEC_VALUE_OTHER
    }
    fn unit_root_of(&self, _refno: RefU64) -> Option<UnitRoot> {
        None
    }
    fn noun_of(&self, _refno: RefU64) -> Option<String> {
        None
    }
    fn attr_string_of(&self, _refno: RefU64, _key: &str) -> Option<String> {
        None
    }
    fn ancestor_of_noun(&self, _refno: RefU64, _noun: &str) -> Option<(RefU64, String)> {
        None
    }
}

pub fn aabb_min_distance(a: &Aabb, b: &Aabb) -> f32 {
    let mut sum = 0.0f32;
    for axis in 0..3 {
        let gap = (a.mins[axis] - b.maxs[axis])
            .max(b.mins[axis] - a.maxs[axis])
            .max(0.0);
        sum += gap * gap;
    }
    sum.sqrt()
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PointJson {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl From<Vec3> for PointJson {
    fn from(point: Vec3) -> Self {
        Self {
            x: point.x,
            y: point.y,
            z: point.z,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AabbJson {
    pub min: PointJson,
    pub max: PointJson,
}

impl From<&Aabb> for AabbJson {
    fn from(aabb: &Aabb) -> Self {
        Self {
            min: PointJson {
                x: aabb.mins.x,
                y: aabb.mins.y,
                z: aabb.mins.z,
            },
            max: PointJson {
                x: aabb.maxs.x,
                y: aabb.maxs.y,
                z: aabb.maxs.z,
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct RoomPanels {
    pub room: RefnoEnum,
    pub room_num: String,
    pub panels: Vec<RefnoEnum>,
}

#[derive(Debug, Clone, Default)]
pub struct RoomPanelMap {
    pub rooms: Vec<RoomPanels>,
    pub all_panels: HashSet<RefnoEnum>,
}

impl RoomPanelMap {
    pub fn room_num_of(&self, panel: RefnoEnum) -> Option<&str> {
        self.rooms
            .iter()
            .find(|room| room.panels.contains(&panel))
            .map(|room| room.room_num.as_str())
    }

    pub fn room_of_panel(&self, panel: RefnoEnum) -> Option<&RoomPanels> {
        self.rooms.iter().find(|room| room.panels.contains(&panel))
    }
}
