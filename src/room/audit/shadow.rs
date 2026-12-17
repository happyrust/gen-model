//! 按房间 RefNo 汇总多片面板，按构件 RefNo 汇总实例。仅供手动任务对比，绝不写生产边。
use super::{
    AuditReport, PlantMesh,
    oracle::{self, Solid},
};
use crate::room::model::{MemoryRoomCalculator, RoomInput};
use aios_mesh_tessellate::manifold_csg::plant_mesh_to_manifold;
use anyhow::{Result, ensure};
use e3d_model::csg::Manifold;
use glam::DMat4;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

struct Group {
    parts: Vec<Solid>,
    union: Manifold,
}

impl Group {
    fn build(mut inputs: Vec<(PlantMesh, DMat4)>) -> Result<Self> {
        ensure!(!inputs.is_empty(), "没有有效网格");
        let parts = inputs
            .iter()
            .map(|(mesh, m)| Solid::build(mesh, *m))
            .collect::<Result<Vec<_>>>()?;
        // 镜像与反向闭壳先恢复外向绕序，保留内腔与外壳的相对方向。
        for ((mesh, _), part) in inputs.iter_mut().zip(&parts) {
            if part.signed < 0. {
                for face in mesh.indices.chunks_exact_mut(3) {
                    face.swap(1, 2);
                }
            }
        }
        Ok(Self {
            parts,
            union: Self::combine(inputs)?,
        })
    }

    fn panels(meshes: Vec<PlantMesh>) -> Result<Self> {
        let mut inputs = Vec::new();
        for mesh in meshes {
            for shell in separate_touching_shells(mesh)? {
                inputs.push((shell, DMat4::IDENTITY));
            }
        }
        Self::build(inputs)
    }

    fn combine(inputs: Vec<(PlantMesh, DMat4)>) -> Result<Manifold> {
        let mut union: Option<Manifold> = None;
        for (mesh, m) in inputs {
            let next = plant_mesh_to_manifold(&mesh, m)?;
            next.status()
                .map_err(|e| anyhow::anyhow!("实体转换失败 {e:?}"))?;
            let combined = match union {
                None => next,
                Some(previous) => previous.union(&next),
            };
            combined
                .status()
                .map_err(|e| anyhow::anyhow!("实体并集失败 {e:?}"))?;
            ensure!(
                combined.volume() > 0. && combined.volume().is_finite(),
                "并集无有效体积"
            );
            union = Some(combined);
        }
        union.ok_or_else(|| anyhow::anyhow!("没有有效网格"))
    }

    fn fraction(&self, room: &Self) -> Result<f64> {
        let elem = &self.union;
        let intersection = elem.intersection(&room.union);
        intersection
            .status()
            .map_err(|e| anyhow::anyhow!("求交失败 {e:?}"))?;
        let f = intersection.volume() / elem.volume();
        ensure!(
            f.is_finite() && (-1e-10..=1.0000000001).contains(&f),
            "无效比例 {f}"
        );
        Ok(f.clamp(0., 1.))
    }
}

/// 只沿恰有两面共用的棱连通三角形。多壳共棱必须能拆回各自闭合、
/// 同向且内部可分离的壳，才可作为并集，避免把内腔填实。
fn separate_touching_shells(mesh: PlantMesh) -> Result<Vec<PlantMesh>> {
    let mut edges = BTreeMap::<_, Vec<usize>>::new();
    for (index, face) in mesh.indices.chunks_exact(3).enumerate() {
        for i in 0..3 {
            let (a, b) = (face[i], face[(i + 1) % 3]);
            edges.entry((a.min(b), a.max(b))).or_default().push(index);
        }
    }
    if edges.values().all(|v| v.len() <= 2) {
        return Ok(vec![mesh]);
    }
    let mut neighbors = vec![Vec::new(); mesh.indices.len() / 3];
    for faces in edges.values() {
        if let [i, j] = faces[..] {
            neighbors[i].push(j);
            neighbors[j].push(i);
        }
    }
    let mut seen = vec![false; neighbors.len()];
    let mut shells = vec![];
    let mut prior = Vec::<Solid>::new();
    for i in 0..seen.len() {
        if seen[i] {
            continue;
        }
        let mut todo = vec![i];
        let mut part = PlantMesh::default();
        let mut ids = BTreeMap::new();
        while let Some(face) = todo.pop() {
            if std::mem::replace(&mut seen[face], true) {
                continue;
            }
            for &id in &mesh.indices[face * 3..face * 3 + 3] {
                let k = ids.entry(id).or_insert_with(|| {
                    part.vertices.push(mesh.vertices[id as usize]);
                    (part.vertices.len() - 1) as u32
                });
                part.indices.push(*k);
            }
            todo.extend(neighbors[face].iter().copied());
        }
        let solid = Solid::build(&part, DMat4::IDENTITY)?;
        for other in &prior {
            ensure!(
                solid.signed.signum() == other.signed.signum()
                    && oracle::interiors_separated(&solid, other),
                "共棱闭壳的内部无法证明分离"
            );
        }
        prior.push(solid);
        shells.push(part);
    }
    Ok(shells)
}

#[derive(Default)]
pub(crate) struct Shadow {
    rooms: BTreeMap<String, Group>,
    numbers: BTreeMap<String, String>,
    index: Option<oracle::Index>,
    pub errors: Vec<Value>,
}

impl Shadow {
    pub fn new(calc: &MemoryRoomCalculator) -> Self {
        let mut result = Self::default();
        result.numbers = calc
            .room_panel_map()
            .rooms
            .iter()
            .map(|r| (r.room.to_string(), r.room_num.clone()))
            .collect();
        for (room, meshes) in calc.audit_room_meshes() {
            match Group::panels(meshes){
                Ok(group)=>{result.rooms.insert(room,group);}
                Err(e)=>result.errors.push(json!({"kind":"room_model_failed","reason":"invalid_room","status":"unknown","room":room,"detail":e.to_string()})),
            }
        }
        result.index = oracle::Index::build(
            result
                .rooms
                .iter()
                .flat_map(|(id, group)| group.parts.iter().map(move |s| (id.clone(), s.bounds)))
                .collect(),
        );
        result
    }

    pub fn inspect<G: RoomInput + Sync>(
        &self,
        calc: &MemoryRoomCalculator,
        records: &[G],
        report: &AuditReport,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Vec<Value> {
        let mut groups = BTreeMap::<String, Vec<&G>>::new();
        for record in records {
            if !calc.room_panels().contains(&record.element()) {
                groups
                    .entry(record.element().to_string())
                    .or_default()
                    .push(record);
            }
        }
        use rayon::prelude::*;
        let mut v2_rooms = BTreeMap::<&str, std::collections::BTreeSet<&str>>::new();
        for row in &report.rows {
            if row.production.is_some() {
                v2_rooms.entry(&row.element).or_default().insert(&row.room);
            }
        }
        let inspect_one = |(element, inputs): (String, Vec<&G>)| {
            let mut out = Vec::new();
            if cancel.load(std::sync::atomic::Ordering::Acquire) {
                return out;
            }

            let elem = inputs
                .into_iter()
                .map(|r| {
                    let mesh = crate::model::mesh_store::read_mesh_file(
                        &calc.mesh_dir().join(format!("{}.mesh", r.mesh_id())),
                    )?;
                    Ok((mesh, r.mesh_to_world()))
                })
                .collect::<Result<Vec<_>>>()
                .and_then(Group::build);
            let elem = match elem {
                Ok(x) => x,
                Err(e) => {
                    out.push(json!({"element":element,"kind":"invalid_solid","reason":"invalid_solid","status":"unknown","detail":e.to_string()}));
                    return out;
                }
            };
            let bounds = oracle::bounds(&elem.parts);
            let mut ranked = Vec::new();
            let mut selected = v2_rooms.get(element.as_str()).cloned().unwrap_or_default();
            if let Some(index) = &self.index {
                for part in &elem.parts {
                    index.query(part.bounds, &mut selected);
                }
            }
            let mut complete = !report.failures.iter().any(|f| f.element == element)
                && self.errors.is_empty()
                && !self.rooms.is_empty()
                && calc.missing_panels().is_empty();
            let mut candidate_rooms = Vec::new();
            for room in selected {
                let Some(group) = self.rooms.get(room) else {
                    complete = false;
                    continue;
                };
                if cancel.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let v2 = v2_rooms
                    .get(element.as_str())
                    .is_some_and(|rs| rs.contains(room));
                if !v2 && !bounds.overlaps(oracle::bounds(&group.parts)) {
                    continue;
                }
                candidate_rooms.push(room);
                let deadline = Instant::now() + Duration::from_millis(50);
                let contact = oracle::contact(&elem.parts, &group.parts);
                let interval = if contact.is_some() {
                    Ok((0., 0.))
                } else {
                    oracle::interval(&elem.parts, &group.parts, deadline)
                };
                let fraction = elem.fraction(group);
                let mut row = json!({"kind":"room_union","element":element,"room":room,"v2_member":v2,"contact":contact});
                if let Ok(f) = &fraction {
                    row["v3_fraction"] = json!(f);
                    if *f > 0. || contact.is_some() {
                        let (count, dist) = oracle::strength(bounds, &group.parts);
                        ranked.push((room, *f, count, dist, self.numbers.get(room)));
                    }
                }
                if let Ok(range) = &interval {
                    row["interval"] = json!(range);
                }
                let status = match (interval, fraction) {
                    (Ok((lo, hi)), Ok(f)) => {
                        let member = lo > 0. || contact.is_some();
                        if (member && !v2)
                            || (v2 && !bounds.overlaps(oracle::bounds(&group.parts)))
                            || f < lo - 0.001
                            || f > hi + 0.001
                        {
                            "fail"
                        } else if (lo == 0. && hi > 0.)
                            || (lo > 0. && f == 0.)
                            || (hi == 0. && f > 0.)
                            || (lo - f).abs() > 0.001
                            || (hi - f).abs() > 0.001
                            || (hi == 0. && contact.is_none() && v2)
                        {
                            "unknown"
                        } else if contact.is_some() {
                            "review"
                        } else {
                            "agree"
                        }
                    }
                    (a, b) => {
                        let reason = match a.as_ref().err().map(|e| e.to_string()).as_deref() {
                            Some("budget_time") => "budget_time",
                            Some("budget_cells") => "budget_cells",
                            Some("budget_depth") => "budget_depth",
                            Some("budget_queue") => "budget_queue",
                            Some(_) => "invalid_interval",
                            None => "invalid_intersection",
                        };
                        row["reason"] = json!(reason);
                        row["detail"] = json!(format!("{a:?} / {b:?}"));
                        "unknown"
                    }
                };
                if status == "unknown" || status == "fail" {
                    if row.get("reason").is_none() {
                        row["reason"] = json!(if status == "fail" {
                            "geometry_conflict"
                        } else if contact.is_none() && v2 && row["interval"][1].as_f64() == Some(0.)
                        {
                            "unconfirmed_contact"
                        } else {
                            "uncertain_interval"
                        });
                    }
                    complete = false;
                }
                row["status"] = json!(status);
                out.push(row);
            }
            ranked.sort_by(|a, b| {
                b.1.total_cmp(&a.1)
                    .then(b.2.cmp(&a.2))
                    .then(a.3.total_cmp(&b.3))
                    .then(a.4.cmp(&b.4))
                    .then(a.0.cmp(b.0))
            });
            let best = ranked.first().map(|r| r.0);
            let old = report
                .rows
                .iter()
                .filter(|r| r.element == element)
                .filter_map(|r| r.production.map(|e| (r, e)))
                .min_by(|(a, e), (b, f)| {
                    f.overlap_fraction
                        .unwrap_or(-1.)
                        .total_cmp(&e.overlap_fraction.unwrap_or(-1.))
                        .then(f.inside_count.cmp(&e.inside_count))
                        .then(e.center_dist.total_cmp(&f.center_dist))
                        .then(a.room_num.cmp(&b.room_num))
                        .then_with(|| {
                            aios_core::RefnoEnum::from(a.room.as_str())
                                .cmp(&aios_core::RefnoEnum::from(b.room.as_str()))
                        })
                        .then(a.panel.cmp(&b.panel))
                })
                .map(|(r, _)| r.room.as_str());
            out.push(
                json!({"kind":"shadow_primary","v2_primary":old,"changed":old!=best,"provisional":!complete,"v3_primary":best,"ranked":ranked,"element":element,"candidates":candidate_rooms.len(),"candidate_rooms":candidate_rooms,
                "status":if complete {"review"} else {"unknown"}}),
            );
            out
        };
        groups
            .into_iter()
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(inspect_one)
            .collect::<Vec<_>>()
            .into_iter()
            .flatten()
            .collect()
    }
}

#[test]
fn overlapping_instances_and_room_pieces_are_unioned() {
    let group = |ranges: &[(f32, f32)]| {
        Group::build(
            ranges
                .iter()
                .map(|&(a, b)| {
                    (
                        crate::room::model::box_mesh_for_test(
                            glam::Vec3::new(a, 0., 0.),
                            glam::Vec3::new(b, 1., 1.),
                        ),
                        DMat4::IDENTITY,
                    )
                })
                .collect(),
        )
        .unwrap()
    };
    let e = group(&[(0., 6.), (4., 10.)]);
    let room = group(&[(0., 3.), (2., 6.)]);
    assert!((e.fraction(&room).unwrap() - 0.6).abs() < 1e-7);
}

#[test]
fn shared_edge_preserves_two_closed_shells_and_rejects_a_hole() {
    use crate::room::model::box_mesh_for_test;
    use glam::Vec3;
    let mut first = box_mesh_for_test(Vec3::ZERO, Vec3::ONE);
    let second = box_mesh_for_test(Vec3::new(1., 1., 0.), Vec3::new(2., 2., 1.));
    let map: Vec<_> = second
        .vertices
        .iter()
        .map(|v| {
            if let Some(i) = first.vertices.iter().position(|p| p == v) {
                i as u32
            } else {
                first.vertices.push(*v);
                (first.vertices.len() - 1) as u32
            }
        })
        .collect();
    first
        .indices
        .extend(second.indices.iter().map(|&i| map[i as usize]));
    let shells = separate_touching_shells(first.clone()).unwrap();
    assert_eq!(shells.len(), 2);
    assert!((Group::panels(vec![first.clone()]).unwrap().union.volume() - 2.).abs() < 1e-10);
    first.indices.truncate(first.indices.len() - 3);
    assert!(Group::panels(vec![first]).is_err());
}
