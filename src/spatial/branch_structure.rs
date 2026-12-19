//! 按段从同一版空间树提取所有可能障碍。专业、属主、网格读取均放在锁外。
use super::query::{self, SpatialQueryError};
use aios_core::RefU64;
use parry3d::bounding_volume::Aabb;
use std::collections::HashSet;
#[derive(Clone)]
pub struct Entry {
    pub id: RefU64,
    pub noun: String,
    pub bounds: Aabb,
}
pub async fn scan(
    probes: &[Aabb],
    radius: f32,
    excluded: &HashSet<RefU64>,
) -> Result<(Vec<Vec<Entry>>, bool), SpatialQueryError> {
    query::with_global_tree(|tree, state| {
        if !matches!(
            state,
            super::state::SpatialTreeState::Ready | super::state::SpatialTreeState::ReadyEmpty
        ) {
            return Err(SpatialQueryError::NotReady(state));
        }
        let mut budget = query::CANDIDATE_CAP;
        let mut truncated = false;
        let mut result = Vec::with_capacity(probes.len());
        for a in probes {
            let mut hits = vec![];
            let delta = parry3d::math::Vector::repeat(radius);
            let probe = Aabb::new(a.mins - delta, a.maxs + delta);
            for item in tree.locate_intersecting_bounds(&probe) {
                if budget == 0 {
                    truncated = true;
                    break;
                }
                budget -= 1;
                if excluded.contains(&item.refno) {
                    continue;
                }
                let noun = item.noun.trim().to_ascii_uppercase();
                if matches!(
                    noun.as_str(),
                    "WALL"
                        | "GWALL"
                        | "STWALL"
                        | "CWALL"
                        | "PANE"
                        | "FLOOR"
                        | "SLAB"
                        | "SCTN"
                        | "GENSEC"
                        | "COLU"
                        | "COLUMN"
                        | "BEAM"
                ) {
                    hits.push(Entry {
                        id: item.refno,
                        noun,
                        bounds: item.aabb,
                    });
                }
            }
            result.push(hits);
        }
        Ok((result, truncated))
    })
    .await
}
