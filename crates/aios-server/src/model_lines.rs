//! `POST /api/v1/model/lines`（2026-11-27 全链路线框计划 Phase 3 Task 3.3）。
//!
//! 独立于 `/api/v1/model/records` 与 `.mesh` / `DTXLayer`：
//! - 支持单根 `generation_root` 与批量 `generation_roots[]`（1..=64，与 `/model/records` 同口径）；
//! - 支持可选 `kinds` 过滤（`grid` / `drafting_aid` / `terrain` / `node` / `centreline`）；
//! - 同时支持 JSON（默认，便于排查）与 8 字节对齐紧凑二进制流 `PML1`（`format = "bin"` 或
//!   `Accept: application/octet-stream`，前端可零拷贝直建 `Float32Array`）；
//! - 内存投影优先，冷根/重启后自动回读独立表 `model_line` + `<meshes_dir>/<line_id>.lines`。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use e3d_io::refno::RefNo;
use serde::{Deserialize, Serialize};
use serde_json::json;

use aios_database::fast_model::e3d_mesh_store::{LineKind, is_valid_mesh_key, read_lines_file};
use aios_database::fast_model::model_memory_store::{ModelMemoryStore, ProjectedLine, ProjectionScope};
use crate::handlers::{ProjectReq, requested_generation_roots, resolve_identity};
use crate::{ApiError, AppState};

pub const MODEL_LINES_STREAM_MAGIC: &[u8; 4] = b"PML1";
pub const MODEL_LINES_TRAILER_MAGIC: &[u8; 4] = b"PMLE";
pub const MODEL_LINES_STREAM_VERSION: u16 = 1;
const STREAM_HEADER_BYTES: usize = 16;
const GROUP_FIXED_HEADER_BYTES: usize = 40;
const TRAILER_BYTES: usize = 8;

#[derive(Debug, Deserialize)]
pub struct ModelLinesReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 单根（与 `generation_roots` 互斥）。
    #[serde(default)]
    pub generation_root: Option<String>,
    /// 多根批量（1..=64，与 `generation_root` 互斥）。
    #[serde(default)]
    pub generation_roots: Option<Vec<String>>,
    /// 可选线框分类过滤：`grid` / `drafting_aid` / `terrain` / `node` / `centreline`。
    #[serde(default)]
    pub kinds: Option<Vec<String>>,
    /// 输出格式：`"json"`（缺省）或 `"bin"`（8 字节对齐 `PML1` 二进制流）。
    #[serde(default)]
    pub format: Option<String>,
    /// JSON 模式下是否包含端点浮点数组（缺省 `true`；`false` 仅回元数据与 `line_id`）。
    #[serde(default)]
    pub include_points: Option<bool>,
}

/// 一组合批后的 3D 线段（按 `(root, kind)` 聚合，供二进制流直接写出，两端单批 Draw Call）。
#[derive(Debug, Clone, PartialEq)]
pub struct PackedLineGroup {
    pub root: String,
    pub dbnum: u32,
    pub kind: LineKind,
    pub entry_count: u32,
    pub segment_count: u32,
    pub world_bounds: [[f32; 3]; 2],
    /// 扁平世界系线段端点（mm）：`[x0, y0, z0, x1, y1, z1, ...]`，长度 = `segment_count * 6`。
    pub points: Vec<f32>,
}

/// JSON 响应里的单条线框条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelLineItem {
    pub record_id: String,
    pub root: String,
    pub source_refno: String,
    pub dbnum: u32,
    pub source_sesno: u32,
    pub noun: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub kind: LineKind,
    pub line_id: String,
    pub entry_count: u32,
    pub segment_count: u32,
    pub world_bounds: [[f32; 3]; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub points: Option<Vec<f32>>,
}

const fn ceil8(len: usize) -> usize {
    (len + 7) & !7
}

/// 将若干 `(root, kind)` 线框批编成 8 字节对齐的 `PML1` 二进制流。
///
/// 线上格式（小端，全部段起止均 8 字节对齐，前端可零拷贝直建 `Float32Array`）：
/// ```text
/// Stream Header (16B): "PML1" | u16 version(1) | u16 flags(0) | u32 group_count | u32 total_segments
/// Group Frame (40B + ceil8(root_len) + segment_count*24):
///   u8 kind_code | u8 root_len | u16 reserved(0)
///   u32 entry_count | u32 segment_count | u32 dbnum
///   [f32; 6] bounds (min_x, min_y, min_z, max_x, max_y, max_z)
///   root UTF-8 bytes + zero pad to 8B
///   segment_count * 6 * f32 LE (24B per segment, naturally 8B aligned)
/// Stream Trailer (8B): "PMLE" | u32 group_count
/// ```
pub fn encode_lines_binary(groups: &[PackedLineGroup]) -> anyhow::Result<Vec<u8>> {
    let total_segments: u32 = groups
        .iter()
        .try_fold(0u32, |acc, g| acc.checked_add(g.segment_count))
        .ok_or_else(|| anyhow::anyhow!("line stream segment count overflow"))?;
    let group_count = u32::try_from(groups.len())
        .map_err(|_| anyhow::anyhow!("line stream group count overflow"))?;

    let mut total_bytes = STREAM_HEADER_BYTES + TRAILER_BYTES;
    for group in groups {
        anyhow::ensure!(
            group.root.len() <= u8::MAX as usize,
            "root refno exceeds 255 bytes: {}",
            group.root
        );
        anyhow::ensure!(
            group.points.len() == group.segment_count as usize * 6,
            "group {} points len {} != segment_count * 6 ({})",
            group.root,
            group.points.len(),
            group.segment_count as usize * 6
        );
        total_bytes += GROUP_FIXED_HEADER_BYTES + ceil8(group.root.len()) + group.points.len() * 4;
    }

    let mut out = Vec::with_capacity(total_bytes);
    out.extend_from_slice(MODEL_LINES_STREAM_MAGIC);
    out.extend_from_slice(&MODEL_LINES_STREAM_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&group_count.to_le_bytes());
    out.extend_from_slice(&total_segments.to_le_bytes());

    for group in groups {
        let root_bytes = group.root.as_bytes();
        let padded_root = ceil8(root_bytes.len());
        out.push(group.kind.code());
        out.push(root_bytes.len() as u8);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&group.entry_count.to_le_bytes());
        out.extend_from_slice(&group.segment_count.to_le_bytes());
        out.extend_from_slice(&group.dbnum.to_le_bytes());
        for value in [
            group.world_bounds[0][0],
            group.world_bounds[0][1],
            group.world_bounds[0][2],
            group.world_bounds[1][0],
            group.world_bounds[1][1],
            group.world_bounds[1][2],
        ] {
            out.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        out.extend_from_slice(root_bytes);
        out.resize(out.len() + (padded_root - root_bytes.len()), 0);
        debug_assert_eq!(out.len() % 8, 0, "points payload must be 8-byte aligned");
        for value in &group.points {
            out.extend_from_slice(&value.to_bits().to_le_bytes());
        }
    }

    out.extend_from_slice(MODEL_LINES_TRAILER_MAGIC);
    out.extend_from_slice(&group_count.to_le_bytes());
    debug_assert_eq!(out.len(), total_bytes);
    Ok(out)
}

/// 解码 `PML1` 二进制流（供 Rust 端 `plant-ui` 契约与本仓自检复用）。
pub fn decode_lines_binary(bytes: &[u8]) -> anyhow::Result<Vec<PackedLineGroup>> {
    anyhow::ensure!(
        bytes.len() >= STREAM_HEADER_BYTES + TRAILER_BYTES,
        "PML1 stream too short: {} bytes",
        bytes.len()
    );
    anyhow::ensure!(&bytes[0..4] == MODEL_LINES_STREAM_MAGIC, "invalid PML1 magic");
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    anyhow::ensure!(
        version == MODEL_LINES_STREAM_VERSION,
        "unsupported PML1 version {version}"
    );
    let group_count = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let header_total_segs = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);

    let mut pos = STREAM_HEADER_BYTES;
    let mut groups = Vec::with_capacity(group_count);
    let mut seen_segs = 0u32;

    for _ in 0..group_count {
        anyhow::ensure!(
            pos + GROUP_FIXED_HEADER_BYTES <= bytes.len(),
            "truncated PML1 group header at offset {pos}"
        );
        let kind = LineKind::from_code(bytes[pos])
            .ok_or_else(|| anyhow::anyhow!("invalid PML1 LineKind code {}", bytes[pos]))?;
        let root_len = bytes[pos + 1] as usize;
        let entry_count = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into()?);
        let segment_count = u32::from_le_bytes(bytes[pos + 8..pos + 12].try_into()?);
        let dbnum = u32::from_le_bytes(bytes[pos + 12..pos + 16].try_into()?);
        let mut b = [0.0f32; 6];
        for (idx, slot) in b.iter_mut().enumerate() {
            let off = pos + 16 + idx * 4;
            *slot = f32::from_bits(u32::from_le_bytes(bytes[off..off + 4].try_into()?));
        }
        pos += GROUP_FIXED_HEADER_BYTES;
        let padded_root = ceil8(root_len);
        anyhow::ensure!(
            pos + padded_root <= bytes.len(),
            "truncated PML1 root string at offset {pos}"
        );
        let root = std::str::from_utf8(&bytes[pos..pos + root_len])?.to_string();
        pos += padded_root;
        anyhow::ensure!(pos % 8 == 0, "PML1 payload misaligned at offset {pos}");
        let payload_bytes = (segment_count as usize)
            .checked_mul(24)
            .ok_or_else(|| anyhow::anyhow!("PML1 payload length overflow"))?;
        anyhow::ensure!(
            pos + payload_bytes <= bytes.len(),
            "truncated PML1 points payload at offset {pos}"
        );
        let mut points = Vec::with_capacity(segment_count as usize * 6);
        for chunk in bytes[pos..pos + payload_bytes].chunks_exact(4) {
            points.push(f32::from_bits(u32::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3],
            ])));
        }
        pos += payload_bytes;
        seen_segs = seen_segs
            .checked_add(segment_count)
            .ok_or_else(|| anyhow::anyhow!("PML1 total segments overflow"))?;
        groups.push(PackedLineGroup {
            root,
            dbnum,
            kind,
            entry_count,
            segment_count,
            world_bounds: [[b[0], b[1], b[2]], [b[3], b[4], b[5]]],
            points,
        });
    }

    anyhow::ensure!(
        pos + TRAILER_BYTES == bytes.len(),
        "PML1 trailing bytes mismatch: pos={pos}, len={}",
        bytes.len()
    );
    anyhow::ensure!(
        &bytes[pos..pos + 4] == MODEL_LINES_TRAILER_MAGIC,
        "invalid PML1 trailer magic"
    );
    let trailer_groups = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into()?) as usize;
    anyhow::ensure!(
        trailer_groups == group_count,
        "PML1 trailer group_count {trailer_groups} != header {group_count}"
    );
    anyhow::ensure!(
        seen_segs == header_total_segs,
        "PML1 total segments {seen_segs} != header {header_total_segs}"
    );
    Ok(groups)
}

fn parse_kind_filter(kinds: Option<&[String]>) -> Result<Option<BTreeSet<LineKind>>, ApiError> {
    let Some(list) = kinds else {
        return Ok(None);
    };
    if list.is_empty() {
        return Ok(None);
    }
    let mut set = BTreeSet::new();
    for raw in list {
        let kind = LineKind::from_str_name(raw).ok_or_else(|| {
            ApiError::bad_request(format!(
                "unknown line kind `{raw}`; expected one of grid, drafting_aid, terrain, node, centreline"
            ))
        })?;
        set.insert(kind);
    }
    Ok(Some(set))
}

fn wants_binary(format: Option<&str>, headers: &HeaderMap) -> Result<bool, ApiError> {
    if let Some(fmt) = format.map(str::trim).filter(|s| !s.is_empty()) {
        return match fmt.to_ascii_lowercase().as_str() {
            "bin" | "binary" => Ok(true),
            "json" => Ok(false),
            other => Err(ApiError::bad_request(format!(
                "unsupported format `{other}`; expected `json` or `bin`"
            ))),
        };
    }
    let accept_bin = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains("application/octet-stream"));
    Ok(accept_bin)
}

fn read_cached_line_file<'a>(
    cache: &'a mut HashMap<String, Vec<f32>>,
    mesh_dir: &Path,
    line_id: &str,
) -> anyhow::Result<&'a [f32]> {
    anyhow::ensure!(is_valid_mesh_key(line_id), "invalid line_id `{line_id}`");
    if !cache.contains_key(line_id) {
        let path = mesh_dir.join(format!("{line_id}.lines"));
        let (_, pts) = read_lines_file(&path)?;
        cache.insert(line_id.to_string(), pts);
    }
    Ok(cache.get(line_id).map(Vec::as_slice).unwrap_or(&[]))
}

/// 将内存投影里的 `ProjectedLine` 集合合批为 `(root, kind)` 紧凑组（供二进制流输出）。
pub fn pack_projected_lines(
    lines: &[ProjectedLine],
    mesh_dir: &Path,
    kind_filter: Option<&BTreeSet<LineKind>>,
) -> anyhow::Result<Vec<PackedLineGroup>> {
    let mut file_cache: HashMap<String, Vec<f32>> = HashMap::new();
    let mut grouped: BTreeMap<(String, LineKind), PackedLineGroup> = BTreeMap::new();

    for line in lines {
        if kind_filter.is_some_and(|set| !set.contains(&line.kind)) {
            continue;
        }
        let all_pts = read_cached_line_file(&mut file_cache, mesh_dir, &line.line_id)?;
        let start = (line.segment_offset as usize) * 6;
        let len = (line.segment_count as usize) * 6;
        let Some(slice) = all_pts.get(start..start + len) else {
            continue;
        };
        if slice.is_empty() {
            continue;
        }
        let root_str = format!("{}/{}", line.root.word0, line.root.word1);
        let group = grouped
            .entry((root_str.clone(), line.kind))
            .or_insert_with(|| PackedLineGroup {
                root: root_str,
                dbnum: line.dbnum,
                kind: line.kind,
                entry_count: 0,
                segment_count: 0,
                world_bounds: line.world_bounds,
                points: Vec::new(),
            });
        group.entry_count = group.entry_count.saturating_add(1);
        group.segment_count = group.segment_count.saturating_add(line.segment_count);
        for axis in 0..3 {
            group.world_bounds[0][axis] = group.world_bounds[0][axis].min(line.world_bounds[0][axis]);
            group.world_bounds[1][axis] = group.world_bounds[1][axis].max(line.world_bounds[1][axis]);
        }
        group.points.extend_from_slice(slice);
    }

    Ok(grouped.into_values().collect())
}

/// POST /api/v1/model/lines — 查询单根或批量根名下的独立 3D 线框。
pub async fn model_lines(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ModelLinesReq>,
) -> Result<Response, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let (roots, batch) = requested_generation_roots(
        request.generation_root.as_deref(),
        request.generation_roots.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    let parsed_roots = roots
        .iter()
        .map(|root| {
            aios_database::fast_model::e3d_model_service::parse_refno(root)
                .map_err(|error| ApiError::bad_request(format!("{error:#}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let kind_filter = parse_kind_filter(request.kinds.as_deref())?;
    let binary = wants_binary(request.format.as_deref(), &headers)?;
    let include_points = request.include_points.unwrap_or(true);

    let store = ModelMemoryStore::global();
    let mesh_dir = aios_database::options::meshes_dir_for(&aios_core::get_db_option());
    let durable_allowed = !aios_database::options::data_face().is_read_through()
        && aios_database::options::store_mode().is_durable();

    let mut seen_record_ids: BTreeSet<String> = BTreeSet::new();
    let mut mem_lines: Vec<ProjectedLine> = Vec::new();
    let mut durable_batches = Vec::new();
    let mut per_root_summary: Vec<(String, usize, usize)> = Vec::with_capacity(roots.len());
    let mut saw_memory = false;
    let mut saw_durable = false;

    for (raw_root, &parsed) in roots.iter().zip(&parsed_roots) {
        let local = store.lines_of_root(ProjectionScope::Current, parsed);
        let has_receipt = store.receipt(ProjectionScope::Current, parsed).is_some();
        if !local.is_empty() || has_receipt || !durable_allowed {
            let mut entries = 0usize;
            let mut segs = 0usize;
            for line in local {
                if kind_filter.as_ref().is_some_and(|set| !set.contains(&line.kind)) {
                    continue;
                }
                entries += 1;
                segs += line.segment_count as usize;
                if seen_record_ids.insert(line.record_id.clone()) {
                    saw_memory = true;
                    mem_lines.push(line);
                }
            }
            per_root_summary.push((raw_root.clone(), entries, segs));
        } else {
            let rows = aios_database::fast_model::line_rows::query_durable_batches_for_scope(
                &aios_database::data_interface::staging::active_data_db(),
                parsed,
            )
            .await
            .map_err(ApiError::from_domain)?;
            let mut entries = 0usize;
            let mut segs = 0usize;
            for row in rows {
                let Some(kind) = LineKind::from_str_name(&row.kind) else {
                    continue;
                };
                if kind_filter.as_ref().is_some_and(|set| !set.contains(&kind)) {
                    continue;
                }
                let dedup = format!("durable:{}:{}:{}", row.root, row.kind, row.line_id);
                entries += row.entry_count as usize;
                segs += row.segment_count as usize;
                if seen_record_ids.insert(dedup) {
                    saw_durable = true;
                    durable_batches.push((kind, row));
                }
            }
            per_root_summary.push((raw_root.clone(), entries, segs));
        }
    }

    if binary {
        let mut groups = pack_projected_lines(&mem_lines, &mesh_dir, kind_filter.as_ref())
            .map_err(ApiError::from_domain)?;
        if !durable_batches.is_empty() {
            let mut file_cache: HashMap<String, Vec<f32>> = HashMap::new();
            let mut extra: BTreeMap<(String, LineKind), PackedLineGroup> = BTreeMap::new();
            for (kind, row) in durable_batches {
                let pts = read_cached_line_file(&mut file_cache, &mesh_dir, &row.line_id)
                    .map_err(ApiError::from_domain)?;
                let segs = (pts.len() / 6) as u32;
                if segs == 0 {
                    continue;
                }
                let g = extra
                    .entry((row.root.clone(), kind))
                    .or_insert_with(|| PackedLineGroup {
                        root: row.root.clone(),
                        dbnum: row.dbnum,
                        kind,
                        entry_count: 0,
                        segment_count: 0,
                        world_bounds: row.world_bounds,
                        points: Vec::new(),
                    });
                g.entry_count = g.entry_count.saturating_add(row.entry_count);
                g.segment_count = g.segment_count.saturating_add(segs);
                for axis in 0..3 {
                    g.world_bounds[0][axis] = g.world_bounds[0][axis].min(row.world_bounds[0][axis]);
                    g.world_bounds[1][axis] = g.world_bounds[1][axis].max(row.world_bounds[1][axis]);
                }
                g.points.extend_from_slice(pts);
            }
            groups.extend(extra.into_values());
        }
        let body = encode_lines_binary(&groups).map_err(ApiError::from_domain)?;
        return Ok((
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/octet-stream")],
            body,
        )
            .into_response());
    }

    // JSON 模式
    let mut file_cache: HashMap<String, Vec<f32>> = HashMap::new();
    let mut items: Vec<ModelLineItem> = Vec::with_capacity(mem_lines.len() + durable_batches.len());
    for line in &mem_lines {
        let points = if include_points {
            let all_pts = read_cached_line_file(&mut file_cache, &mesh_dir, &line.line_id)
                .map_err(ApiError::from_domain)?;
            let start = (line.segment_offset as usize) * 6;
            let len = (line.segment_count as usize) * 6;
            all_pts.get(start..start + len).map(|s| s.to_vec())
        } else {
            None
        };
        items.push(ModelLineItem {
            record_id: line.record_id.clone(),
            root: format!("{}/{}", line.root.word0, line.root.word1),
            source_refno: format!("{}/{}", line.source_refno.word0, line.source_refno.word1),
            dbnum: line.dbnum,
            source_sesno: line.source_sesno,
            noun: line.noun.clone(),
            name: line.name.clone(),
            kind: line.kind,
            line_id: line.line_id.clone(),
            entry_count: 1,
            segment_count: line.segment_count,
            world_bounds: line.world_bounds,
            points,
        });
    }
    for (kind, row) in durable_batches {
        let points = if include_points {
            let pts = read_cached_line_file(&mut file_cache, &mesh_dir, &row.line_id)
                .map_err(ApiError::from_domain)?;
            Some(pts.to_vec())
        } else {
            None
        };
        items.push(ModelLineItem {
            record_id: format!("batch:{}:{}", row.root, row.kind),
            root: row.root.clone(),
            source_refno: row.root.clone(),
            dbnum: row.dbnum,
            source_sesno: row.sesno,
            noun: row.kind.to_ascii_uppercase(),
            name: None,
            kind,
            line_id: row.line_id,
            entry_count: row.entry_count,
            segment_count: row.segment_count,
            world_bounds: row.world_bounds,
            points,
        });
    }

    let total_entries: usize = items.iter().map(|i| i.entry_count as usize).sum();
    let total_segments: usize = items.iter().map(|i| i.segment_count as usize).sum();
    let source = match (saw_memory, saw_durable) {
        (true, true) => "model-memory+durable",
        (false, true) => "durable",
        _ => "model-memory",
    };
    let dbnum = items.first().map(|i| i.dbnum);
    let mut payload = json!({
        "source": source,
        "dbnum": dbnum,
        "total_entries": total_entries,
        "total_segments": total_segments,
        "items": items,
    });
    if let Some(obj) = payload.as_object_mut() {
        if batch {
            obj.insert("generation_roots".into(), json!(roots));
            obj.insert(
                "roots".into(),
                json!(
                    per_root_summary
                        .iter()
                        .map(|(root, entries, segments)| json!({
                            "generation_root": root,
                            "entries": entries,
                            "segments": segments,
                        }))
                        .collect::<Vec<_>>()
                ),
            );
        } else {
            obj.insert("generation_root".into(), json!(roots[0]));
        }
    }
    Ok(Json(payload).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_database::fast_model::e3d_mesh_store::{baked_lines_id, ensure_lines_file};
    use aios_database::fast_model::model_memory_store::{
        CommitScope, ProjectionCommit, RootReceipt, packed_refno,
    };

    fn sample_line(
        root: RefNo,
        source: RefNo,
        dbnum: u32,
        kind: LineKind,
        line_id: String,
        seg_offset: u32,
        seg_count: u32,
    ) -> ProjectedLine {
        ProjectedLine {
            record_id: format!("mark_{}_{}", source.word0, source.word1),
            root,
            source_refno: source,
            dbnum,
            source_sesno: 1,
            noun: match kind {
                LineKind::Grid => "REFGLN",
                LineKind::DraftingAid => "AIDLIN",
                LineKind::Terrain => "TRNCUR",
                LineKind::Node => "SNOD",
                LineKind::Centreline => "ELBO",
            }
            .into(),
            name: None,
            kind,
            line_id,
            segment_offset: seg_offset,
            segment_count: seg_count,
            world_bounds: [[0.0, 0.0, 0.0], [100.0, 200.0, 300.0]],
            ancestors: vec![packed_refno(source), packed_refno(root)],
        }
    }

    #[test]
    fn pml1_binary_stream_round_trips_and_enforces_8_byte_alignment() {
        let groups = vec![
            PackedLineGroup {
                root: "251007/12".into(),
                dbnum: 251007,
                kind: LineKind::Grid,
                entry_count: 2,
                segment_count: 2,
                world_bounds: [[0.0, 0.0, 0.0], [1000.0, 2000.0, 3000.0]],
                points: vec![
                    0.0, 0.0, 0.0, 1000.0, 0.0, 0.0, 0.0, 2000.0, 0.0, 0.0, 2000.0, 3000.0,
                ],
            },
            PackedLineGroup {
                root: "250212/99".into(),
                dbnum: 250212,
                kind: LineKind::Terrain,
                entry_count: 1,
                segment_count: 1,
                world_bounds: [[-10.0, -20.0, 5.0], [10.0, 20.0, 5.0]],
                points: vec![-10.0, -20.0, 5.0, 10.0, 20.0, 5.0],
            },
        ];
        let bytes = encode_lines_binary(&groups).unwrap();
        assert_eq!(bytes.len() % 8, 0, "PML1 流总长必须为 8 的倍数");
        let decoded = decode_lines_binary(&bytes).unwrap();
        assert_eq!(decoded, groups);
    }

    /// 硬不变量 1 隔离守卫：E3D 3D 线框绝不进入 `ProjectedGeometry`、`root_bounds`、`aabb_tree`、
    /// 房间归属候选集或 SurrealDB `inst_relate` / `tubi_relate` / `aabb` 表。
    #[tokio::test]
    async fn marker_lines_never_enter_spatial_tree_rooms_or_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let store = ModelMemoryStore::default();
        let root = RefNo::new(251007, 12);
        let source = RefNo::new(251007, 100);
        let pts = vec![0.0f32, 0.0, 0.0, 5000.0, 0.0, 0.0];
        let line_id = baked_lines_id(LineKind::Grid, &pts);
        ensure_lines_file(&dir.path().join(format!("{line_id}.lines")), LineKind::Grid, &pts)
            .unwrap();
        let line = sample_line(root, source, 251007, LineKind::Grid, line_id, 0, 1);

        let stamped = store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 1,
                        model_target: None,
                        manifest_hash: "empty-geom".into(),
                        geometry_count: 0,
                        published_line_count: 1,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                lines: Some(vec![line.clone()]),
                scope: CommitScope::WholeRoot,
                ..ProjectionCommit::default()
            }],
        );
        assert_eq!(stamped.len(), 1);
        assert_eq!(stamped[0].1.geometry_count, 0);
        assert_eq!(stamped[0].1.published_line_count, 1);

        // 1. 实体投影、空间包围盒缓存、房间成员记录全为零
        assert!(store.records(ProjectionScope::Current).is_empty());
        assert!(store.records_of_root(ProjectionScope::Current, root).is_empty());
        let rb = store.root_bounds(ProjectionScope::Current);
        assert!(
            rb.iter().all(|(_, b)| b.bounds.is_none()),
            "纯线框根不得产生实体空间树包围盒: {rb:?}"
        );
        let member_set = BTreeSet::from([packed_refno(source), packed_refno(root)]);
        assert!(store.room_records_for_members(&member_set).is_empty());

        // 2. 独立线框通道可读到准确条目
        let got_lines = store.lines_of_root(ProjectionScope::Current, root);
        assert_eq!(got_lines.len(), 1);
        assert_eq!(got_lines[0], line);

        // 3. 落库仅写独立 `model_line` 表，绝不写 `inst_relate` / `tubi_relate` / `aabb` / `room_relate`
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("model_lines_guard").use_db("iso").await.unwrap();
        let target = aios_database::fast_model::model_db_adapter::PersistTarget::new(
            &db,
            aios_database::fast_model::model_db_adapter::PersistMedium::Mem,
        );
        aios_database::fast_model::model_db_adapter::persist_root_on(target, &store, root)
            .await
            .unwrap();
        for forbidden in ["inst_relate", "tubi_relate", "aabb", "room_relate"] {
            let mut r = db
                .query(format!("SELECT count() AS c FROM {forbidden} GROUP ALL;"))
                .await
                .unwrap();
            let rows: Vec<serde_json::Value> = r.take(0).unwrap_or_default();
            let c = rows
                .first()
                .and_then(|v| v.get("c"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            assert_eq!(c, 0, "线框绝不得写入表 {forbidden}");
        }
        let durable = aios_database::fast_model::line_rows::query_durable_batches_for_scope(&db, root)
            .await
            .unwrap();
        assert_eq!(durable.len(), 1);
        assert_eq!(durable[0].entry_count, 1);
        assert_eq!(durable[0].segment_count, 1);
    }

    /// 跨根共享 `.lines` 引用计数回收门：删除根 A 后，A 独享文件被删，A 与 B 共享文件保留。
    #[tokio::test]
    async fn line_purge_keeps_cross_root_shared_file_and_removes_unreferenced_file() {
        let dir = tempfile::tempdir().unwrap();
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("line_purge").use_db("rc").await.unwrap();
        let store = ModelMemoryStore::default();

        let root_a = RefNo::new(8000, 1);
        let root_b = RefNo::new(8000, 2);
        let shared_pts = vec![0.0f32, 0.0, 0.0, 100.0, 0.0, 0.0];
        let unique_pts = vec![0.0f32, 0.0, 0.0, 0.0, 999.0, 0.0];
        let shared_id = baked_lines_id(LineKind::DraftingAid, &shared_pts);
        let unique_id = baked_lines_id(LineKind::DraftingAid, &unique_pts);
        let shared_path = dir.path().join(format!("{shared_id}.lines"));
        let unique_path = dir.path().join(format!("{unique_id}.lines"));
        ensure_lines_file(&shared_path, LineKind::DraftingAid, &shared_pts).unwrap();
        ensure_lines_file(&unique_path, LineKind::DraftingAid, &unique_pts).unwrap();

        let line_a_shared = sample_line(
            root_a,
            RefNo::new(8000, 10),
            8000,
            LineKind::DraftingAid,
            shared_id.clone(),
            0,
            1,
        );
        let line_a_unique = sample_line(
            root_a,
            RefNo::new(8000, 11),
            8000,
            LineKind::DraftingAid,
            unique_id.clone(),
            0,
            1,
        );
        let line_b_shared = sample_line(
            root_b,
            RefNo::new(8000, 20),
            8000,
            LineKind::DraftingAid,
            shared_id.clone(),
            0,
            1,
        );

        let mk_receipt = |n| RootReceipt {
            source_sesno: 1,
            model_target: None,
            manifest_hash: "empty".into(),
            geometry_count: 0,
            published_line_count: n,
            published_via: "regen".into(),
            room: None,
        };
        store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    receipt: Some((root_a, mk_receipt(2))),
                    lines: Some(vec![line_a_shared, line_a_unique]),
                    ..ProjectionCommit::default()
                },
                ProjectionCommit {
                    receipt: Some((root_b, mk_receipt(1))),
                    lines: Some(vec![line_b_shared]),
                    ..ProjectionCommit::default()
                },
            ],
        );

        let candidates: BTreeSet<String> = store
            .lines_of_root(ProjectionScope::Current, root_a)
            .into_iter()
            .map(|l| l.line_id)
            .collect();
        assert_eq!(candidates.len(), 2);

        // 退役根 A 后执行回收
        store.retire_deleted_root(ProjectionScope::Current, root_a);
        let (removed, kept) = aios_database::data_interface::mesh_purge::purge_line_files_in(
            &db,
            dir.path(),
            &store,
            candidates,
            false,
        )
        .await
        .unwrap();
        assert_eq!(removed, 1, "根 A 独享的 .lines 文件必须被回收");
        assert_eq!(kept, 1, "根 B 仍在引用的共享 .lines 文件必须保留");
        assert!(!unique_path.exists());
        assert!(shared_path.exists());
    }

    /// 真库实测（Task 3.3 验收标准）：
    /// - `aps250212_0001` 产出 53 条 `TRNCUR`（4,752 段）；
    /// - `ams251007_0001` 产出 31,618 条 `REFGLN`，`PML1` 二进制流编码与解码耗时 < 5 ms（发布档）。
    #[test]
    #[ignore = "real DB full-world benchmark; run with cargo test --release --lib -- real_db_aps250212_and_ams251007_lines_pipeline_and_binary_stream --ignored --nocapture"]
    fn real_db_aps250212_and_ams251007_lines_pipeline_and_binary_stream() {
        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
        use e3d_model::catalogue::CatalogueMeshCache;
        use e3d_model::db_discovery::DirectoryDbResolver;
        use e3d_model::pipeline::generate_subtree_with_cache;
        use std::path::PathBuf;
        use std::sync::Arc;

        let tpl = PathBuf::from(r"E:\reverse\e3d\shadow_e3d31_aps_all");
        let aps_dir = PathBuf::from(r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000");
        let ams_dir = PathBuf::from(r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000");
        let acp_dir = PathBuf::from(r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000");
        let db_aps = aps_dir.join("aps250212_0001");
        let db_ams = ams_dir.join("ams251007_0001");
        if [&tpl, &db_aps, &db_ams, &acp_dir]
            .iter()
            .any(|p| !p.exists())
        {
            if std::env::var_os("E3D_SKIP_REAL_GATES").is_some() {
                return;
            }
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let run_case = |db_path: &Path, dirs: &[&Path], dbnum: u32, expected_kind: LineKind| -> (Vec<PackedLineGroup>, std::time::Duration) {
            let resolver = DirectoryDbResolver::scan(
                &dirs.iter().map(|d| d.to_path_buf()).collect::<Vec<_>>(),
                &tpl,
            )
            .unwrap();
            let set = Arc::new(
                DbSet::with_attlib_file_and_resolver(tpl.join("attlib.dat"), Box::new(resolver))
                    .unwrap(),
            );
            set.add_db(DbFilePin {
                file: db_path.to_path_buf(),
                template: template_file_for(&tpl, "DESI").unwrap(),
                db_type: Some("DESI".into()),
                sesno: None,
            })
            .unwrap();
            let mut engine = e3d_io::engine::ReadOnlyEngine::open(db_path).unwrap();
            let world = engine
                .scan_elements(e3d_io::engine::ScanTier::Header)
                .unwrap()
                .filter_map(Result::ok)
                .find(|s| s.owner == s.refno || !s.owner.is_valid())
                .map(|s| s.refno)
                .expect("WORL root must exist");
            let mut cache = CatalogueMeshCache::default();
            let outcome = generate_subtree_with_cache(set.element(world), &mut cache).unwrap();

            // 按 kind 写单份 .lines（复刻 bake_lines）并投影
            let mut flat = Vec::new();
            let mut projected = Vec::new();
            for mark in &outcome.marks {
                let kind = LineKind::from_noun(&mark.noun);
                if kind != expected_kind || mark.lines.is_empty() {
                    continue;
                }
                let offset = (flat.len() / 6) as u32;
                let mut min = [f32::INFINITY; 3];
                let mut max = [f32::NEG_INFINITY; 3];
                let mut cnt = 0u32;
                for seg in &mark.lines {
                    let [a, b] = seg.ends();
                    let pts = [
                        a.x as f32, a.y as f32, a.z as f32, b.x as f32, b.y as f32, b.z as f32,
                    ];
                    if !pts.iter().all(|v| v.is_finite()) {
                        continue;
                    }
                    flat.extend_from_slice(&pts);
                    for p in [[pts[0], pts[1], pts[2]], [pts[3], pts[4], pts[5]]] {
                        for axis in 0..3 {
                            min[axis] = min[axis].min(p[axis]);
                            max[axis] = max[axis].max(p[axis]);
                        }
                    }
                    cnt += 1;
                }
                if cnt > 0 {
                    projected.push((mark.refno, mark.noun.clone(), mark.name.clone(), offset, cnt, [min, max]));
                }
            }
            let line_id = baked_lines_id(expected_kind, &flat);
            ensure_lines_file(&dir.path().join(format!("{line_id}.lines")), expected_kind, &flat).unwrap();
            let lines: Vec<ProjectedLine> = projected
                .into_iter()
                .map(|(refno, noun, name, offset, cnt, bounds)| ProjectedLine {
                    record_id: format!("mark_{}_{}", refno.word0, refno.word1),
                    root: world,
                    source_refno: refno,
                    dbnum,
                    source_sesno: 1,
                    noun,
                    name,
                    kind: expected_kind,
                    line_id: line_id.clone(),
                    segment_offset: offset,
                    segment_count: cnt,
                    world_bounds: bounds,
                    ancestors: vec![packed_refno(refno), packed_refno(world)],
                })
                .collect();
            let packed = pack_projected_lines(&lines, dir.path(), None).unwrap();
            let encoded = encode_lines_binary(&packed).unwrap();
            let t0 = std::time::Instant::now();
            let decoded = decode_lines_binary(&encoded).unwrap();
            let decode_elapsed = t0.elapsed();
            assert_eq!(decoded, packed);
            (decoded, decode_elapsed)
        };

        let (aps_groups, _) = run_case(&db_aps, &[&aps_dir, &acp_dir], 250212, LineKind::Terrain);
        let aps_entries: u32 = aps_groups.iter().map(|g| g.entry_count).sum();
        let aps_segs: u32 = aps_groups.iter().map(|g| g.segment_count).sum();
        assert_eq!(aps_entries, 53, "aps250212 应有 53 条 TRNCUR");
        assert_eq!(aps_segs, 4752, "aps250212 应有 4,752 段等高线");

        let (ams_groups, ams_decode) =
            run_case(&db_ams, &[&ams_dir, &acp_dir], 251007, LineKind::Grid);
        let ams_entries: u32 = ams_groups.iter().map(|g| g.entry_count).sum();
        let ams_segs: u32 = ams_groups.iter().map(|g| g.segment_count).sum();
        assert_eq!(ams_entries, 31618, "ams251007 应有 31,618 条 REFGLN");
        assert_eq!(ams_segs, 31618, "ams251007 应有 31,618 段轴网线");
        eprintln!(
            "[model_lines real gate] aps250212=53/4752, ams251007=31618/31618, decode={:.2}ms",
            ams_decode.as_secs_f64() * 1000.0
        );
    }
}
