//! 可选的房间相交查询。按常驻面板实体逐块判断，结果独立于构件过滤与明细预算。
use std::collections::{HashMap, HashSet};

use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Isometry, Point};
use parry3d::partitioning::Qbvh;
use parry3d::query::{self, PointQuery};
use parry3d::shape::{Cuboid, Segment, TriMesh};
use serde::Serialize;

use super::centerline::segment_bbox;
use super::query::{Center, Shape, SpatialQueryParams};
use crate::room::predicate::{BOX_SURFACE_MARGIN_MM, point_inside_panel};
use crate::room::resident::{ResidentPanel, ResidentRoomModel};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Complete,
    Partial,
    Unavailable,
}

impl Coverage {
    pub(super) fn warning(self) -> Option<&'static str> {
        match self {
            Self::Complete => None,
            Self::Partial => Some("部分房间缺少可用几何，相交房间可能未列全。"),
            Self::Unavailable => Some("房间模型未就绪，暂时无法判断哪些房间与范围相交。"),
        }
    }
}

pub(crate) struct RoomIntersections {
    pub coverage: Coverage,
    pub rooms: HashSet<String>,
}

/// 球形按到点、整个起点盒或折线各段的最短距离判断。
/// 立方体与构件检索一致，中心线按每段独立扩盒，不跨越折线的空隙。
enum Source {
    Point(Point<f32>),
    Box(Aabb),
    Line(Segment),
}

struct Probe {
    bounds: Aabb,
    source: Source,
    radius: f32,
}

impl Probe {
    fn new(source: Source, bounds: Aabb, params: &SpatialQueryParams) -> Self {
        let bounds = bounds.loosened(params.radius);
        if params.shape == Shape::Cube {
            Self {
                bounds,
                source: Source::Box(bounds),
                radius: 0.0,
            }
        } else {
            Self {
                bounds,
                source,
                radius: params.radius,
            }
        }
    }

    fn for_query(center: &Center, params: &SpatialQueryParams) -> Vec<Self> {
        if let Some(line) = &center.centerline {
            return line
                .segments
                .iter()
                .map(|seg| {
                    let segment = Segment::new(seg.start.into(), seg.end.into());
                    Self::new(Source::Line(segment), segment_bbox(seg), params)
                })
                .collect();
        }
        vec![match center.target_box {
            Some(bounds) => Self::new(Source::Box(bounds), bounds, params),
            None => Self::new(
                Source::Point(center.point),
                Aabb::new(center.point, center.point),
                params,
            ),
        }]
    }

    fn intersects(&self, panel: &TriMesh) -> Option<bool> {
        if !self.bounds.intersects(panel.local_aabb()) {
            return Some(false);
        }
        // 连通探针完全在闭合网格内部时不会碰到三角面，额外判断探针内的一个点。
        let id = Isometry::identity();
        let (sample, distance) = match &self.source {
            Source::Point(p) => (*p, panel.distance_to_local_point(p, false).abs()),
            Source::Box(bounds) => {
                let c = bounds.center();
                let pose = Isometry::translation(c.x, c.y, c.z);
                let shape = Cuboid::new(bounds.half_extents());
                if query::intersection_test(&id, panel, &pose, &shape).ok()? {
                    return Some(true);
                }
                if self.radius == 0.0 {
                    return Some(point_inside_panel(panel, &c));
                }
                (c, query::distance(&id, panel, &pose, &shape).ok()?)
            }
            Source::Line(seg) => (seg.a, query::distance(&id, panel, &id, seg).ok()?),
        };
        distance
            .is_finite()
            .then(|| distance <= self.radius || point_inside_panel(panel, &sample))
    }
}

/// 多段中心线只建一次空间索引。点和单盒直接比较，复用候选缓冲区。
struct QueryRange {
    probes: Vec<Probe>,
    index: Option<Qbvh<usize>>,
    candidates: Vec<usize>,
}

impl QueryRange {
    fn new(probes: Vec<Probe>) -> Self {
        let index = (probes.len() > 1).then(|| {
            let mut tree = Qbvh::new();
            tree.clear_and_rebuild(probes.iter().enumerate().map(|(i, p)| (i, p.bounds)), 0.0);
            tree
        });
        Self {
            probes,
            index,
            candidates: Vec::new(),
        }
    }

    fn candidates_for(&mut self, bounds: &Aabb) -> &[usize] {
        self.candidates.clear();
        if let Some(index) = &self.index {
            if index.root_aabb().intersects(bounds) {
                index.intersect_aabb(bounds, &mut self.candidates);
            }
        } else if self
            .probes
            .first()
            .is_some_and(|p| p.bounds.intersects(bounds))
        {
            self.candidates.push(0);
        }
        &self.candidates
    }

    fn intersects_panel(
        &mut self,
        model: &ResidentRoomModel,
        panel: &ResidentPanel,
    ) -> Option<bool> {
        // 记录盒与焊接后网格可能有尾差。只放宽粗筛，精判仍严格使用请求半径。
        let bounds = panel.world_aabb.loosened(BOX_SURFACE_MARGIN_MM);
        if self.candidates_for(&bounds).is_empty() {
            return Some(false);
        }
        let mut known = true;
        for mesh in model.cached_panel_meshes(panel)? {
            for &i in &self.candidates {
                match self.probes[i].intersects(&mesh) {
                    Some(true) => return Some(true),
                    Some(false) => {}
                    None => known = false,
                }
            }
        }
        known.then_some(false)
    }
}

pub(crate) fn intersecting_rooms(
    model: Option<&ResidentRoomModel>,
    center: &Center,
    params: &SpatialQueryParams,
) -> RoomIntersections {
    let Some(model) = model else {
        return RoomIntersections {
            coverage: Coverage::Unavailable,
            rooms: HashSet::new(),
        };
    };
    let mut range = QueryRange::new(Probe::for_query(center, params));
    let mut rooms = HashSet::new();
    let mut incomplete = params.rooms.is_none() && !model.missing_dbnums.is_empty();
    let mut cache = HashMap::new();
    // 多个房间可共用面板，不能只认 ResidentPanel 上的第一个属主。
    for room in &model.map.rooms {
        let id = room.room.refno();
        if params
            .rooms
            .as_ref()
            .is_some_and(|selected| !selected.contains(&id))
        {
            continue;
        }
        let mut unknown = room.panels.is_empty();
        let mut matched = false;
        for &key in &room.panels {
            let result = cache
                .entry(key)
                .or_insert_with(|| range.intersects_panel(model, model.panel(key)?));
            match result {
                Some(true) => {
                    matched = true;
                    break;
                }
                Some(false) => {}
                None => unknown = true,
            }
        }
        if matched {
            rooms.insert(id.to_string());
        } else {
            incomplete |= unknown;
        }
    }
    RoomIntersections {
        coverage: if incomplete {
            Coverage::Partial
        } else {
            Coverage::Complete
        },
        rooms,
    }
}

#[cfg(test)]
mod tests;
