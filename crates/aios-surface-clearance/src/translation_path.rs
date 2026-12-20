//! 固定目标，对移动组做刚体平移和绕指定轴旋转。距离变化的绝对值不超过任一材料点位移的上界。
//! 对平移长度加旋转弧长上界 L、端点距离 a,b 的区间，任意中间姿态的距离下界为 max(0,(a+b-L)/2)。
//! 在端点附近和不能排除障碍的区间递归取样。预算耗尽时保留下界，禁止用采样最小值证明无干涉。
use crate::{ERROR_BOUND_MM, LeafMesh, aabb_min_distance};
use glam::{DQuat, DVec3};
use parry3d::{
    math::Isometry,
    query::{self, ClosestPoints},
};
use serde::{Deserialize, Serialize};

pub const MAX_VIA: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotationPath {
    pub pivot_mm: [f64; 3],
    pub axis: [f64; 3],
    /// 原位角度为零。每个中间点和终点各对应一个累计角度，保留方向和整圈。
    pub angles_deg: Vec<f64>,
}

impl RotationPath {
    pub fn validate(&self, via: &[[f32; 3]], end: [f32; 3]) -> Result<(), &'static str> {
        if via.len() > MAX_VIA
            || self.angles_deg.len() != via.len() + 1
            || self
                .pivot_mm
                .iter()
                .any(|n| !n.is_finite() || n.abs() > 1e7)
            || !DVec3::from_array(self.axis).length().is_finite()
            || DVec3::from_array(self.axis).length() < 1e-8
            || self
                .angles_deg
                .iter()
                .any(|a| !a.is_finite() || a.abs() > 3600.)
        {
            return Err("检查旋转中心、非零方向轴和各姿态角度，每个累计角度不超过 3600°");
        }
        let mut last = ([0.; 3], 0.);
        for (&p, &a) in via
            .iter()
            .chain(std::iter::once(&end))
            .zip(&self.angles_deg)
        {
            if p == last.0 && (a - last.1).abs() < 1e-7 {
                return Err("旋转路径不能包含相邻重复姿态");
            }
            last = (p, a);
        }
        Ok(())
    }

    fn radius(&self, source: &LeafMesh) -> f64 {
        let axis = DVec3::from_array(self.axis).normalize();
        let pivot = DVec3::from_array(self.pivot_mm);
        let b = source.aabb();
        let mut radius = 0_f64;
        for x in [b.mins.x, b.maxs.x] {
            for y in [b.mins.y, b.maxs.y] {
                for z in [b.mins.z, b.maxs.z] {
                    let point = DVec3::new(x as f64, y as f64, z as f64);
                    radius = radius.max((point - pivot).cross(axis).length());
                }
            }
        }
        radius
    }
    pub fn pose(&self, delta: [f32; 3], degrees: f64) -> Isometry<f32> {
        use parry3d::na::{Quaternion, Translation3, UnitQuaternion};
        let pivot = DVec3::from_array(self.pivot_mm);
        let q = DQuat::from_axis_angle(
            DVec3::from_array(self.axis).normalize(),
            degrees.rem_euclid(360.).to_radians(),
        );
        let offset = (DVec3::from(delta.map(f64::from)) + pivot - q * pivot).as_vec3();
        Isometry::from_parts(
            Translation3::new(offset.x, offset.y, offset.z),
            UnitQuaternion::new_normalize(Quaternion::new(
                q.w as f32, q.x as f32, q.y as f32, q.z as f32,
            )),
        )
    }
}

const MAX_SAMPLES: usize = 257;
const MAX_PAIRS: usize = 2_000_000;
const STEP_MM: f64 = 0.25;

#[derive(Clone, Debug, Serialize)]
pub struct Witness {
    pub segment: usize,
    pub fraction: f64,
    pub travel_mm: f64,
    pub delta_mm: [f64; 3],
    pub angle_deg: f64,
    pub source: String,
    pub target: String,
    pub sessions: [Option<i64>; 2],
    pub distance_mm: f64,
    pub remaining_mm: f64,
    pub intersects: bool,
    pub points_mm: Option<[[f32; 3]; 2]>,
}

#[derive(Debug, Serialize)]
pub struct PathReport {
    pub method: &'static str,
    pub status: &'static str,
    pub length_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<RotationPath>,
    pub radius_bound_mm: f64,
    pub translation_mm: f64,
    pub travel_metric: &'static str,
    pub samples: usize,
    pub unresolved: usize,
    pub budget_exhausted: bool,
    pub tolerance_mm: f64,
    pub lower_mm: f64,
    pub minimum: Witness,
    pub first_hit: Option<Witness>,
    pub first_possible_mm: Option<f64>,
    pub waypoints_mm: Vec<[f32; 3]>,
}

struct Sweep<'a> {
    cancelled: &'a dyn Fn() -> bool,
    moving: &'a [LeafMesh],
    rotation: Option<&'a RotationPath>,
    radii: Vec<f64>,
    fixed: &'a [LeafMesh],
    pad: f64,
    epsilon: f64,
    samples: usize,
    pairs: usize,
    min: Option<Witness>,
    first: Option<Witness>,
    possible: Option<f64>,
    unresolved: usize,
    exhausted: bool,
    lower: f64,
}

impl Sweep<'_> {
    fn sample(
        &mut self,
        delta: DVec3,
        segment: usize,
        fraction: f64,
        travel_mm: f64,
        angle_deg: f64,
    ) -> Result<Witness, &'static str> {
        let point = delta.as_vec3();
        let pose = self.rotation.map_or_else(
            || Isometry::translation(point.x, point.y, point.z),
            |r| r.pose(point.to_array(), angle_deg),
        );
        let id = Isometry::identity();
        let mut best: Option<Witness> = None;
        self.samples += 1;
        self.pairs += self.moving.len() * self.fixed.len();
        'outer: for a in self.moving {
            let bounds = a.aabb().transform_by(&pose);
            for b in self.fixed {
                if (self.cancelled)() {
                    return Err("已中止路径检查");
                }
                if best.as_ref().is_some_and(|r| {
                    f64::from(aabb_min_distance(&bounds, b.aabb())) > r.distance_mm + self.epsilon
                }) {
                    continue;
                }
                let hit = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    query::closest_points(&pose, &*a.mesh, &id, &*b.mesh, f32::MAX)
                }))
                .map_err(|_| "运动检查的网格求距未完成")?
                .map_err(|_| "运动检查不支持该网格")?;
                let (distance_mm, points_mm, intersects) = match hit {
                    ClosestPoints::Intersecting => (0., None, true),
                    ClosestPoints::WithinMargin(x, y) => {
                        let d = (x - y).norm();
                        if !d.is_finite() {
                            return Err("运动检查测点非有限");
                        }
                        (f64::from(d), Some([x.into(), y.into()]), false)
                    }
                    ClosestPoints::Disjoint => return Err("运动检查无法确定最近点"),
                };
                if best
                    .as_ref()
                    .is_some_and(|w| w.distance_mm <= distance_mm && !intersects)
                {
                    continue;
                }
                best = Some(Witness {
                    segment,
                    fraction,
                    travel_mm,
                    delta_mm: delta.into(),
                    angle_deg,
                    source: a.refno.clone(),
                    target: b.refno.clone(),
                    sessions: [a.model_sesno, b.model_sesno],
                    distance_mm,
                    remaining_mm: distance_mm - self.pad,
                    intersects,
                    points_mm,
                });
                if intersects {
                    break 'outer;
                }
            }
        }
        let w = best.ok_or("缺少可测网格")?;
        if self.min.as_ref().is_none_or(|m| {
            w.distance_mm < m.distance_mm
                || (w.distance_mm == m.distance_mm && w.travel_mm < m.travel_mm)
        }) {
            self.min = Some(w.clone());
        }
        if (w.intersects || w.remaining_mm <= 0.)
            && self
                .first
                .as_ref()
                .is_none_or(|h| h.travel_mm > w.travel_mm)
        {
            self.first = Some(w.clone());
        }
        Ok(w)
    }
    fn refine(
        &mut self,
        index: usize,
        a: &Witness,
        b: &Witness,
        depth: usize,
    ) -> Result<(), &'static str> {
        if (self.cancelled)() {
            return Err("已中止路径检查");
        }
        let length = b.travel_mm - a.travel_mm;
        let left = DVec3::from_array(a.delta_mm);
        let right = DVec3::from_array(b.delta_mm);
        // 整段平移的扫掠盒可给出方向相关的下界，平行掠过长墙时无需反复对半切分。
        let mut box_gap = f64::INFINITY;
        let sweep_rotation = self.rotation.map(|r| {
            (
                r.pose(left.as_vec3().to_array(), a.angle_deg),
                r.pose(right.as_vec3().to_array(), b.angle_deg),
                (b.angle_deg - a.angle_deg).to_radians().abs(),
            )
        });
        'moving: for (index, source) in self.moving.iter().enumerate() {
            let bounds = source.aabb();
            let (lo, hi) = if let Some((p, q, theta)) = &sweep_rotation {
                // 线性插值误差 <= max |p''(t)| / 8。对整圈及多圈仍不能只并端点盒。
                let x = bounds.transform_by(p);
                let y = bounds.transform_by(q);
                let sagitta = self.radii[index] * (theta * theta / 8.).min(2.);
                let lo = DVec3::from_array(std::array::from_fn(|k| {
                    f64::from(x.mins[k].min(y.mins[k])) - sagitta
                }));
                let hi = DVec3::from_array(std::array::from_fn(|k| {
                    f64::from(x.maxs[k].max(y.maxs[k])) + sagitta
                }));
                (lo, hi)
            } else {
                let lo = DVec3::new(
                    bounds.mins.x as f64,
                    bounds.mins.y as f64,
                    bounds.mins.z as f64,
                ) + left.min(right);
                let hi = DVec3::new(
                    bounds.maxs.x as f64,
                    bounds.maxs.y as f64,
                    bounds.maxs.z as f64,
                ) + left.max(right);
                (lo, hi)
            };
            for target in self.fixed {
                let b = target.aabb();
                let mut squared = 0.;
                for k in 0..3 {
                    let d = (lo[k] - f64::from(b.maxs[k]))
                        .max(f64::from(b.mins[k]) - hi[k])
                        .max(0.);
                    squared += d * d;
                }
                box_gap = box_gap.min(squared.sqrt());
                if box_gap == 0. {
                    break 'moving;
                }
            }
        }
        let bound =
            ((a.distance_mm + b.distance_mm - length) / 2.).max(box_gap) - self.pad - self.epsilon;
        let contact = a.intersects || b.intersects || a.remaining_mm <= 0. || b.remaining_mm <= 0.;
        let can_reduce = self
            .min
            .as_ref()
            .is_some_and(|w| w.remaining_mm - bound > STEP_MM + self.epsilon);
        let before_hit = self
            .first
            .as_ref()
            .is_none_or(|h| a.travel_mm < h.travel_mm);
        let needed = (bound <= 0. && before_hit) || can_reduce;
        let exhausted = self.samples >= MAX_SAMPLES
            || self.pairs + self.moving.len() * self.fixed.len() > MAX_PAIRS
            || depth >= 32;
        if !needed || length <= STEP_MM || exhausted {
            self.lower = self.lower.min(bound);
            if bound <= 0. {
                self.possible = Some(self.possible.map_or(a.travel_mm, |d| d.min(a.travel_mm)));
                if !contact && before_hit {
                    self.unresolved += 1;
                }
            }
            if needed && exhausted && length > STEP_MM {
                self.exhausted = true;
            }
            return Ok(());
        }
        let f0 = if a.segment == index { a.fraction } else { 0. };
        let middle = self.sample(
            (left + right) * 0.5,
            index,
            (f0 + b.fraction) * 0.5,
            a.travel_mm + length * 0.5,
            (a.angle_deg + b.angle_deg) * 0.5,
        )?;
        self.refine(index, a, &middle, depth + 1)?;
        self.refine(index, &middle, b, depth + 1)
    }
}

pub fn trace(
    moving: &[LeafMesh],
    fixed: &[LeafMesh],
    vias: &[[f32; 3]],
    end: [f32; 3],
    layer: [f32; 2],
) -> Result<PathReport, &'static str> {
    trace_interruptible(moving, fixed, vias, end, layer, &|| false)
}

pub fn trace_interruptible(
    moving: &[LeafMesh],
    fixed: &[LeafMesh],
    vias: &[[f32; 3]],
    end: [f32; 3],
    layer: [f32; 2],
    cancelled: &dyn Fn() -> bool,
) -> Result<PathReport, &'static str> {
    trace_motion(moving, fixed, vias, end, layer, None, cancelled)
}

pub fn trace_motion(
    moving: &[LeafMesh],
    fixed: &[LeafMesh],
    vias: &[[f32; 3]],
    end: [f32; 3],
    layer: [f32; 2],
    rotation: Option<&RotationPath>,
    cancelled: &dyn Fn() -> bool,
) -> Result<PathReport, &'static str> {
    if let Some(r) = rotation {
        r.validate(vias, end)?;
    }
    if vias.len() > MAX_VIA
        || moving.is_empty()
        || fixed.is_empty()
        || layer.iter().any(|x| !(0.0..=1000.0).contains(x))
    {
        return Err("路径点、实体或厚度无效");
    }
    let mut waypoints = vec![[0.; 3]];
    for &p in vias.iter().chain(std::iter::once(&end)) {
        if p.iter().any(|v| !v.is_finite() || v.abs() > 1e6)
            || rotation.is_none() && waypoints.last() == Some(&p)
        {
            return Err("路径存在无效坐标或连续重复点");
        }
        waypoints.push(p);
    }
    if moving
        .len()
        .saturating_mul(fixed.len())
        .saturating_mul(waypoints.len())
        > MAX_PAIRS
    {
        return Err("路径组合过多，请减少选件");
    }
    let scale = moving
        .iter()
        .chain(fixed)
        .map(|l| {
            let a = l.aabb();
            a.mins.coords.abs().max().max(a.maxs.coords.abs().max())
        })
        .fold(0f32, f32::max);
    let max_delta = waypoints
        .iter()
        .flatten()
        .map(|n| n.abs())
        .fold(0f32, f32::max);
    let radii: Vec<f64> = rotation
        .map(|r| moving.iter().map(|s| r.radius(s)).collect())
        .unwrap_or_default();
    let radius_bound_mm = radii.iter().copied().fold(0., f64::max);
    let epsilon = f64::from(ERROR_BOUND_MM)
        + f64::from(scale + max_delta) * f64::from(f32::EPSILON) * 4.
        + if rotation.is_some() {
            (f64::from(scale + max_delta) + radius_bound_mm) * f64::from(f32::EPSILON) * 16.
        } else {
            0.
        };
    let pad = f64::from(layer[0]) + f64::from(layer[1]);
    let mut sweep = Sweep {
        rotation,
        radii,
        cancelled,
        moving,
        fixed,
        pad,
        epsilon,
        samples: 0,
        pairs: 0,
        min: None,
        first: None,
        possible: None,
        unresolved: 0,
        exhausted: false,
        lower: f64::INFINITY,
    };
    let mut endpoints = vec![sweep.sample(DVec3::ZERO, 0, 0., 0., 0.)?];
    let mut length = 0.;
    let mut translation_mm = 0.;
    let mut previous_angle = 0.;
    for (i, chunk) in waypoints.windows(2).enumerate() {
        let a = DVec3::from(chunk[0].map(f64::from));
        let b = DVec3::from(chunk[1].map(f64::from));
        let angle = rotation.map_or(0., |r| r.angles_deg[i]);
        let straight = a.distance(b);
        translation_mm += straight;
        let step = straight + radius_bound_mm * (angle - previous_angle).to_radians().abs();
        if !step.is_finite() || length + step <= length {
            return Err("姿态行程无法核实");
        }
        length += step;
        previous_angle = angle;
        endpoints.push(sweep.sample(b, i, 1., length, angle)?);
    }
    for (i, pair) in endpoints.windows(2).enumerate() {
        sweep.refine(i, &pair[0], &pair[1], 0)?;
    }
    let minimum = sweep.min.ok_or("未取得路径最小值")?;
    let lower = sweep.lower.min(minimum.remaining_mm);
    let status = if sweep.first.is_some() {
        "contact"
    } else if lower > 0. && sweep.unresolved == 0 && !sweep.exhausted {
        "separated"
    } else {
        "unresolved"
    };
    Ok(PathReport {
        method: if rotation.is_some() {
            "mesh-rigid-bounds"
        } else {
            "mesh-translation-bounds"
        },
        travel_metric: if rotation.is_some() {
            "point-travel-upper-bound"
        } else {
            "translation"
        },
        radius_bound_mm,
        translation_mm,
        rotation: rotation.cloned(),
        status,
        length_mm: length,
        samples: sweep.samples,
        unresolved: sweep.unresolved,
        budget_exhausted: sweep.exhausted,
        tolerance_mm: epsilon,
        lower_mm: lower,
        minimum,
        first_hit: sweep.first,
        first_possible_mm: sweep.possible,
        waypoints_mm: waypoints,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::box_mesh;
    use std::sync::Arc;
    fn cube(id: &str, x: f32) -> LeafMesh {
        LeafMesh {
            refno: id.into(),
            key: id.into(),
            noun: "BOX".into(),
            mesh: Arc::new(box_mesh([x, -10., -10.], [x + 20., 10., 10.])),
            model_sesno: Some(1),
        }
    }
    #[test]
    fn middle_collision_and_alternate_route() {
        let a = [cube("1_1", 0.)];
        let b = [cube("1_2", 100.)];
        let before = *a[0].aabb();
        let report = trace(&a, &b, &[], [200., 0., 0.], [0.; 2]).unwrap();
        assert_eq!(report.status, "contact");
        let hit = report.first_hit.unwrap();
        assert!((hit.travel_mm - 80.).abs() < 0.26);
        assert!(hit.intersects || hit.distance_mm == 0.);
        let safe = trace(
            &a,
            &b,
            &[[0., 100., 0.], [200., 100., 0.]],
            [200., 0., 0.],
            [0.; 2],
        )
        .unwrap();
        assert_eq!(safe.status, "separated");
        assert!(safe.lower_mm > 78.);
        assert_eq!(safe.length_mm, 400.);
        assert!(safe.first_hit.is_none());
        assert_eq!(*a[0].aabb(), before);
    }
    #[test]
    fn coatings_turn_a_gap_into_contact() {
        let a = [cube("1_1", 0.)];
        let b = [cube("1_2", 100.)];
        let report = trace(&a, &b, &[], [75., 0., 0.], [5., 5.]).unwrap();
        assert_eq!(report.status, "contact");
        assert!(
            report
                .first_hit
                .is_some_and(|w| (w.travel_mm - 70.).abs() < 0.26 && !w.intersects)
        );
        let near = trace(&a, &b, &[], [79.9, 0., 0.], [0.; 2]).unwrap();
        assert_eq!(near.status, "unresolved");
        assert!(trace(&a, &b, &[[0.; 3]], [15., 0., 0.], [0.; 2]).is_err());
        assert!(trace(&a, &b, &[[f32::INFINITY; 3]], [15., 0., 0.], [0.; 2]).is_err());
    }

    #[test]
    fn first_contact_is_ordered_by_travel_even_when_moving_backwards() {
        let moving = [cube("1_1", 200.)];
        let fixed = [cube("1_2", 100.), cube("1_3", 20.)];
        let path = trace(&moving, &fixed, &[[-200., 0., 0.]], [0., 0., 0.], [0.; 2]).unwrap();
        let hit = path.first_hit.unwrap();
        assert_eq!(hit.target, "1_2");
        assert_eq!(hit.segment, 0);
        assert!((80.0..80.26).contains(&hit.travel_mm));
        assert!(path.first_possible_mm.unwrap() <= hit.travel_mm);
        assert_eq!(path.length_mm, 400.);
        let at_start = trace(&moving, &[cube("1_4", 210.)], &[], [-100., 0., 0.], [0.; 2]).unwrap();
        assert_eq!(at_start.first_hit.unwrap().travel_mm, 0.);
        assert_eq!(at_start.first_possible_mm, Some(0.));
    }
    #[test]
    fn finite_sampling_cannot_certify_a_long_near_miss() {
        let moving = [cube("1_1", 0.)];
        let mut fixed = cube("1_2", 20.1);
        fixed.mesh = Arc::new(box_mesh([20.1, -10., -10.], [40., 10000., 10.]));
        let result = trace(&moving, &[fixed], &[], [0., 9000., 0.], [0.; 2]).unwrap();
        assert_eq!(result.status, "unresolved");
        assert!(result.budget_exhausted && result.samples <= MAX_SAMPLES);
        assert!(result.lower_mm <= 0. && result.unresolved > 0);
        assert_eq!(result.first_possible_mm, Some(0.));
        assert!(result.first_hit.is_none());
    }
    #[test]
    fn cancellation_and_invalid_inputs_never_return_partial_proof() {
        let a = [cube("1_1", 0.)];
        let b = [cube("1_2", 100.)];
        let count = std::cell::Cell::new(0);
        assert_eq!(
            trace_interruptible(&a, &b, &[], [200., 0., 0.], [0.; 2], &|| {
                count.set(count.get() + 1);
                count.get() > 2
            })
            .unwrap_err(),
            "已中止路径检查"
        );
        assert!(trace(&a, &b, &[], [0.; 3], [0.; 2]).is_err());
        assert!(trace(&a, &b, &[[2., 0., 0.]; MAX_VIA + 1], [1., 0., 0.], [0.; 2]).is_err());
        assert!(trace(&a, &b, &[], [1., 0., 0.], [f32::NAN, 0.]).is_err());
        assert!(trace(&a, &b, &[], [1., 0., 0.], [0., -1.]).is_err());
        assert!(trace(&a, &b, &[], [1_000_001., 0., 0.], [0.; 2]).is_err());
    }

    #[test]
    fn signed_rotations_move_around_the_designed_pivot_and_keep_the_original() {
        let a = [cube("1_1", 100.)];
        let mut obstacle = cube("1_2", -10.);
        obstacle.mesh = Arc::new(box_mesh([-10., 100., -10.], [10., 120., 10.]));
        let b = [obstacle];
        let test = |angles: Vec<f64>, via: &[[f32; 3]]| {
            trace_motion(
                &a,
                &b,
                via,
                [0.; 3],
                [0.; 2],
                Some(&RotationPath {
                    axis: [0., 0., 2.],
                    pivot_mm: [0.; 3],
                    angles_deg: angles,
                }),
                &|| false,
            )
            .unwrap()
        };
        let original = *a[0].aabb();
        for angle in [180., 360., 720.] {
            let report = test(vec![angle], &[]);
            assert_eq!(report.status, "contact");
            let hit = report.first_hit.unwrap();
            assert!((75.0..91.0).contains(&hit.angle_deg), "{hit:?}");
            assert!(hit.intersects || hit.distance_mm == 0.);
            assert!(report.first_possible_mm.unwrap() <= hit.travel_mm);
            assert_eq!(report.translation_mm, 0.);
            assert!(report.length_mm >= 120. * angle.to_radians());
        }
        let reverse = test(vec![-180.], &[]);
        assert_eq!(reverse.status, "separated", "{reverse:?}");
        assert!(reverse.lower_mm > 0.);
        let back = test(vec![90., 0.], &[[0.; 3]]);
        assert_eq!(back.status, "contact");
        assert_eq!(*a[0].aabb(), original);
    }

    #[test]
    fn off_center_mixed_motion_and_invalid_axis() {
        let a = [cube("1_1", 100.)];
        let b = [cube("1_2", 400.)];
        let mut rotation = RotationPath {
            axis: [0., 0., 1.],
            pivot_mm: [110., 0., 0.],
            angles_deg: vec![180.],
        };
        let out = trace_motion(
            &a,
            &b,
            &[],
            [100., 0., 0.],
            [0.; 2],
            Some(&rotation),
            &|| false,
        )
        .unwrap();
        assert_eq!(out.status, "separated");
        assert!((out.minimum.distance_mm - 180.).abs() < 0.05);
        assert!((out.radius_bound_mm - 200_f64.sqrt()).abs() < 1e-6);
        assert!((out.translation_mm - 100.).abs() < 1e-6);
        assert_eq!(out.minimum.angle_deg, 180.);
        assert!(rotation.validate(&[[0.; 3]], [0.; 3]).is_err());
        rotation.angles_deg[0] = 0.;
        assert!(rotation.validate(&[], [0.; 3]).is_err());
        rotation.axis = [0.; 3];
        assert!(rotation.validate(&[], [1.; 3]).is_err());
        rotation.axis = [f64::NAN, 0., 1.];
        assert!(rotation.validate(&[], [1.; 3]).is_err());
    }
}
