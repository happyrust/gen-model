use crate::LeafMesh;
use glam::Vec3;
use parry3d::{
    math::{Isometry, Vector},
    na::{Matrix3, Translation3, UnitQuaternion},
    query::{ClosestPoints, closest_points},
    shape::{Cuboid, Cylinder, Shape},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ShapeKind {
    Box,
    Cylinder,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pose {
    center_mm: [f32; 3],
    axis: [f32; 3],
    up: [f32; 3],
    size_mm: [f32; 3],
    shape: ShapeKind,
}
pub struct Solid {
    pub position: Isometry<f32>,
    pub shape: Box<dyn Shape>,
}
fn unit(v: Vec3) -> Option<Vec3> {
    v.is_finite().then(|| v.try_normalize()).flatten()
}
fn vec(v: Vec3) -> Vector<f32> {
    Vector::new(v.x, v.y, v.z)
}
impl Pose {
    pub fn solid(&self) -> Option<Solid> {
        let center = Vec3::from_array(self.center_mm);
        if !center.is_finite()
            || center.abs().max_element() > 1e8
            || !self
                .size_mm
                .iter()
                .all(|s| s.is_finite() && *s > 0.0 && *s <= 100000.0)
        {
            return None;
        }
        let x = unit(self.axis.into())?;
        let y = unit(Vec3::from_array(self.up).cross(x))?;
        let z = x.cross(y);
        let [a, b, c] = self.size_mm.map(|v| v * 0.5);
        let (basis, shape): (_, Box<dyn Shape>) = match self.shape {
            ShapeKind::Box => (
                [vec(x), vec(y), vec(z)],
                Box::new(Cuboid::new(Vector::new(a, b, c))),
            ),
            ShapeKind::Cylinder if (b - c).abs() < 0.001 => {
                ([vec(-y), vec(x), vec(z)], Box::new(Cylinder::new(a, b)))
            }
            _ => return None,
        };
        let rotation = UnitQuaternion::from_matrix(&Matrix3::from_columns(&basis));
        Some(Solid {
            position: Isometry::from_parts(Translation3::from(vec(center)), rotation),
            shape,
        })
    }
}
#[derive(Serialize)]
pub struct Hit {
    pub refno: String,
    noun: String,
    pose: usize,
    pub distance_mm: f32,
    pub intersects: bool,
    source_point_mm: Option<[f32; 3]>,
    target_point_mm: Option<[f32; 3]>,
    model_sesno: Option<i64>,
}
pub fn measure(poses: &[Solid], leaf: &LeafMesh, search: f32) -> Result<Option<Hit>, &'static str> {
    let identity = Isometry::identity();
    let mut best = None;
    let mut upper = search;
    for (pose, solid) in poses.iter().enumerate() {
        let bounds = solid.shape.compute_aabb(&solid.position);
        if crate::aabb_min_distance(&bounds, leaf.aabb()) > upper {
            continue;
        }
        // 组合形状的有限 margin 查空时可能触发底层断言。逐三角形复核，并用盒距离裁剪。
        for tri in leaf.mesh.triangles() {
            let lower = crate::aabb_min_distance(&bounds, &tri.compute_local_aabb());
            if lower > upper {
                continue;
            }
            let result = closest_points(
                &solid.position,
                solid.shape.as_ref(),
                &identity,
                &tri,
                f32::MAX,
            )
            .map_err(|_| "不支持的障碍物几何")?;
            let (distance_mm, intersects, source_point_mm, target_point_mm) = match result {
                ClosestPoints::Disjoint => continue,
                ClosestPoints::Intersecting => (0., true, None, None),
                ClosestPoints::WithinMargin(p, q) => {
                    let d = (p - q).norm();
                    if !d.is_finite() {
                        return Err("空间距离非有限");
                    }
                    if d > upper {
                        continue;
                    }
                    (d, false, Some([p.x, p.y, p.z]), Some([q.x, q.y, q.z]))
                }
            };
            upper = distance_mm;
            best = Some(Hit {
                refno: leaf.refno.replace('/', "_"),
                noun: leaf.noun.clone(),
                pose,
                distance_mm,
                intersects,
                source_point_mm,
                target_point_mm,
                model_sesno: leaf.model_sesno,
            });
            if intersects {
                return Ok(best);
            }
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use parry3d::{math::Point, shape::TriMesh};
    fn pose() -> Pose {
        Pose {
            center_mm: [0.; 3],
            axis: [1., 0., 0.],
            up: [0., 0., 1.],
            size_mm: [40., 20., 20.],
            shape: ShapeKind::Box,
        }
    }
    fn obstacle(x: f32) -> LeafMesh {
        let vertices = vec![
            Point::new(x, -100., -100.),
            Point::new(x, 100., -100.),
            Point::new(x, 0., 100.),
        ];
        let mesh = TriMesh::new(vertices, vec![[0, 1, 2]]);
        LeafMesh {
            refno: "1/2".into(),
            noun: "WALL".into(),
            key: "r".into(),
            mesh: std::sync::Arc::new(mesh),
            model_sesno: Some(2),
        }
    }
    #[test]
    fn directed_solids_have_finite_witnesses() {
        for shape in [ShapeKind::Box, ShapeKind::Cylinder] {
            let mut a = pose();
            a.shape = shape;
            let solids = [a.solid().unwrap()];
            let h = measure(&solids, &obstacle(30.), 40.).unwrap().unwrap();
            assert!((h.distance_mm - 10.).abs() < 0.01);
            assert!((h.target_point_mm.unwrap()[0] - 30.).abs() < 0.01);
            assert!(
                measure(&solids, &obstacle(10.), 40.)
                    .unwrap()
                    .unwrap()
                    .intersects
            );
            assert!(measure(&solids, &obstacle(80.), 10.).unwrap().is_none());
        }
    }
    #[test]
    fn motion_and_invalid_axis() {
        let mut b = pose();
        b.center_mm[0] = 40.;
        let h = measure(
            &[pose().solid().unwrap(), b.solid().unwrap()],
            &obstacle(50.),
            50.,
        )
        .unwrap()
        .unwrap();
        assert_eq!(h.pose, 1);
        b.up = b.axis;
        assert!(b.solid().is_none());
        b.up = [0., 0., 1.];
        b.size_mm[0] = 0.;
        assert!(b.solid().is_none());
    }

    #[test]
    #[ignore = "设置本机网格及模型记录路径后对照"]
    fn local_ams_mesh_probe() {
        let file = std::env::var("CLEARANCE_PROBE_RECORDS").unwrap();
        let folder = std::env::var("CLEARANCE_PROBE_MESHES").unwrap();
        let d: serde_json::Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let mut rows = Vec::new();
        for item in d["items"].as_array().unwrap() {
            let key = item["refno"].as_str().unwrap().to_string();
            rows.push(crate::LeafRow {
                key: key.clone(),
                refno: key,
                noun: item["generic"].as_str().unwrap().into(),
                world_trans: Some(item["world_trans"].clone()),
                model_sesno: None,
                insts: item["insts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| {
                        (
                            i["geo_hash"].as_str().unwrap().to_string(),
                            Some(i["transform"].clone()),
                        )
                    })
                    .collect(),
                placement_fingerprint: 0,
            });
        }
        let mut warnings = vec![];
        let leaves = crate::build_leaf_meshes(&rows, std::path::Path::new(&folder), &mut warnings);
        assert!(!leaves.is_empty());
        let mut pairs = 0;
        for leaf in &leaves {
            let bbox = leaf.aabb();
            let mut a = pose();
            a.center_mm = [bbox.maxs.x + 30., bbox.center().y, bbox.center().z];
            let h = measure(&[a.solid().unwrap()], leaf, 5000.)
                .unwrap()
                .unwrap();
            assert!(h.distance_mm >= 9.98 && !h.intersects);
            let p = h.target_point_mm.unwrap();
            let q = h.source_point_mm.unwrap();
            let v = Vec3::from_array(q) - Vec3::from_array(p);
            assert!((v.length() - h.distance_mm).abs() < 0.01);
            assert!(leaf.mesh.triangles().any(|tri| {
                parry3d::query::PointQuery::distance_to_local_point(
                    &tri,
                    &Point::new(p[0], p[1], p[2]),
                    true,
                ) < 0.05
            }));
            let original = *leaf.aabb();
            let mut moved = crate::LeafMesh {
                refno: leaf.refno.clone(),
                key: leaf.key.clone(),
                noun: leaf.noun.clone(),
                mesh: leaf.mesh.clone(),
                model_sesno: leaf.model_sesno,
            };
            std::sync::Arc::make_mut(&mut moved.mesh)
                .transform_vertices(&translation([10., 0., 0.]));
            assert_eq!(*leaf.aabb(), original);
            assert!((moved.aabb().maxs.x - original.maxs.x - 10.).abs() < 0.05);
            a.center_mm[0] += 10.;
            let second = measure(&[a.solid().unwrap()], &moved, 5000.)
                .unwrap()
                .unwrap();
            assert!(!second.intersects);
            assert!((h.distance_mm - second.distance_mm).abs() < 0.5);
            pairs += 1;
        }
        println!(
            "AMS verified {} mesh witnesses, {} warnings",
            pairs,
            warnings.len()
        );
    }
}

pub fn translation(delta: [f32; 3]) -> Isometry<f32> {
    Isometry::translation(delta[0], delta[1], delta[2])
}
