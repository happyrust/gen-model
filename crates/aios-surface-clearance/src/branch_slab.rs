//! 上下板的间隙仅在两个三角面具有公共投影的地方定义。
use super::{
    LeafMesh, Tri2dZ, intersect_triangles_xy, leaf_horizontal_tris, poly_area_and_centroid,
};

#[derive(Clone, Copy, Debug)]
pub struct Gap {
    pub from: [f32; 3],
    pub to: [f32; 3],
    pub distance: f32,
}
#[derive(Default, Debug)]
pub struct Floors {
    pub above: Option<Gap>,
    pub below: Option<Gap>,
}
impl Floors {
    fn record(&mut self, p: [f64; 2], z: f64, other: f64) {
        let distance = (other - z).abs() as f32;
        let gap = Gap {
            from: [p[0] as f32, p[1] as f32, z as f32],
            to: [p[0] as f32, p[1] as f32, other as f32],
            distance,
        };
        if other >= z && self.above.is_none_or(|h| distance < h.distance) {
            self.above = Some(gap);
        }
        if other <= z && self.below.is_none_or(|h| distance < h.distance) {
            self.below = Some(gap);
        }
    }

    fn consider(&mut self, a: &Tri2dZ, b: &Tri2dZ) {
        if !a.overlaps_xy(b) {
            return;
        }
        let polygon = intersect_triangles_xy(a, b);
        if polygon.len() < 3 || poly_area_and_centroid(&polygon).0 < 1e-9 {
            return;
        }
        // 高差在交多边形上是仿射函数。极值在顶点，异号边上的零点为接触点。
        let mut prev = *polygon.last().unwrap();
        let delta = |p: [f64; 2]| b.z_at(p[0], p[1]) - a.z_at(p[0], p[1]);
        for p in polygon {
            let (d, e) = (delta(prev), delta(p));
            if d * e < 0. {
                let t = d / (d - e);
                let xy = [
                    prev[0] + t * (p[0] - prev[0]),
                    prev[1] + t * (p[1] - prev[1]),
                ];
                let z = a.z_at(xy[0], xy[1]);
                self.record(xy, z, z);
                return;
            }
            self.record(p, a.z_at(p[0], p[1]), b.z_at(p[0], p[1]));
            prev = p;
        }
    }
}
/// 对同一片楼板只构造一次水平投影和按 X 排序的三角形索引。
pub struct Projection(Vec<(parry3d::bounding_volume::Aabb, Vec<Tri2dZ>)>);
impl Projection {
    pub fn new(leaves: &[LeafMesh]) -> Self {
        Self(
            leaves
                .iter()
                .map(|b| {
                    let mut tris = leaf_horizontal_tris(b);
                    tris.sort_by(|a, b| a.min_x.total_cmp(&b.min_x));
                    (*b.aabb(), tris)
                })
                .collect(),
        )
    }
    pub fn measure(&self, source: &[LeafMesh]) -> Floors {
        let mut hits = Floors::default();
        for a in source {
            let src = leaf_horizontal_tris(a);
            for (sb, tgt) in &self.0 {
                let sa = a.aabb();
                if (0..2).any(|i| sa.mins[i] > sb.maxs[i] || sa.maxs[i] < sb.mins[i]) {
                    continue;
                }
                for ta in &src {
                    for tb in &tgt[..tgt.partition_point(|t| t.min_x <= ta.max_x)] {
                        hits.consider(ta, tb);
                    }
                }
            }
        }
        hits
    }
}
pub fn measure(source: &[LeafMesh], target: &[LeafMesh]) -> Floors {
    Projection::new(target).measure(source)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Triangle;
    fn face(x: f32, z: f32, end: f32) -> Tri2dZ {
        Tri2dZ::from_triangle(&Triangle::new(
            [x, 0., z].into(),
            [x + 2., 0., end].into(),
            [x, 2., z].into(),
        ))
        .unwrap()
    }
    #[test]
    fn opening_excludes_both_edges_and_vertical_gaps_are_separate() {
        let mut gaps = Floors::default();
        let source = face(0., 100., 100.);
        for x in [-2., 2.] {
            gaps.consider(&source, &face(x, 101., 101.));
        }
        assert!(gaps.above.is_none() && gaps.below.is_none());
        gaps.consider(&source, &face(0., 130., 150.));
        gaps.consider(&source, &face(0., 60., 70.));
        assert_eq!(gaps.above.unwrap().distance, 30.);
        assert_eq!(gaps.below.unwrap().distance, 30.);
    }
    #[test]
    fn slope_crossing_between_vertices_is_zero() {
        let mut gaps = Floors::default();
        gaps.consider(&face(0., 0., 0.), &face(0., -5., 5.));
        assert_eq!(gaps.above.unwrap().distance, 0.);
        assert_eq!(gaps.below.unwrap().distance, 0.);
    }
}
