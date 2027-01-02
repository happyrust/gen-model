//! 个人预览仅重算当前请求。设备取点使用设计坐标米，求解输入使用源空间毫米。
use super::{Classified, ObjectQueryError, civil_candidate, host, locate_candidates, wire_refno};
use e3d_io::{db_element::DbSet, refno::RefNo};
use plant_mbd::{EquipmentQueryResult, LayoutParams, MbdV2PipeData, ObjectLayoutRequest};
use std::sync::Arc;

#[derive(Default)]
pub struct PreviewOptions {
    pub params: LayoutParams,
    pub base_point_design_m: Option<[f64; 3]>,
    pub walls: Vec<RefNo>,
    pub floor: Option<RefNo>,
}

impl PreviewOptions {
    pub fn manual(&self) -> bool {
        self.base_point_design_m.is_some() || !self.walls.is_empty() || self.floor.is_some()
    }
}

pub(crate) fn manual_layout(
    set: &Arc<DbSet>,
    classified: &Classified,
    request: &ObjectLayoutRequest,
    view: &mut EquipmentQueryResult,
    options: &PreviewOptions,
) -> Result<MbdV2PipeData, ObjectQueryError> {
    let invalid = |message: String| ObjectQueryError::Solver {
        refno: classified.subject_refno,
        message,
    };
    let base = options
        .base_point_design_m
        .map(|point| point.map(|v| v * 1000.0));
    if let Some(point) = base {
        if !point.iter().all(|x| x.is_finite()) {
            return Err(invalid("指定基准点坐标无效".into()));
        }
        let candidates = locate_candidates(set, glam::DVec3::from_array(point))
            .map_err(|e| invalid(e.to_string()))?;
        view.civil_candidates = candidates.candidates;
        view.issues.extend(candidates.issues);
    }
    for &id in options.walls.iter().chain(options.floor.iter()) {
        if !view
            .civil_candidates
            .iter()
            .any(|c| c.refno == wire_refno(id))
        {
            view.civil_candidates
                .push(civil_candidate(set, id).map_err(|e| invalid(e.to_string()))?);
        }
    }
    let walls = options
        .walls
        .iter()
        .map(|&r| wire_refno(r))
        .collect::<Vec<_>>();
    let floor = options.floor.map(wire_refno);
    let mut data =
        plant_mbd::equipment::preview_equipment(request, view, base, &walls, floor.as_deref())
            .map_err(invalid)?;
    data.meta.source_version = Some(host::source_version(set, classified.subject_refno.dbno())?);
    Ok(data)
}
