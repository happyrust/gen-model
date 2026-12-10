use crate::consts::*;
use crate::{fast_model::query::get_generic_type, fast_model::{SEND_INST_SIZE, shared}};
use aios_core::RefU64;
use aios_core::geometry::*;
use aios_core::options::DbOption;
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::pdms_types::*;
use aios_core::prim_geo::{Extrusion, Revolution};
use aios_core::shape::pdms_shape::{BrepShapeTrait, VerifiedShape};
use bevy_transform::components::Transform;
use dashmap::DashMap;
use glam::Vec3;
use parry3d::bounding_volume::*;
use std::mem::take;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, RwLock};

#[cfg(test)]
mod tests {
    use aios_core::prim_geo::wire::gen_polyline;
    use glam::Vec3;

    #[test]
    fn structural_floor_extreme_fillet_remains_finite() {
        let vertices = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 24450.0, 0.0),
            Vec3::new(24450.0, 24450.0, 24450.0),
            Vec3::new(24450.0, 0.0, 0.0),
        ];
        let polyline = gen_polyline(&vertices).expect("extreme fillet must remain renderable");
        assert!(polyline.vertex_data.len() >= 3);
        assert!(
            polyline
                .vertex_data
                .iter()
                .all(|vertex| vertex.x.is_finite()
                    && vertex.y.is_finite()
                    && vertex.bulge.is_finite())
        );

        {
            use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
            use aios_core::prim_geo::Extrusion;
            let param = PdmsGeoParam::PrimExtrusion(Extrusion { verts: vec![vertices], height: 100.0,..Default::default() });
            let mesh = aios_mesh_tessellate::manifold_tessellate::tessellate_libgm_param(&param)
                .expect("extrusion must tessellate").expect("an extrusion is a shape, not the not-a-shape verdict");
            assert!(
                mesh.vertices
                    .iter()
                    .all(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite()),
                "extreme fillet must not leak non-finite vertices into the mesh"
            );
            let aabb = aios_mesh_tessellate::mesh_primitives::compute_aabb(&mesh.vertices)
                .expect("a non-empty mesh must yield an aabb");
            assert!(aabb.mins.coords.iter().all(|value| value.is_finite()));
            assert!(aabb.maxs.coords.iter().all(|value| value.is_finite()));
        }
    }
}
