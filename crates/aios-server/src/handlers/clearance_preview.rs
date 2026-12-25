//! 只在本次请求内平移源网格，保留原始几何和模型版本。
use super::{ProjectReq, SpatialApiError, resolve_identity};
use crate::{ApiError, AppState};
use aios_core::RefU64;
use aios_surface_clearance::translation_path::RotationPath;
use aios_surface_clearance::{
    SurfaceClearanceOptions, build_leaf_meshes, fetch_leaf_rows, surface_clearance,
};
use axum::{Json, extract::State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

static PATH_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Deserialize)]
pub(crate) struct Preview {
    #[serde(flatten)]
    identity: ProjectReq,
    source_refnos: Vec<String>,
    target_refnos: Vec<String>,
    delta_mm: [f32; 3],
    #[serde(default)]
    path_via_mm: Option<Vec<[f32; 3]>>,
    #[serde(default)]
    insulation_mm: [f32; 2],
    #[serde(default)]
    rotation: Option<RotationPath>,
}

fn ids(raw: &[String]) -> Result<Vec<RefU64>, ApiError> {
    if raw.is_empty() || raw.len() > 64 {
        return Err(ApiError::bad_request("每侧应选择 1 至 64 个构件"));
    }
    let mut seen = HashSet::new();
    raw.iter()
        .map(|r| {
            RefU64::from_str(r.trim())
                .ok()
                .filter(RefU64::is_valid)
                .filter(|id| seen.insert(*id))
                .ok_or_else(|| ApiError::bad_request("构件编号无效或重复"))
        })
        .collect()
}

pub(crate) async fn clearance_preview(
    State(state): State<AppState>,
    Json(input): Json<Preview>,
) -> Result<Json<Value>, SpatialApiError> {
    resolve_identity(&state, &input.identity)?;
    let src = ids(&input.source_refnos)?;
    let dst = ids(&input.target_refnos)?;
    if src.iter().any(|r| dst.contains(r))
        || input
            .delta_mm
            .iter()
            .any(|x| !x.is_finite() || x.abs() > 1e6)
        || input
            .insulation_mm
            .iter()
            .any(|x| !(0.0..=1000.0).contains(x))
    {
        return Err(ApiError::bad_request("试算对象重叠、位移或保温参数无效").into());
    }
    if let Some(r) = &input.rotation {
        let via = input
            .path_via_mm
            .as_deref()
            .ok_or_else(|| ApiError::bad_request("旋转试算必须检查全程"))?;
        r.validate(via, input.delta_mm)
            .map_err(ApiError::bad_request)?;
    }
    if let Some(via) = &input.path_via_mm {
        if via.len() > aios_surface_clearance::translation_path::MAX_VIA
            || via
                .iter()
                .flatten()
                .any(|x| !x.is_finite() || x.abs() > 1e6)
            || input.rotation.is_none()
                && std::iter::once(&[0.0; 3])
                    .chain(via)
                    .zip(via.iter().chain(std::iter::once(&input.delta_mm)))
                    .any(|(a, b)| a == b)
        {
            return Err(
                ApiError::bad_request("最多 16 个中间位移，不允许重复相邻姿态或越界坐标").into(),
            );
        }
    }
    // permit 随阻塞任务释放。即使调用方已断开，仍在运行的网格查询也占用名额。
    let permit = input
        .path_via_mm
        .as_ref()
        .map(|_| {
            PATH_SLOTS.try_acquire().map_err(|_| {
                ApiError::service_unavailable("clearance_path_busy", "路径复核繁忙，请稍后重试")
            })
        })
        .transpose()?;
    let attrs = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let sessions = attrs.metadata().map_err(ApiError::from_domain)?;
    let mut groups = [Vec::new(), Vec::new()];
    let mut seen = HashSet::new();
    for (side, ids) in [src, dst].into_iter().enumerate() {
        for id in ids {
            let rows = fetch_leaf_rows(&aios_core::SUL_DB, id)
                .await
                .map_err(ApiError::from_domain)?;
            if rows.is_empty() {
                return Err(ApiError::precondition("缺少试算实体").into());
            }
            for row in rows {
                let rid = RefU64::from_str(&row.refno)
                    .map_err(|_| ApiError::precondition("无效叶子编号"))?;
                if row.key.is_empty()
                    || !seen.insert(row.key.clone())
                    || seen.len() > 512
                    || !attrs.dbnum_of(rid).is_some_and(|num| {
                        sessions.databases().iter().any(|db| {
                            db.dbnum == num && Some(i64::from(db.sesno)) == row.model_sesno
                        })
                    })
                {
                    return Err(ApiError::precondition(
                        "叶子重复、超过 512 项或会话不匹配，请缩小范围并刷新",
                    )
                    .into());
                }
                groups[side].push(row);
            }
        }
    }
    let dir = aios_database::options::meshes_dir();
    let stop = StopOnDrop(Arc::new(AtomicBool::new(false)));
    let flag = stop.0.clone();
    let work = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let cancelled = || flag.load(Ordering::Relaxed);
        let mut warnings = Vec::new();
        let source = build_leaf_meshes(&groups[0], &dir, &mut warnings);
        let target = build_leaf_meshes(&groups[1], &dir, &mut warnings);
        if !warnings.is_empty()
            || source.len() != groups[0].len()
            || target.len() != groups[1].len()
        {
            return Err(ApiError::precondition("试算网格不完整"));
        }
        let trajectory = input
            .path_via_mm
            .as_deref()
            .map(|via| {
                aios_surface_clearance::translation_path::trace_motion(
                    &source,
                    &target,
                    via,
                    input.delta_mm,
                    input.insulation_mm,
                    input.rotation.as_ref(),
                    &cancelled,
                )
            })
            .transpose()
            .map_err(ApiError::precondition)?;
        if cancelled() {
            return Err(ApiError::timeout("移位复核已中止"));
        }
        let mut response = compare_motion(
            source,
            &target,
            input.delta_mm,
            input.insulation_mm,
            input.rotation.as_ref(),
        )?;
        if let Some(path) = trajectory {
            response["path"] = json!(path);
        }
        Ok::<Value, ApiError>(response)
    });
    let result = tokio::time::timeout(Duration::from_secs(75), work)
        .await
        .map_err(|_| ApiError::timeout("移位复核超时，请缩小选择范围或拆分路径"))?
        .map_err(|e| ApiError::from_domain(anyhow::anyhow!("试算失败 {e}")))??;
    if state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?
        .lineage_epoch()
        != sessions.epoch()
    {
        return Err(ApiError::precondition("模型已更新，请重新试算").into());
    }
    Ok(Json(result))
}

#[cfg(test)]
fn compare_positions(
    source: Vec<aios_surface_clearance::LeafMesh>,
    target: &[aios_surface_clearance::LeafMesh],
    delta: [f32; 3],
    layer: [f32; 2],
) -> Result<Value, ApiError> {
    compare_motion(source, target, delta, layer, None)
}

fn compare_motion(
    mut source: Vec<aios_surface_clearance::LeafMesh>,
    target: &[aios_surface_clearance::LeafMesh],
    delta: [f32; 3],
    layer: [f32; 2],
    rotation: Option<&RotationPath>,
) -> Result<Value, ApiError> {
    let read = |a: &[aios_surface_clearance::LeafMesh]| -> Result<Value, ApiError> {
        let out = surface_clearance(
            a,
            target,
            SurfaceClearanceOptions {
                perpendicular: false,
                max_distance: 1e7,
            },
        );
        if !out.warnings.is_empty() {
            return Err(ApiError::precondition("无法核实所有几何对"));
        }
        let h = out
            .hit
            .ok_or_else(|| ApiError::precondition("没有可靠最近点"))?;
        let x = &a[h.source_leaf];
        let y = &target[h.target_leaf];
        let points = if h.intersects {
            None
        } else {
            Some([
                h.source_point.coords.as_slice().to_vec(),
                h.target_point.coords.as_slice().to_vec(),
            ])
        };
        Ok(
            json!({"source":x.refno,"target":y.refno,"sessions":[x.model_sesno,y.model_sesno],
            "distance_mm":h.distance,"remaining_mm":h.distance-layer.iter().sum::<f32>(),
            "intersects":h.intersects,"points_mm":points}),
        )
    };
    let before = read(&source)?;
    let pose = if let Some(r) = rotation {
        r.pose(
            delta,
            *r.angles_deg
                .last()
                .ok_or_else(|| ApiError::bad_request("缺少旋转终点角度"))?,
        )
    } else {
        aios_surface_clearance::envelope::translation(delta)
    };
    for leaf in &mut source {
        let mesh = Arc::make_mut(&mut leaf.mesh);
        mesh.transform_vertices(&pose);
    }
    Ok(json!({"before":before,"after":read(&source)?,"unit":"mm","trial":true,"delta_mm":delta}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_distinct_valid_preview_sources() {
        assert!(ids(&[]).is_err());
        assert!(ids(&["bad".into()]).is_err());
        assert!(ids(&["24381_146830".into(), "24381/146830".into()]).is_err());
        assert!(ids(&["24381_146830".into(), "24381/146810".into()]).is_ok());
    }

    #[test]
    fn trial_moves_only_the_source_and_deducts_each_layer_once() {
        use aios_surface_clearance::LeafMesh;
        use parry3d::{math::Point, shape::TriMesh};
        let panel = |x: f32, id: &str| LeafMesh {
            refno: id.into(),
            key: id.into(),
            noun: "PANE".into(),
            model_sesno: Some(1),
            mesh: Arc::new(TriMesh::new(
                vec![
                    Point::new(x, 0., 0.),
                    Point::new(x, 50., 0.),
                    Point::new(x, 0., 50.),
                ],
                vec![[0, 1, 2]],
            )),
        };
        let a = panel(0., "1/2");
        let mesh = a.mesh.clone();
        let b = panel(100., "1/3");
        let result = compare_positions(vec![a], &[b], [25., 0., 0.], [10., 20.]).unwrap();
        assert_eq!(mesh.vertices()[0].x, 0.);
        for (key, expected) in [("before", 70.), ("after", 45.)] {
            assert!((result[key]["remaining_mm"].as_f64().unwrap() - expected).abs() < 0.01);
        }
    }
}

#[test]
#[ignore = "设置 CLEARANCE_PROBE_RECORDS 和 CLEARANCE_PROBE_MESHES，使用本机 AMS 网格"]
fn ams_clearance_translation_mesh() {
    let path = std::env::var("CLEARANCE_PROBE_RECORDS").unwrap();
    let dir = std::path::PathBuf::from(std::env::var("CLEARANCE_PROBE_MESHES").unwrap());
    let raw: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut rows = Vec::new();
    for item in raw["items"].as_array().unwrap() {
        let key = item["refno"].as_str().unwrap().to_string();
        rows.push(aios_surface_clearance::LeafRow {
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
                        i["geo_hash"].as_str().unwrap().into(),
                        Some(i["transform"].clone()),
                    )
                })
                .collect(),
            placement_fingerprint: 0,
        });
    }
    let mut warnings = Vec::new();
    let mut objects = build_leaf_meshes(&rows, &dir, &mut warnings);
    assert!(warnings.is_empty() && objects.len() > 1);
    let a = objects.remove(0);
    let original = a.mesh.clone();
    let before = original.vertices()[0];
    let data = compare_positions(vec![a], &objects, [8000., 0., 0.], [10., 5.]).unwrap();
    assert_eq!(original.vertices()[0], before);
    for field in ["before", "after"] {
        let row = &data[field];
        let d = row["distance_mm"].as_f64().unwrap();
        assert!((row["remaining_mm"].as_f64().unwrap() - d + 15.).abs() < 0.01);
        if row["intersects"] == false {
            let points = row["points_mm"].as_array().unwrap();
            let xyz = |i: usize| -> glam::Vec3 {
                glam::Vec3::from_array(serde_json::from_value(points[i].clone()).unwrap())
            };
            assert!(((xyz(0) - xyz(1)).length() as f64 - d).abs() < 0.5);
        }
        println!("AMS translation {field} clearance={d:.3} mm");
    }
}
