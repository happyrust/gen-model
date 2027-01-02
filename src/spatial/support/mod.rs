//! 支架空间查询。所有构件与几何来自同一份钉住的 MDB 视图，坐标统一为世界毫米。
mod branch;
mod geometry;
mod panel;
mod parts;
mod position;
mod review;
use review::Assessed;
pub use review::{Applied, Assessment, Confidence};

pub use branch::{ClampedComponent, Neighbor, Span, get_bran_in_pcla, get_supp_span};
pub use panel::{Offset, Panel, get_position_with_panel, get_supp_panel};
pub use position::{AxisDistances, AxisHit, Location, get_supp_position};

use crate::mbd::{
    civil_faces::design_dbs,
    host::{self, Aabb},
    wire_refno,
};
use aios_core::RefU64;
use aios_e3d_record::refno_route::{refno_dbnum, to_refno};
use e3d_io::{
    db_element::{DbElement, DbElementError, DbSet},
    refno::RefNo,
};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Position,
    Panel,
    Offset,
    Clamp,
    Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SupportType {
    S1,
    S2,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct RawSupportQuery {
    pub refno: Option<String>,
    pub result_mode: Option<String>,
    pub suppo_type: Option<String>,
    pub radius: Option<String>,
    pub tolerance: Option<String>,
    pub target_nouns: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Params {
    operation: Operation,
    review: bool,
    source: RefU64,
    dbnum: u32,
    pub support_type: Option<SupportType>,
    pub radius: f64,
    pub tolerance: f64,
    pub target_nouns: Vec<String>,
}
impl Params {
    pub fn dbnum(&self) -> u32 {
        self.dbnum
    }
}

impl RawSupportQuery {
    pub fn parse(&self, op: Operation) -> Result<Params, String> {
        let review = match self.result_mode.as_deref() {
            None => false,
            Some("review") => true,
            _ => return Err("result_mode 仅支持 review，不指定时沿用原查询".into()),
        };
        let raw = self.refno.as_deref().unwrap_or_default().trim();
        let r = crate::model::service::parse_refno(raw).map_err(|_| "refno 应为 a/b 或 a_b")?;
        let source = RefU64::from_two_nums(r.word0, r.word1);
        let dbnum = refno_dbnum(source).ok_or("无效的 refno")?;
        let support_type = match (op, self.suppo_type.as_deref().map(str::trim)) {
            (Operation::Position, Some("S1")) => Some(SupportType::S1),
            (Operation::Position, Some("S2")) => Some(SupportType::S2),
            (Operation::Position, _) => return Err("suppo_type 必须指定 S1 或 S2".into()),
            (_, None) => None,
            _ => return Err("仅支架定位接受 suppo_type".into()),
        };
        let number = |key: &str, s: &Option<String>, default: f64, min: f64, max: f64| -> Result<f64, String> {
            let x = match s {
                None => default,
                Some(v) => v.trim().parse().map_err(|_| format!("{key} 需要毫米数值"))?,
            };
            if !x.is_finite() || x < min || x > max {
                return Err(format!("{key} 超出允许范围 {min}..{max} mm"));
            }
            Ok(x)
        };
        let radius = number("radius", &self.radius, 5000., 0., super::query::MAX_RADIUS_MM as f64)?;
        if radius == 0. {
            return Err("radius 必须大于 0".into());
        }
        let tolerance = number("tolerance", &self.tolerance, 1., 0., super::query::MAX_RADIUS_MM as f64)?;
        if (self.radius.is_some() || self.target_nouns.is_some()) && support_type != Some(SupportType::S2) {
            return Err("仅 S2 接受 radius 和 target_nouns".into());
        }
        if self.tolerance.is_some() && op == Operation::Position {
            return Err("定位查询不接受 tolerance".into());
        }
        if self
            .target_nouns
            .as_ref()
            .is_some_and(|s| s.split(',').any(|v| v.trim().is_empty()))
        {
            return Err("target_nouns 不能为空，多个类型用逗号分隔".into());
        }
        let mut target_nouns = Vec::new();
        for token in super::query::split_csv(self.target_nouns.as_deref()) {
            let noun = token.to_ascii_uppercase();
            if !noun.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                || super::query::is_negative_noun(&noun)
            {
                return Err(format!("无效的定位块类型 {token}"));
            }
            if !target_nouns.contains(&noun) {
                target_nouns.push(noun);
            }
        }
        Ok(Params {
            operation: op,
            review,
            source,
            dbnum,
            support_type,
            radius,
            tolerance,
            target_nouns,
        })
    }
}

#[derive(Debug)]
pub enum Error {
    NotFound(String),
    Invalid(String),
    Changed(String),
    Internal(anyhow::Error),
}
impl From<DbElementError> for Error {
    fn from(error: DbElementError) -> Self {
        Self::Internal(error.into())
    }
}
impl From<host::HostError> for Error {
    fn from(error: host::HostError) -> Self {
        match error {
            host::HostError::SourceChanged { .. } => Self::Changed(error.to_string()),
            _ => Self::Internal(error.into()),
        }
    }
}
pub type ResultSet<T> = Result<Response<T>, Error>;

#[derive(Debug, Serialize)]
pub struct Response<T> {
    pub source_refno: String,
    pub unit: &'static str,
    pub source_version: plant_mbd::MbdV2SourceVersion,
    pub results: Vec<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<T>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceInfo>,
    pub partial: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct SourceInfo {
    pub noun: String,
    pub name: Option<String>,
}

struct Context<'a> {
    set: &'a Arc<DbSet>,
    params: &'a Params,
    source: DbElement,
    warnings: Vec<String>,
    partial: bool,
    incomplete: HashSet<RefNo>,
    missing_index: bool,
    meshes: std::collections::HashMap<RefNo, Result<Arc<aios_surface_clearance::LeafMesh>, String>>,
}
impl<'a> Context<'a> {
    fn new(set: &'a Arc<DbSet>, params: &'a Params) -> Result<Self, Error> {
        let source = set.element(to_refno(params.source));
        if host::soft(source.exists())? != Some(true) {
            return Err(Error::NotFound(format!("当前 MDB 中没有 {}", source.refno())));
        }
        Ok(Self {
            set,
            params,
            source,
            warnings: Vec::new(),
            partial: false,
            incomplete: Default::default(),
            missing_index: false,
            meshes: Default::default(),
        })
    }
    fn finish<T: Assessed>(self, results: Vec<T>) -> ResultSet<T> {
        let review = self.params.review;
        let source = if review {
            Some(SourceInfo {
                noun: host::noun_of(&self.source)?,
                name: self.source.stored_name()?,
            })
        } else {
            None
        };
        let (results, candidates) = if review {
            let (ok, other): (Vec<_>, Vec<_>) = results
                .into_iter()
                .partition(|v| v.assessment().as_ref().is_some_and(|a| !a.pending()));
            (ok, Some(other))
        } else {
            (results, None)
        };
        let version = host::source_version(self.set, self.params.dbnum)?;
        Ok(Response {
            source_refno: wire_refno(self.source.refno()),
            unit: "mm",
            source_version: version,
            results,
            candidates,
            result_mode: review.then_some("review"),
            applied: review.then(|| self.params.into()),
            source,
            partial: self.partial,
            warnings: self.warnings,
        })
    }
    fn warn(&mut self, message: String) {
        if self.warnings.len() < 64 && !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }
    fn missing(&mut self, message: String) {
        self.partial = true;
        self.warn(message);
    }
    // SPAMAP 坐标量化到 0.1 mm。这里的扩展量只用于候选收集，不进入精算。
    fn candidates(
        &mut self,
        regions: &[Aabb],
        wanted: impl Fn(&str) -> bool,
    ) -> Result<Vec<(DbElement, String)>, Error> {
        let mut found = Vec::new();
        let mut ids = HashSet::new();
        let Some(bounds) = regions.iter().copied().reduce(|a, b| a.union(&b)) else {
            return Ok(found);
        };
        for dbnum in design_dbs(self.set) {
            let index = match host::spamap_index(self.set, dbnum) {
                Ok(Some(index)) => index,
                _ => {
                    self.missing_index = true;
                    self.missing(format!("库 {dbnum} 的 SPAMAP 不可用，候选可能不完整"));
                    continue;
                }
            };
            for (id, b) in index.iter() {
                if !bounds.intersects(&b) || !regions.iter().any(|region| region.intersects(&b)) {
                    continue;
                }
                ids.insert(id);
            }
        }
        // 发布索引只补充引用。即使查询旧会话也不会把已删除的构件或其他版本的网格拼进结果。
        let probes: Vec<_> = regions
            .iter()
            .map(|v| {
                let point = |v: DVec3| parry3d::math::Point::new(v.x as f32, v.y as f32, v.z as f32);
                parry3d::bounding_volume::Aabb::new(point(v.min), point(v.max))
            })
            .collect();
        let mut hints = super::query::support_candidates(&probes);
        if matches!(self.params.operation, Operation::Span | Operation::Clamp)
            && let super::tube_index::TubeIndexState::Ready(tubes) = super::tube_index::current()
        {
            use parry3d::bounding_volume::BoundingVolume;
            hints.extend(
                tubes
                    .iter()
                    .filter(|(_, b)| probes.iter().any(|p| p.intersects(b)))
                    .map(|(id, _)| *id),
            );
        }
        for hint in hints {
            if let Some(db) = refno_dbnum(hint)
                && self.set.pinned_sesno(db).is_some()
            {
                let r = to_refno(hint);
                if !ids.contains(&r) && host::soft(self.set.element(r).exists())? == Some(true) {
                    ids.insert(r);
                }
            }
        }
        let mut ids: Vec<RefNo> = ids.into_iter().collect();
        ids.sort_by_key(|r| (r.word0, r.word1));
        for id in ids {
            let el = self.set.element(id);
            match host::soft(host::noun_of(&el))? {
                Some(noun) if wanted(&noun) => found.push((el, noun)),
                None => {
                    self.missing_index = true;
                    self.missing(format!("候选 {id} 无法读取"));
                }
                _ => {}
            }
        }
        Ok(found)
    }
}
fn bounds(a: DVec3, b: DVec3, padding: f64) -> Aabb {
    let d = DVec3::splat(padding + 0.1);
    Aabb::new(a.min(b) - d, a.max(b) + d)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_both_forms_and_rejects_bad_input() {
        for value in ["24383/90540", "24383_90540"] {
            let mut q = RawSupportQuery {
                refno: Some(value.into()),
                ..Default::default()
            };
            assert!(q.parse(Operation::Position).is_err());
            q.suppo_type = Some("S1".into());
            assert_eq!(q.parse(Operation::Position).unwrap().dbnum, 7999);
            assert!(q.parse(Operation::Clamp).is_err());
        }
        for value in ["", "xx", "0/0", "24383/", "24383/abc", "1/2/3", "3_-1"] {
            let q = RawSupportQuery {
                refno: Some(value.into()),
                ..Default::default()
            };
            assert!(q.parse(Operation::Panel).is_err(), "{value}");
        }
        for value in ["NaN", "-0.5", "inf", "100001"] {
            let mut q = RawSupportQuery {
                refno: Some("24383_86525".into()),
                tolerance: Some(value.into()),
                ..Default::default()
            };
            assert!(q.parse(Operation::Panel).is_err(), "{value}");
            q.radius = q.tolerance.take();
            q.suppo_type = Some("S2".into());
            assert!(q.parse(Operation::Position).is_err());
        }
    }
}
