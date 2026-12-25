//! 只读空间试算。每个姿态是以设计毫米表达的有向实体，覆盖缺失随结果返回。
use super::{ProjectReq, SpatialApiError, resolve_identity};
use crate::{ApiError, AppState};
use aios_core::RefU64;
use aios_database::{
    model::memory_store::ModelMemoryStore,
    spatial::{envelope_candidates, query, tube_index},
};
use aios_surface_clearance::envelope::{Hit, Pose, measure};
use aios_surface_clearance::{build_leaf_meshes, fetch_leaf_rows};
use axum::{Json, extract::State};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    mdb: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    poses: Vec<Pose>,
    #[serde(default)]
    exclude_refnos: Vec<String>,
    #[serde(default)]
    source_refno: Option<String>,
    search_mm: f32,
}
#[derive(Serialize)]
struct TubeBounds {
    refno: String,
    min: [f32; 3],
    max: [f32; 3],
}
#[derive(Serialize)]
pub(crate) struct EnvelopeResult {
    unit: &'static str,
    method: &'static str,
    complete: bool,
    coverage: &'static str,
    reasons: Vec<&'static str>,
    checked: usize,
    skipped: usize,
    truncated: bool,
    hits: Vec<Hit>,
    tube_bounds: Vec<TubeBounds>,
}

fn parse_id(value: &str) -> Result<RefU64, ApiError> {
    RefU64::from_str(value.trim())
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| ApiError::bad_request("空间检查构件编号无效"))
}

pub(crate) async fn spatial_envelope(
    State(state): State<AppState>,
    Json(input): Json<Request>,
) -> Result<Json<EnvelopeResult>, SpatialApiError> {
    resolve_identity(
        &state,
        &ProjectReq {
            project: input.project,
            mdb: input.mdb,
            namespace: input.namespace,
        },
    )?;
    if input.poses.is_empty()
        || input.poses.len() > 128
        || input.exclude_refnos.len() > 128
        || !input.search_mm.is_finite()
        || !(0.0..=10000.0).contains(&input.search_mm)
    {
        return Err(ApiError::bad_request(
            "空间检查要求 1 至 128 个姿态，搜索余量为 0 至 10000 mm",
        )
        .into());
    }
    let mut excluded = input
        .exclude_refnos
        .iter()
        .map(|s| parse_id(s))
        .collect::<Result<HashSet<_>, _>>()?;
    if let Some(source) = &input.source_refno {
        excluded.insert(parse_id(source)?);
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = -lo;
    let mut solids = Vec::new();
    for pose in &input.poses {
        let solid = pose
            .solid()
            .ok_or_else(|| ApiError::bad_request("无效的包络尺寸、位置或方向"))?;
        let bbox = solid.shape.compute_aabb(&solid.position);
        lo = lo.min(Vec3::new(bbox.mins.x, bbox.mins.y, bbox.mins.z));
        hi = hi.max(Vec3::new(bbox.maxs.x, bbox.maxs.y, bbox.maxs.z));
        solids.push(solid);
    }
    let c = (hi + lo) * 0.5;
    let radius = (hi - lo).length() * 0.5 + input.search_mm;
    let params = query::SpatialQueryParams::parse(&query::RawSpatialQuery {
        x: Some(c.x.to_string()),
        y: Some(c.y.to_string()),
        z: Some(c.z.to_string()),
        radius: Some(radius.to_string()),
        per_page: Some("1000".into()),
        ..Default::default()
    })
    .map_err(ApiError::bad_request)?;
    let attrs = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let sessions = attrs.metadata().map_err(ApiError::from_domain)?;
    let candidates = query::nearby(&params, None, attrs.clone()).await?;
    let mut truncated = candidates.truncated_candidates
        || candidates.has_more
        || candidates.spatial_state != "ready";
    tube_index::ensure_started();
    let margin = Vec3::splat(input.search_mm);
    let more = envelope_candidates::collect(
        (lo - margin).to_array(),
        (hi + margin).to_array(),
        &tube_index::current(),
        ModelMemoryStore::global(),
    );
    let mut reasons = Vec::new();
    if !more.index_ready {
        reasons.push("直管索引未就绪，可能漏掉未加载管段");
    }
    if more.invalid > 0 {
        reasons.push("模型投影存在无效包围盒或网格");
    }
    let mut skipped = more.invalid;
    let mut ids = more.roots;
    let mut visited = HashSet::new();
    let mut rows = Vec::new();
    for candidate in candidates.results {
        let min = Vec3::from_array(candidate.aabb.min);
        let max = Vec3::from_array(candidate.aabb.max);
        if min.cmpgt(hi + Vec3::splat(input.search_mm)).any()
            || max.cmplt(lo - Vec3::splat(input.search_mm)).any()
        {
            continue;
        }
        ids.insert(parse_id(&candidate.refno)?);
    }
    ids.retain(|id| !excluded.contains(id));
    truncated |= ids.len() > 256;
    for id in ids.into_iter().take(256) {
        match fetch_leaf_rows(&aios_core::SUL_DB, id).await {
            Ok(leaves) if !leaves.is_empty() => {
                for leaf in leaves {
                    let rid = parse_id(&leaf.refno)?;
                    if excluded.contains(&rid) {
                        continue;
                    }
                    let current = attrs.dbnum_of(rid).is_some_and(|id| {
                        sessions.databases().iter().any(|db| {
                            db.dbnum == id && Some(i64::from(db.sesno)) == leaf.model_sesno
                        })
                    });
                    if !current {
                        skipped += 1;
                        continue;
                    }
                    if !leaf.key.is_empty() && !visited.insert(leaf.key.clone()) {
                        continue;
                    }
                    if rows.len() >= 2048 {
                        truncated = true;
                        break;
                    }
                    rows.push(leaf);
                }
            }
            _ => skipped += 1,
        }
    }
    let meshes_dir = aios_database::options::meshes_dir();
    let result = tokio::task::spawn_blocking(move || {
        let mut warnings = vec![];

        let leaves = build_leaf_meshes(&rows, &meshes_dir, &mut warnings);
        skipped += rows.len().saturating_sub(leaves.len()).max(warnings.len());
        let mut hits: HashMap<String, Hit> = HashMap::new();
        let mut tube_bounds = Vec::new();
        let mut checked = 0;
        for leaf in &leaves {
            if leaf.model_sesno.is_none() {
                skipped += 1;
            }
            if leaf.noun == "TUBI" {
                let bounds = leaf.aabb();
                let min: [f32; 3] = bounds.mins.into();
                let max: [f32; 3] = bounds.maxs.into();
                if (0..3).all(|i| min[i] <= hi[i] && max[i] >= lo[i]) {
                    tube_bounds.push(TubeBounds {
                        refno: leaf.refno.replace('/', "_"),
                        min,
                        max,
                    });
                }
            }
            match measure(&solids, leaf, input.search_mm) {
                Ok(row) => {
                    checked += 1;
                    if let Some(h) = row {
                        if hits.get(&h.refno).is_none_or(|b| {
                            h.distance_mm < b.distance_mm || (h.intersects && !b.intersects)
                        }) {
                            hits.insert(h.refno.clone(), h);
                        }
                    }
                }
                Err(_) => skipped += 1,
            }
        }
        let mut hits: Vec<_> = hits.into_values().collect();
        hits.sort_by(|a, b| {
            a.distance_mm
                .total_cmp(&b.distance_mm)
                .then(a.refno.cmp(&b.refno))
        });
        EnvelopeResult {
            unit: "mm",
            method: "mesh-poses",
            complete: !truncated && skipped == 0 && reasons.is_empty(),
            coverage: "tree-tubes-projection",
            reasons,
            checked,
            tube_bounds,
            skipped,
            truncated,
            hits,
        }
    })
    .await
    .map_err(|err| ApiError::from_domain(anyhow::anyhow!("包络复核未完成 {err}")))?;
    if state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?
        .lineage_epoch()
        != sessions.epoch()
    {
        return Err(ApiError::precondition("模型版本已变化，请重新检查").into());
    }
    Ok(Json(result))
}

pub(crate) async fn clearance_capabilities() -> Json<serde_json::Value> {
    Json(
        serde_json::json!({"version":2,"coverage":"tree-tubes-projection","insulation":true,"preview":true,"rigid_path":true,"translation_path":true,"max_via":aios_surface_clearance::translation_path::MAX_VIA,
        "max_poses":128,"max_exclusions":128,"max_candidates":256,"max_leaves":2048}),
    )
}
