use aios_surreal_compat::TakeSerde;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use aios_core::{NamedAttrMap, NamedAttrValue, RefnoEnum, SUL_DB};
use aios_surreal_compat::Thing;

use crate::runtime_exec::task_context::TaskEnv;
use crate::e3d_direct::ele_ops::EleOperationData;
use crate::e3d_direct::primitives::pe_thing_to_refno;

use super::{configured_delivery_unit_types, resolve_delivery_unit_types};

pub use crate::model_domain::unit_rollup::*;

/// Net change for one `refno` after merging the whole window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetChange {
    pub refno: String,
    pub net: NetOp,
    /// `true` when this net change should trigger model (re)generation.
    pub model_affecting: bool,
}

/// Serializable form of [`merge_net_change_details`] (kept for API stability).
pub fn merge_net_changes(
    range_eles: &std::collections::BTreeMap<u32, Vec<EleOperationData>>,
) -> Vec<NetChange> {
    merge_net_change_details(range_eles)
        .into_iter()
        .map(|d| NetChange {
            refno: d.refno.to_pdms_str(),
            net: d.net,
            model_affecting: d.model_affecting,
        })
        .collect()
}

// Minimal delivery unit resolution (spec §最小交付单元, plan 阶段 3)

/// Net change statistics grouped by the nearest owning ZONE. ZONE is a
/// reporting bucket only; it never becomes an incremental data boundary or a
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZoneSummary {
    /// Empty for the explicit "ZONE 归属未知" bucket.
    pub zone_refno: String,
    pub name: String,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    pub moved_in: u32,
    pub moved_out: u32,
    pub model_affecting: u32,
    /// Affected model roots belonging to this ZONE in either the pre- or
    pub units: Vec<DeliveryUnitSummary>,
}

/// Net change statistics grouped by the nearest owning SITE（ADR-020 第 1 项，
/// S2-G 预览树的顶层语言）。与 [`ZoneSummary`] 同一套分桶引擎：SITE 是选取入口
/// 与报告口径，**不是执行范围**——执行边界仍是（dbnum, 会话号区间）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SiteSummary {
    /// Empty for the explicit "SITE 归属未知" bucket（解析不出 SITE 祖先的变化）.
    pub site_refno: String,
    pub name: String,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    pub moved_in: u32,
    pub moved_out: u32,
    pub model_affecting: u32,
    /// Affected model roots belonging to this SITE in either the pre- or
    pub units: Vec<DeliveryUnitSummary>,
}

/// 报告分桶的中间形态：ZONE 与 SITE 共用同一套引擎（ADR-020「`ZoneSummary`
#[derive(Default)]
pub(crate) struct ReportBucket {
    pub(crate) refno: String,
    pub(crate) name: String,
    pub(crate) added: u32,
    pub(crate) modified: u32,
    pub(crate) deleted: u32,
    pub(crate) moved_in: u32,
    pub(crate) moved_out: u32,
    pub(crate) model_affecting: u32,
    pub(crate) units: Vec<DeliveryUnitSummary>,
    pub(crate) unit_roots: HashSet<String>,
}

pub(crate) fn bucket_key(bucket: &Option<(RefnoEnum, String)>) -> String {
    bucket
        .as_ref()
        .map(|(refno, _)| refno.to_pdms_str())
        .unwrap_or_default()
}

pub(crate) fn bucket_accumulator<'a>(
    buckets: &'a mut BTreeMap<String, ReportBucket>,
    bucket: Option<(RefnoEnum, String)>,
    unknown_label: &str,
) -> &'a mut ReportBucket {
    let key = bucket_key(&bucket);
    buckets.entry(key.clone()).or_insert_with(|| ReportBucket {
        refno: key,
        name: bucket
            .map(|(_, name)| name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| unknown_label.to_string()),
        ..Default::default()
    })
}

/// Pure per-noun report rollup. Counts are deduplicated net changes over the
/// Buckets are keyed / sorted by the ancestor's pdms refno string; the empty
pub(crate) fn build_report_rollup(
    snap: &OwnershipSnapshot,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
    noun: &str,
    unknown_label: &str,
) -> Vec<ReportBucket> {
    let mut buckets: BTreeMap<String, ReportBucket> = BTreeMap::new();

    for change in details {
        if change.net == NetOp::Cancelled {
            continue;
        }
        let old_bucket = resolve_report_ancestor(snap, change.refno, false, noun);
        let new_bucket = resolve_report_ancestor(snap, change.refno, true, noun);
        match change.net {
            NetOp::Added => {
                let acc = bucket_accumulator(&mut buckets, new_bucket, unknown_label);
                acc.added += 1;
                acc.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Deleted => {
                let acc = bucket_accumulator(&mut buckets, old_bucket, unknown_label);
                acc.deleted += 1;
                acc.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Modified if bucket_key(&old_bucket) == bucket_key(&new_bucket) => {
                let acc =
                    bucket_accumulator(&mut buckets, new_bucket.or(old_bucket), unknown_label);
                acc.modified += 1;
                acc.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Modified => {
                let old = bucket_accumulator(&mut buckets, old_bucket, unknown_label);
                old.modified += 1;
                old.moved_out += 1;
                old.model_affecting += u32::from(change.model_affecting);
                let new = bucket_accumulator(&mut buckets, new_bucket, unknown_label);
                new.modified += 1;
                new.moved_in += 1;
                new.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Cancelled => {}
        }
    }

    for unit in units {
        let root = RefnoEnum::from(unit.root_refno.as_str());
        let mut unit_buckets = vec![
            resolve_report_ancestor(snap, root, false, noun),
            resolve_report_ancestor(snap, root, true, noun),
        ];
        unit_buckets.sort_by_key(bucket_key);
        unit_buckets.dedup_by_key(|bucket| bucket_key(bucket));
        for bucket in unit_buckets {
            let acc = bucket_accumulator(&mut buckets, bucket, unknown_label);
            if acc.unit_roots.insert(unit.root_refno.clone()) {
                acc.units.push(unit.clone());
            }
        }
    }

    buckets
        .into_values()
        .map(|mut acc| {
            acc.units.sort_by(|a, b| a.root_refno.cmp(&b.root_refno));
            acc
        })
        .collect()
}

/// Pure ZONE report rollup. Counts are deduplicated net changes over the fixed
pub fn build_zone_rollup(
    snap: &OwnershipSnapshot,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
) -> Vec<ZoneSummary> {
    build_report_rollup(snap, details, units, "ZONE", "ZONE 归属未知")
        .into_iter()
        .map(|bucket| ZoneSummary {
            zone_refno: bucket.refno,
            name: bucket.name,
            added: bucket.added,
            modified: bucket.modified,
            deleted: bucket.deleted,
            moved_in: bucket.moved_in,
            moved_out: bucket.moved_out,
            model_affecting: bucket.model_affecting,
            units: bucket.units,
        })
        .collect()
}

/// Pure SITE report rollup（ADR-020 第 1 项）——与 ZONE 同引擎，只换名词与
pub fn build_site_rollup(
    snap: &OwnershipSnapshot,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
) -> Vec<SiteSummary> {
    build_report_rollup(snap, details, units, "SITE", "SITE 归属未知")
        .into_iter()
        .map(|bucket| SiteSummary {
            site_refno: bucket.refno,
            name: bucket.name,
            added: bucket.added,
            modified: bucket.modified,
            deleted: bucket.deleted,
            moved_in: bucket.moved_in,
            moved_out: bucket.moved_out,
            model_affecting: bucket.model_affecting,
            units: bucket.units,
        })
        .collect()
}

/// Nearest self-or-ancestor whose noun is one of `unit_types` (upper-cased set
/// from [`resolve_delivery_unit_types`]). Walking bottom-up guarantees nested
/// `None` when nothing matches before the chain ends.
pub fn resolve_delivery_unit(
    snap: &OwnershipSnapshot,
    refno: RefnoEnum,
    unit_types: &[String],
    post: bool,
) -> Option<(RefnoEnum, String, String)> {
    let mut cur = refno;
    let mut seen: HashSet<RefnoEnum> = HashSet::new();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if !seen.insert(cur) {
            return None;
        }
        let node = snap.node(cur, post)?;
        let noun = node.noun.trim().to_ascii_uppercase();
        if unit_types.iter().any(|t| t == &noun) {
            return Some((cur, noun, node.name.clone()));
        }
        match node.owner {
            Some(owner) if owner != cur => cur = owner,
            _ => return None,
        }
    }
    None
}

pub use crate::runtime_exec::batch_types::{
    ReverseRefEdges, build_reverse_index_statements, extract_reverse_ref_edges,
    reference_cascade_targets,
};
pub(crate) use crate::runtime_exec::batch_types::{
    reference_edge_eligible, render_ref_rev_edge, value_ref_targets,
};

/// Result of a full `ref_rev` rebuild from the current live `pe → noun-table`
/// records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverseIndexRebuildReport {
    /// Non-deleted `pe` rows captured at rebuild start.
    pub candidate_elements: usize,
    /// Noun-table rows whose `REFNO` points at an absent common `pe` row.
    pub orphan_noun_elements: usize,
    /// Noun-table attribute records successfully loaded.
    pub scanned_elements: usize,
    /// Elements which contributed at least one dependency edge.
    pub indexed_referrers: usize,
    /// Total deduplicated `(referrer, referenced)` edges installed.
    pub inserted_edges: usize,
}

/// Extract all reverse-reference rows represented by complete current-state
/// attribute maps. This is the pure seam shared by the live full rebuild and
pub fn collect_reverse_index_rows<'a>(
    dictionary: &e3d_attlib::AttlibData,
    attmaps: impl IntoIterator<Item = &'a NamedAttrMap>,
) -> Vec<(RefnoEnum, RefnoEnum)> {
    let mut rows = Vec::new();
    for att in attmaps {
        let Some(referrer) = att.get_refno().filter(|r| r.is_valid()) else {
            continue;
        };
        rows.extend(
            reference_cascade_targets(dictionary, att, referrer)
                .into_iter()
                .map(|referenced| (referrer, referenced)),
        );
    }
    rows
}

/// Staging rows are plain `{ in, out }` records: a staging table cannot hold
pub(crate) fn render_reverse_index_insert(table: &str, rows: &[(RefnoEnum, RefnoEnum)]) -> String {
    let values = rows
        .iter()
        .map(|(referrer, referenced)| {
            format!(
                "{{ in: {}, out: {} }}",
                referrer.to_pe_key(),
                referenced.to_pe_key()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    // `RETURN NONE` 与最终 swap 同一个理由：`INSERT` 默认把插入的每一行回给客户端。
    // 重建要写 61 万条边，不关掉就是一路往客户端回传几十 MB 的无人读取的响应。
    format!("INSERT INTO {table} [{values}] RETURN NONE;")
}

fn thing_to_ref_attr(record: Thing) -> NamedAttrValue {
    if matches!(record.key, surrealdb::types::RecordIdKey::Array(_)) {
        NamedAttrValue::RefnoEnumType(record.into())
    } else {
        NamedAttrValue::RefU64Type(record.into())
    }
}

pub(crate) fn decode_reverse_index_attmaps(value: surrealdb::types::Value) -> anyhow::Result<Vec<NamedAttrMap>> {
    use surrealdb::types::Value as SurlValue;

    let SurlValue::Array(values) = value else {
        anyhow::bail!("reverse-index attribute query did not return an array");
    };
    let mut out = Vec::with_capacity(values.len());
    for item in values {
        let SurlValue::Object(obj) = item else {
            continue;
        };
        let mut map = BTreeMap::new();
        for (key, val) in obj.into_inner() {
            match val {
                SurlValue::RecordId(record) => {
                    map.insert(key, thing_to_ref_attr(record));
                }
                SurlValue::Array(items) => {
                    let refs: Vec<RefnoEnum> = items
                        .into_iter()
                        .filter_map(|entry| match entry {
                            SurlValue::RecordId(record) => Some(RefnoEnum::from(record)),
                            _ => None,
                        })
                        .collect();
                    if !refs.is_empty() {
                        map.insert(key, NamedAttrValue::RefU64Array(refs));
                    }
                }
                SurlValue::String(text) if key == "TYPE" => {
                    map.insert(key, NamedAttrValue::StringType(text));
                }
                _ => {}
            }
        }
        out.push(NamedAttrMap { map });
    }
    Ok(out)
}

pub(crate) async fn insert_reverse_index_stage_rows(
    table: &str,
    rows: &[(RefnoEnum, RefnoEnum)],
    chunk_size: usize,
) -> anyhow::Result<()> {
    for edge_chunk in rows.chunks(chunk_size) {
        if edge_chunk.is_empty() {
            continue;
        }
        SUL_DB
            .query(render_reverse_index_insert(table, edge_chunk))
            .await
            .map_err(|e| anyhow::anyhow!("write reverse-index staging chunk failed: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("write reverse-index staging statement failed: {e}"))?;
    }
    Ok(())
}

/// 只重建这批引用者的出向 `ref_rev` 边——增量维护失败后的定点修复。
/// 形状与 [`build_reverse_index_statements`] 一致：先按元素自身的邻接清掉旧的出向边，
pub async fn repair_reverse_index_for(referrers: &[RefnoEnum]) -> anyhow::Result<()> {
    let schema = crate::e3d_direct::direct_store::DirectSchema::shared()?;
    const CHUNK: usize = 500;
    for chunk in referrers.chunks(CHUNK) {
        let deletes = chunk
            .iter()
            .map(|referrer| format!("DELETE {}->ref_rev;", referrer.to_pe_key()))
            .collect::<Vec<_>>()
            .join("\n");
        SUL_DB
            .query(deletes)
            .await
            .map_err(|e| anyhow::anyhow!("清理待修复引用者的旧边失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("清理待修复引用者的旧边语句失败: {e}"))?;

        let ids = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(", ");
        let mut response = SUL_DB
            .query(format!("SELECT VALUE refno.* FROM [{ids}] WHERE !deleted;"))
            .await
            .map_err(|e| anyhow::anyhow!("读取待修复引用者的当前属性失败: {e}"))?;
        let value: surrealdb::types::Value = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解码待修复引用者的当前属性失败: {e}"))?;
        let rows = collect_reverse_index_rows(schema.attlib(), &decode_reverse_index_attmaps(value)?);
        if rows.is_empty() {
            continue;
        }

        let values = rows
            .iter()
            .map(|(referrer, referenced)| render_ref_rev_edge(&referrer.to_pe_key(), *referenced))
            .collect::<Vec<_>>()
            .join(", ");
        SUL_DB
            .query(format!("INSERT RELATION INTO ref_rev [{values}];"))
            .await
            .map_err(|e| anyhow::anyhow!("重建引用者的出向边失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("重建引用者的出向边语句失败: {e}"))?;
    }
    Ok(())
}

/// Rebuild the complete reverse-reference index from all current, non-deleted
/// This is intentionally an explicit service operation rather than part of the
/// changes remain covered by [`build_reverse_index_statements`].
pub async fn rebuild_reverse_index() -> anyhow::Result<ReverseIndexRebuildReport> {
    let schema = crate::e3d_direct::direct_store::DirectSchema::shared()?;
    const STAGE_TABLE: &str = "ref_rev_rebuild";
    // 200 而不是 500：每批 `SELECT VALUE refno.*` 的响应在真库上约 120 KB（500 条），
    // WebSocket 客户端累计到第 97 批左右就撞 `receiving from an empty and closed
    const READ_CHUNK: usize = 200;
    const WRITE_CHUNK: usize = 500;

    SUL_DB
        .query(format!(
            "DEFINE TABLE IF NOT EXISTS {STAGE_TABLE} SCHEMALESS; DELETE {STAGE_TABLE};"
        ))
        .await
        .map_err(|e| anyhow::anyhow!("clear reverse-index staging table failed: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("clear reverse-index staging statement failed: {e}"))?;

    let build_result = async {
        // Snapshot the source ids first. Chunked direct-record reads avoid both
        // a giant websocket response and unstable OFFSET pagination.
        let mut response = SUL_DB
            .query("SELECT VALUE id FROM pe WHERE !deleted;")
            .await
            .map_err(|e| anyhow::anyhow!("load reverse-index source ids failed: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("load reverse-index source ids statement failed: {e}"))?;
        let source_ids = response
            .take::<Vec<aios_surreal_compat::Thing>>(0)
            .map_err(|e| anyhow::anyhow!("decode reverse-index source ids failed: {e}"))?;
        let source_ids = source_ids
            .into_iter()
            .map(pe_thing_to_refno)
            .collect::<anyhow::Result<Vec<_>>>()?;

        let mut scanned_elements = 0usize;
        let mut orphan_noun_elements = 0usize;
        let mut indexed_referrer_ids = HashSet::new();
        let mut seen_edges = HashSet::new();
        let mut inserted_edges = 0usize;

        for id_chunk in source_ids.chunks(READ_CHUNK) {
            let ids = id_chunk
                .iter()
                .map(RefnoEnum::to_pe_key)
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("SELECT VALUE refno.* FROM [{ids}];");
            let mut response = SUL_DB
                .query(&sql)
                .await
                .map_err(|e| anyhow::anyhow!("load reverse-index attribute chunk failed: {e}"))?;
            let value: surrealdb::types::Value = response
                .take(0)
                .map_err(|e| anyhow::anyhow!("decode reverse-index attribute chunk failed: {e}"))?;
            let attmaps = decode_reverse_index_attmaps(value)?;
            scanned_elements += attmaps.len();

            let rows = collect_reverse_index_rows(schema.attlib(), &attmaps)
                .into_iter()
                .filter(|edge| seen_edges.insert(*edge))
                .collect::<Vec<_>>();
            indexed_referrer_ids.extend(rows.iter().map(|(referrer, _)| *referrer));
            inserted_edges += rows.len();
            insert_reverse_index_stage_rows(STAGE_TABLE, &rows, WRITE_CHUNK).await?;
        }

        // Some implicit/structural members exist only in their noun table while
        // their common `pe` row is absent. Scan actual SurrealDB noun tables as
        // a supplement; otherwise genuine consumers such as 11 of the 72 DAMP
        let nouns = crate::runtime_exec::fast_delete::noun_tables_on(&SUL_DB).await?;
        for noun in nouns {
            if noun == "ATT_UDA" {
                continue;
            }
            let mut start = 0usize;
            loop {
                let sql = format!(
                    "SELECT * FROM {noun} \
                     WHERE type::is_record(REFNO) AND !record::exists(REFNO) \
                     LIMIT {READ_CHUNK} START {start};"
                );
                let mut response = SUL_DB.query(&sql).await.map_err(|e| {
                    anyhow::anyhow!("load orphan noun rows from {noun} failed: {e}")
                })?;
                let value: surrealdb::types::Value = response.take(0).map_err(|e| {
                    anyhow::anyhow!("decode orphan noun rows from {noun} failed: {e}")
                })?;
                let attmaps = decode_reverse_index_attmaps(value)?;
                if attmaps.is_empty() {
                    break;
                }
                let count = attmaps.len();
                orphan_noun_elements += count;
                scanned_elements += count;
                let rows = collect_reverse_index_rows(schema.attlib(), &attmaps)
                    .into_iter()
                    .filter(|edge| seen_edges.insert(*edge))
                    .collect::<Vec<_>>();
                indexed_referrer_ids.extend(rows.iter().map(|(referrer, _)| *referrer));
                inserted_edges += rows.len();
                insert_reverse_index_stage_rows(STAGE_TABLE, &rows, WRITE_CHUNK).await?;
                start += count;
            }
        }

        // The composite `ref_rev:[in, out]` id makes the swap deduplicate by
        // `RETURN NONE` 不能省：`INSERT RELATION ... (SELECT ...)` 默认把插入的每一行
        // 客户端却先在 WebSocket 上撞 `receiving from an empty and closed channel`，
        // 610605 行、SPCO 23274_295504 的 75 个引用者全在）。实测 20000 行 2021 KB
        let swap_sql = format!(
            "BEGIN TRANSACTION;\n\
             DELETE ref_rev;\n\
             INSERT RELATION INTO ref_rev \
                 (SELECT type::record('ref_rev', [in, out]) AS id, in, out FROM {STAGE_TABLE}) \
                 RETURN NONE;\n\
             DELETE {STAGE_TABLE};\n\
             COMMIT TRANSACTION;\n\
             REMOVE INDEX IF EXISTS ref_rev_unique ON TABLE ref_rev;\n\
             REMOVE INDEX IF EXISTS ref_rev_by_referenced ON TABLE ref_rev;\n\
             REMOVE INDEX IF EXISTS ref_rev_by_referrer ON TABLE ref_rev;"
        );
        SUL_DB
            .query(swap_sql)
            .await
            .map_err(|e| anyhow::anyhow!("swap rebuilt reverse index failed: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("swap rebuilt reverse index statement failed: {e}"))?;

        Ok::<_, anyhow::Error>(ReverseIndexRebuildReport {
            candidate_elements: source_ids.len(),
            orphan_noun_elements,
            scanned_elements,
            indexed_referrers: indexed_referrer_ids.len(),
            inserted_edges,
        })
    }
    .await;

    if build_result.is_err() {
        // Best-effort cleanup only; the live table was never touched unless the
        let _ = SUL_DB.query(format!("DELETE {STAGE_TABLE};")).await;
    }
    build_result
}

/// Drive the transitive reverse-reference load over an injectable edge fetcher.
/// Each round asks for the edges of the referrers discovered by the previous
/// (SPCO/SCOM) that carry no delivery unit of their own. `visited` makes cycles
pub(crate) async fn collect_ref_reversal_closure<F, Fut>(
    seeds: &HashSet<RefnoEnum>,
    fetch: F,
) -> anyhow::Result<HashMap<RefnoEnum, Vec<RefnoEnum>>>
where
    F: FnMut(HashSet<RefnoEnum>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Vec<(RefnoEnum, RefnoEnum)>>>,
{
    Ok(collect_ref_reversal_closure_with_limit(
        seeds,
        MAX_REVERSE_CASCADE_REFERRERS,
        Some(MAX_REVERSE_CASCADE_HOPS),
        fetch,
    )
    .await?
    .0)
}

pub(crate) async fn load_base_graph(
    seeds: HashSet<RefnoEnum>,
) -> anyhow::Result<HashMap<RefnoEnum, OwnerNode>> {
    collect_base_graph(seeds, |frontier| fetch_base_graph_nodes(&SUL_DB, frontier)).await
}

/// ZONE 与 SITE 两份报告分桶共享同一张 pre/post 所有权快照（ADR-020：在既有
pub(crate) async fn resolve_report_rollups(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
) -> anyhow::Result<(Vec<ZoneSummary>, Vec<SiteSummary>)> {
    if details.iter().all(|detail| detail.net == NetOp::Cancelled) {
        return Ok((Vec::new(), Vec::new()));
    }
    let (overlay, deleted_post) = build_owner_overlay(range_eles);
    let mut seeds: HashSet<RefnoEnum> = details.iter().map(|detail| detail.refno).collect();
    seeds.extend(overlay.values().filter_map(|node| node.owner));
    let snap = OwnershipSnapshot {
        base: load_base_graph(seeds).await?,
        overlay,
        deleted_post,
        ref_reversal: HashMap::new(),
    };
    Ok((
        build_zone_rollup(&snap, details, units),
        build_site_rollup(&snap, details, units),
    ))
}

/// Registered dbnums whose db_type is known and is NOT `DESI` (CATA / SYST /
/// DICT / …). Exclusion set on purpose: a row with a missing db_type keeps the
pub(crate) async fn load_non_design_dbnums_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<HashSet<u32>> {
    #[derive(Deserialize)]
    struct Row {
        dbnum: Option<u32>,
    }
    let table = crate::store_ops::dbnum_state::WATERMARK_TABLE;
    let mut response = db
        .query(format!(
            "SELECT dbnum FROM {table} WHERE db_type != NONE AND db_type != '' \
             AND db_type != 'DESI';"
        ))
        .await?
        .check()
        .map_err(|error| anyhow::anyhow!("load non-design dbnums statement failed: {error}"))?;
    let rows: Vec<Row> = response.take_serde(0)?;
    Ok(rows.into_iter().filter_map(|row| row.dbnum).collect())
}

/// 这个引用者算不算「设计侧」的引用者（纯函数）。
/// `dbnum` 为 `None` 表示反查不可得 —— **保守保留**。多规划一次重生成是可控成本；
/// 这个判断过去写成 `non_design_dbnums.contains(&referrer.refno().get_0())`，
/// 拿 Ref0 直接当 dbnum 比。两者不是一回事（`cata_closure::dbnum_of_ref0`
/// 这层专门的反查就是为此而设），于是两个方向都会错：Ref0 撞不上任何非设计 dbnum 时目录
/// 中间体混进来成为永远失败的垃圾根；Ref0 恰好等于某个非 DESI 库的 dbnum 时，
pub(crate) fn referrer_is_design(dbnum: Option<u32>, non_design_dbnums: &HashSet<u32>) -> bool {
    dbnum.is_none_or(|dbnum| !non_design_dbnums.contains(&dbnum))
}

/// 批量取引用者所属的真实库号（`pe.dbnum`）。
/// 查不到记录、或记录上没有这个字段的引用者不出现在返回值里，由
pub(crate) async fn load_referrer_dbnums_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    referrers: &HashSet<RefnoEnum>,
) -> anyhow::Result<HashMap<RefnoEnum, u32>> {
    const QUERY_CHUNK: usize = 500;

    #[derive(Deserialize)]
    struct DbnumRow {
        id: Thing,
        #[serde(default)]
        dbnum: Option<u32>,
    }

    let keys = referrers
        .iter()
        .filter(|refno| refno.is_valid())
        .map(RefnoEnum::to_pe_key)
        .collect::<Vec<_>>();
    let mut by_refno = HashMap::new();

    for chunk in keys.chunks(QUERY_CHUNK) {
        let mut response = db
            .query(format!(
                "SELECT id, dbnum FROM [{}] WHERE record::exists(id);",
                chunk.join(",")
            ))
            .await
            .map_err(|error| anyhow::anyhow!("读取引用者所属库号失败: {error}"))?
            .check()
            .map_err(|error| anyhow::anyhow!("读取引用者所属库号语句失败: {error}"))?;
        for row in response
            .take_serde::<Vec<DbnumRow>>(0)
            .map_err(|error| anyhow::anyhow!("解码引用者所属库号失败: {error}"))?
        {
            if let Some(dbnum) = row.dbnum {
                by_refno.insert(pe_thing_to_refno(row.id)?, dbnum);
            }
        }
    }
    Ok(by_refno)
}

/// Re-expand a deferred reverse-cascade seed against the current graph. The
/// walked through but never rooted: their catalogue owner chain (SELE/SPEC/…)
pub(crate) async fn expand_live_reverse_cascade(
    env: TaskEnv<'_>,
    seed: RefnoEnum,
) -> anyhow::Result<Vec<crate::model_domain::generation_root::GenerationRoot>> {
    use crate::model_domain::generation_root::{
        GenerationNode, configured_delivery_unit_types, resolve_element_generation_root,
    };

    let unit_types = configured_delivery_unit_types();
    let non_design_dbnums = load_non_design_dbnums_on(env.db).await?;
    let (reversal, _) = collect_ref_reversal_closure_with_limit(
        &HashSet::from([seed]),
        usize::MAX,
        None,
        |frontier| async move { fetch_ref_rev_edges(env.data_face, env.db, &frontier).await },
    )
    .await?;
    let referrers = reversal.values().flatten().copied().collect::<HashSet<_>>();
    let graph = load_base_graph_on(env.db, referrers.clone()).await?;
    let referrer_dbnums = load_referrer_dbnums_on(env.db, &referrers).await?;
    let mut unresolved: Vec<String> = Vec::new();
    let mut roots = BTreeMap::new();

    for referrer in &referrers {
        let dbnum = referrer_dbnums.get(referrer).copied();
        if dbnum.is_none() {
            unresolved.push(referrer.to_pdms_str());
        }
        if !referrer_is_design(dbnum, &non_design_dbnums) {
            continue;
        }
        if let Some(root) = resolve_element_generation_root(*referrer, &unit_types, |candidate| {
            graph.get(&candidate).map(|node| GenerationNode {
                owner: node.owner,
                noun: node.noun.clone(),
                name: node.name.clone(),
            })
        }) {
            roots.insert(root.root.to_pdms_str(), root);
        }
    }
    if !unresolved.is_empty() {
        // 保守分支已经生效（这些引用者被保留了），所以这不是失败，是「多算了几次」
        // 的降级通知。但它必须说出来：`pe.dbnum` 大面积缺失意味着有一批库是用旧路径
        let message = format!(
            "反向级联：{} 个引用者查不到所属库号（pe.dbnum 缺失），已按设计侧保守保留；样例: {}",
            unresolved.len(),
            skip_samples(&unresolved)
        );
        log::warn!("{message}");
        println!("{message}");
    }
    // T-P-5（ADR-063 CATA `ref_rev` 收口）：一个引用者都反查不到时，`ref_rev` 里没有这个目录件的
    // 入边——要么它真的没人引用，要么这张引用表是空的 / 没建索引 / 没被解析过。后两种会让级联
    if referrers.is_empty() {
        let message = format!(
            "反向级联：目录件 {} 在 ref_rev 里没有任何入边，本次不展开任何设计根\
             （若这是空索引 / 未解析的库，级联会漏算，请核对 ref_rev）",
            seed.to_pdms_str()
        );
        log::warn!("{message}");
        println!("{message}");
    }
    Ok(roots.into_values().collect())
}

