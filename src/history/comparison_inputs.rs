//! Endpoint evidence for history comparisons. A displayed value (possibly
//! derived or rounded) alone cannot tell us what the generator has read.
//! Persist only per-class digests of the stable, typed model inputs. Do not
//! add the chronological events between A and B: edits can cancel out.
use super::unit_versions::UnitVersionImpact as Impact;
use crate::e3d_direct::e3d_collector::read_ele_data;
use crate::model_domain::model_impact::{
    AttributeEffect, attribute_is_metadata_only, classify_attribute_effect, is_loop_container_noun,
    normalize_attribute_name,
};
use aios_core::pdms_types::RefU64;
use anyhow::{Context, Result};
use e3d_io::{db_element::DbSet, refno::RefNo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(super) struct Inputs {
    mesh: String,
    placement: String,
    metadata: String,
    uda: String,
}

fn digest(v: impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&v)?)))
}

impl Inputs {
    pub(super) fn read(set: &Arc<DbSet>, id: RefNo, noun: &str) -> Result<Self> {
        let key = RefU64::from_two_nums(id.word0, id.word1);
        let data = read_ele_data(set, key)?.with_context(|| format!("缺少 {id} 的模型输入"))?;
        let mut mesh = BTreeMap::new();
        let mut placement = BTreeMap::new();
        let mut metadata = BTreeMap::new();
        for (explicit, attrs) in [(false, data.att_map()), (true, data.explicit_attmap())] {
            for (name, value) in &attrs.map {
                let attr = normalize_attribute_name(name);
                let bucket = if attribute_is_metadata_only(&attr) {
                    &mut metadata
                } else if classify_attribute_effect(&attr) == AttributeEffect::TransformOnly
                    && !is_loop_container_noun(noun)
                {
                    &mut placement
                } else {
                    &mut mesh
                };
                bucket.insert((explicit, name), value);
            }
        }
        let mut uda: Vec<_> = data
            .uda_atts()
            .iter()
            .map(|a| (a.hash_val, &a.value))
            .collect();
        uda.sort_by_key(|a| a.0);
        Ok(Self {
            mesh: digest((noun, mesh.into_iter().collect::<Vec<_>>()))?,
            placement: digest(placement.into_iter().collect::<Vec<_>>())?,
            metadata: digest(metadata.into_iter().collect::<Vec<_>>())?,
            uda: digest(uda)?,
        })
    }

    pub(super) fn compare(&self, other: &Self, structural: bool, visible: bool) -> Option<Impact> {
        if structural || self.mesh != other.mesh || self.uda != other.uda {
            // Unknown numeric UDAs may feed a primitive: check the owning unit.
            Some(Impact::Mesh)
        } else if self.placement != other.placement {
            Some(Impact::Placement)
        } else if visible || self.metadata != other.metadata {
            Some(Impact::Noop)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn net_effect_is_not_the_sum_of_intermediate_events() {
        let a = Inputs {
            mesh: "a".into(),
            placement: "a".into(),
            metadata: "a".into(),
            uda: "a".into(),
        };
        let mut b = a.clone();
        b.placement = "b".into();
        assert_eq!(a.compare(&b, false, true), Some(Impact::Placement));
        assert_eq!(a.compare(&a, false, false), None);
        assert_eq!(a.compare(&a, false, true), Some(Impact::Noop));
        assert_eq!(a.compare(&a, true, false), Some(Impact::Mesh));
        b.uda = "b".into();
        assert_eq!(a.compare(&b, false, false), Some(Impact::Mesh));
    }
}
