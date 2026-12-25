//! 隐式管身不在普通空间树内，需补查未加载的管身索引及更新过的投影。
use crate::{
    model::memory_store::{ModelMemoryStore, ProjectionScope},
    model_domain::generation_root::refno_from_e3d,
    spatial::{query::is_negative_noun, tube_index::TubeIndexState},
};
use aios_core::RefU64;
use std::collections::{BTreeSet, HashSet};

#[derive(Default)]
pub struct Supplement {
    pub roots: BTreeSet<RefU64>,
    pub invalid: usize,
    pub index_ready: bool,
}

pub fn collect(
    low: [f32; 3],
    high: [f32; 3],
    index: &TubeIndexState,
    store: &ModelMemoryStore,
) -> Supplement {
    let mut add = Supplement::default();
    let inside = |a: [f32; 3], b: [f32; 3]| (0..3).all(|i| a[i] <= high[i] && low[i] <= b[i]);
    let mut projected = HashSet::new();
    for (root, bounds) in store.root_bounds(ProjectionScope::Current) {
        let id = refno_from_e3d(root).refno();
        projected.insert(id);
        if bounds.has_invalid_bounds {
            add.invalid += 1;
        }
        if !bounds.has_invalid_bounds && !bounds.bounds.is_some_and(|[a, b]| inside(a, b)) {
            continue;
        }
        for row in store.records_of_root(ProjectionScope::Current, root) {
            if is_negative_noun(&row.noun) {
                continue;
            }
            let [a, b] = row.world_bounds;
            if (0..3).any(|i| !a[i].is_finite() || !b[i].is_finite() || a[i] > b[i]) {
                add.invalid += 1;
                continue;
            }
            if !inside(a, b) {
                continue;
            }
            if row.mesh_id.is_empty() || row.tube.as_ref().is_some_and(|t| t.invalid) {
                add.invalid += 1;
            } else {
                add.roots.insert(id);
            }
        }
    }
    if let TubeIndexState::Ready(boxes) = index {
        add.index_ready = true;
        for (&id, bounds) in boxes.iter() {
            if !projected.contains(&id) && inside(bounds.mins.into(), bounds.maxs.into()) {
                add.roots.insert(id);
            }
        }
    }
    add
}

#[cfg(test)]
mod tests {
    use super::*;
    use parry3d::bounding_volume::Aabb;
    use std::{collections::HashMap, sync::Arc};
    #[test]
    fn midspan_and_missing_index() {
        let id = RefU64::from_two_nums(4000000020, 1);
        let memory = ModelMemoryStore::default();
        let probe = |state| collect([-10.; 3], [10.; 3], state, &memory);
        assert!(!probe(&TubeIndexState::Building).index_ready);
        let state = TubeIndexState::Ready(Arc::new(HashMap::from([
            (
                id,
                Aabb::new([-5000., -5., -5.].into(), [5000., 5., 5.].into()),
            ),
            (RefU64(2), Aabb::new([20.; 3].into(), [30.; 3].into())),
        ])));
        let hit = probe(&state);
        assert!(hit.index_ready);
        assert_eq!(hit.roots, BTreeSet::from([id]));
    }
}
