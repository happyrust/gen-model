//! `model_line` 独立线框持久表（2026-11-27 全链路线框计划 Phase 3 Task 3.1/3.2）。
//!
//! 线框与实体完全物理隔离：绝不写入 `inst_relate`、`tubi_relate`、`inst_geo`、`aabb`、`trans`、`room_relate`。
//! 每根按 `(kind, line_id)` 聚合成紧凑的一行，指向内容寻址的 `<meshes_dir>/<line_id>.lines` 文件——
//! 哪怕 `ams251007` 有 31,618 条 `REFGLN`，落库也只需 1 行 + 1 个 `.lines` 文件。

use aios_core::rs_surreal::IndexedResultsSerdeExt;
use std::collections::{BTreeMap, BTreeSet};

use e3d_io::refno::RefNo;
use serde::{Deserialize, Serialize};
use surrealdb::{Surreal, engine::any::Any};

use crate::fast_model::e3d_mesh_store::{LineKind, is_valid_mesh_key};
use crate::fast_model::model_memory_store::{ProjectedLine, packed_refno};

pub const TABLE: &str = "model_line";

/// 持久层冷读返回的一批线框（对应 `(root, kind, line_id)`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DurableLineBatch {
    pub root: String,
    pub dbnum: u32,
    pub sesno: u32,
    pub kind: String,
    pub line_id: String,
    pub entry_count: u32,
    pub segment_count: u32,
    pub world_bounds: [[f32; 3]; 2],
    #[serde(default)]
    pub anc: Vec<i64>,
}

/// 清掉一根名下的 `model_line` 旧行。
pub fn render_root_clear(root: RefNo) -> String {
    format!(
        "DELETE (SELECT VALUE id FROM {TABLE} WHERE root = pe:⟨{}⟩);\n",
        refno_key(root)
    )
}

/// 批量清掉多根名下的 `model_line` 旧行：单根与无根保持原有渲染，多根合并为一次 `WHERE root IN [...]`。
pub fn render_roots_clear(roots: &[RefNo]) -> String {
    match roots {
        [] => String::new(),
        [root] => render_root_clear(*root),
        many => {
            let root_keys = many
                .iter()
                .map(|root| format!("pe:⟨{}⟩", refno_key(*root)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("DELETE (SELECT VALUE id FROM {TABLE} WHERE root IN [{root_keys}]);\n")
        }
    }
}

/// 清掉整个库名下的 `model_line` 行。
pub fn render_dbnum_clear(dbnum: u32) -> String {
    format!("DELETE (SELECT VALUE id FROM {TABLE} WHERE dbnum = {dbnum});\n")
}

/// 将一根的 `ProjectedLine` 按 `(kind, line_id)` 聚合成幂等 `UPSERT` 语句。
pub fn render_rows(root: RefNo, sesno: u32, lines: &[ProjectedLine]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    struct Agg {
        dbnum: u32,
        entry_count: u32,
        segment_count: u32,
        bounds: [[f32; 3]; 2],
        root_anc: Vec<i64>,
    }
    let mut grouped: BTreeMap<(LineKind, String), Agg> = BTreeMap::new();
    let packed_root = packed_refno(root);
    for line in lines {
        if !is_valid_mesh_key(&line.line_id) {
            continue;
        }
        let key = (line.kind, line.line_id.clone());
        let entry = grouped.entry(key).or_insert_with(|| {
            // 祖先链取「根 → 顶层」，保证对 SITE / ZONE / 根自己查询 `anc CONTAINS` 均能命中。
            let root_anc = line
                .ancestors
                .iter()
                .position(|&a| a == packed_root)
                .map(|idx| line.ancestors[idx..].to_vec())
                .unwrap_or_else(|| vec![packed_root]);
            Agg {
                dbnum: line.dbnum,
                entry_count: 0,
                segment_count: 0,
                bounds: line.world_bounds,
                root_anc,
            }
        });
        entry.entry_count = entry.entry_count.saturating_add(1);
        entry.segment_count = entry.segment_count.saturating_add(line.segment_count);
        for axis in 0..3 {
            entry.bounds[0][axis] = entry.bounds[0][axis].min(line.world_bounds[0][axis]);
            entry.bounds[1][axis] = entry.bounds[1][axis].max(line.world_bounds[1][axis]);
        }
    }

    let root_k = refno_key(root);
    let root_pdms = format!("{}/{}", root.word0, root.word1);
    let mut out = String::new();
    for ((kind, line_id), agg) in grouped {
        let short = &line_id[line_id.len().saturating_sub(12)..];
        let row_id = format!("{root_k}_{}_{short}", kind.as_str());
        let anc_list = agg
            .root_anc
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "UPSERT {TABLE}:⟨{row_id}⟩ CONTENT {{ \
             root: pe:⟨{root_k}⟩, root_pdms: {root_pdms_sql}, dbnum: {dbnum}, sesno: {sesno}, \
             kind: {kind_sql}, line_id: {line_id_sql}, entry_count: {entries}, segment_count: {segs}, \
             world_bounds: [[{minx}, {miny}, {minz}], [{maxx}, {maxy}, {maxz}]], \
             anc: [{anc_list}], written_at: time::now() }};\n",
            root_pdms_sql = sql_string(&root_pdms),
            dbnum = agg.dbnum,
            kind_sql = sql_string(kind.as_str()),
            line_id_sql = sql_string(&line_id),
            entries = agg.entry_count,
            segs = agg.segment_count,
            minx = render_f32(agg.bounds[0][0]),
            miny = render_f32(agg.bounds[0][1]),
            minz = render_f32(agg.bounds[0][2]),
            maxx = render_f32(agg.bounds[1][0]),
            maxy = render_f32(agg.bounds[1][1]),
            maxz = render_f32(agg.bounds[1][2]),
        ));
    }
    out
}

/// 冷读某祖先/根名下的持久 `model_line` 批（内存无缓存或重启后兜底）。
pub async fn query_durable_batches_for_scope(
    db: &Surreal<Any>,
    root: RefNo,
) -> anyhow::Result<Vec<DurableLineBatch>> {
    let packed = packed_refno(root);
    let root_k = refno_key(root);
    let sql = format!(
        "SELECT root_pdms AS root, dbnum, sesno, kind, line_id, entry_count, segment_count, \
         world_bounds, anc FROM {TABLE} WHERE anc CONTAINS {packed} OR root = pe:⟨{root_k}⟩;"
    );
    let mut response = db.query(sql).await?.check()?;
    let rows: Vec<DurableLineBatch> = response.take_serde(0)?;
    Ok(rows)
}

/// 查询持久库里一根是否有任何 `model_line` 产物（供 `on_demand_model` 判定纯线框根非空）。
pub async fn durable_scope_line_count(db: &Surreal<Any>, root: RefNo) -> anyhow::Result<usize> {
    let batches = query_durable_batches_for_scope(db, root).await?;
    Ok(batches.iter().map(|b| b.entry_count as usize).sum())
}

/// 收集某子树范围在持久库中引用的全部 `line_id`（删前收集，供 `mesh_purge` 引用计数回收）。
pub async fn durable_scope_line_ids(
    db: &Surreal<Any>,
    root: RefNo,
) -> anyhow::Result<BTreeSet<String>> {
    let packed = packed_refno(root);
    let root_k = refno_key(root);
    let sql = format!(
        "SELECT VALUE line_id FROM {TABLE} WHERE anc CONTAINS {packed} OR root = pe:⟨{root_k}⟩;"
    );
    let mut response = db.query(sql).await?.check()?;
    let ids: Vec<String> = response.take(0)?;
    Ok(ids
        .into_iter()
        .filter(|id| is_valid_mesh_key(id))
        .collect())
}

/// 收集整库在持久库中引用的全部 `line_id`。
pub async fn durable_dbnum_line_ids(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<BTreeSet<String>> {
    let sql = format!("SELECT VALUE line_id FROM {TABLE} WHERE dbnum = {dbnum};");
    let mut response = db.query(sql).await?.check()?;
    let ids: Vec<String> = response.take(0)?;
    Ok(ids
        .into_iter()
        .filter(|id| is_valid_mesh_key(id))
        .collect())
}

/// 查出候选 `line_id` 中哪些仍在持久库 `model_line` 表中被别的根引用（引用计数保护，避免误删共享 `.lines`）。
pub async fn durable_line_ids_in_use(
    db: &Surreal<Any>,
    candidates: &BTreeSet<String>,
) -> anyhow::Result<BTreeSet<String>> {
    if candidates.is_empty() {
        return Ok(BTreeSet::new());
    }
    let valid: Vec<String> = candidates
        .iter()
        .filter(|id| is_valid_mesh_key(id))
        .cloned()
        .collect();
    if valid.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut in_use = BTreeSet::new();
    for chunk in valid.chunks(500) {
        let mut response = db
            .query(format!(
                "SELECT VALUE line_id FROM {TABLE} WHERE line_id IN $ids;"
            ))
            .bind(("ids", chunk.to_vec()))
            .await?
            .check()?;
        let found: Vec<String> = response.take(0)?;
        in_use.extend(found);
    }
    Ok(in_use)
}

fn refno_key(refno: RefNo) -> String {
    format!("{}_{}", refno.word0, refno.word1)
}

fn render_f32(value: f32) -> String {
    if !value.is_finite() || value == 0.0 {
        "0.0".to_string()
    } else {
        format!("{value}")
    }
}

fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}
