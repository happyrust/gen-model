//! 把一根已经落在 RocksDB 里的投影按需装回 [`ModelMemoryStore`]。
//! 整库初始化与 `/model/generate` 的持久缓存命中都不把根留在内存里（ADR-077 / #146）。
//! 刚体前移和单元增量只对「本窗口要点名的那几根」回读，读穿（mem）不走这里。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Instant;

use aios_core::RefnoEnum;
use anyhow::Context;
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use e3d_model::primitive_instance::PrimitiveMeshKey;
use glam::{DMat4, DQuat, DVec3};
use serde::Deserialize;
use serde_json::Value;
use surrealdb::engine::any::Any;
use surrealdb::sql::Thing;
use surrealdb::Surreal;

use crate::model::mesh_store::geometry_record_id;
use crate::model::memory_store::{
    ModelMemoryStore, ProjectedGeometry, ProjectedShape, ProjectedTube, RootReceipt, manifest_hash,
    packed_refno,
};
use crate::model::types::parse_refno;
use crate::model_domain::generation_root::refno_from_e3d;
use aios_e3d_record::refno_route::refno_dbnum_of;

/// 回执上的来源标记。几何没有匹配的原始输入时不得推定目标。
pub(crate) const HYDRATED_VIA: &str = "hydrate";

const PAGE_ROWS: usize = 5000;
const MAX_PAGES: usize = 64;

/// 本窗口要尝试装回的一根，以及它这一窗的基线 S / 目标 T。
#[derive(Debug, Clone, Copy)]
pub(crate) struct RepublishRoot { pub root: RefNo, pub baseline_sesno: u32, pub target_sesno: u32, }

/// 从库上读回来、还没装进内存的一根。
#[derive(Debug, Clone)]
pub(crate) struct DurableRootImage {
    pub records: Vec<ProjectedGeometry>,
    pub receipt: RootReceipt,
    /// 读库之前 [`ModelMemoryStore::commit_epoch`] 的取值。装入时对不上就放弃。
    pub observed_epoch: u64,
}

#[derive(Default)]
pub(crate) struct HydratedBatch {
    armed: bool,
    images: HashMap<RefNo, Result<DurableRootImage, String>>,
    outcomes: HashMap<RefNo, Result<(), String>>,
}

impl HydratedBatch {
    pub(crate) fn unarmed() -> Self { Self::default() }

    pub(crate) fn armed(images: HashMap<RefNo, Result<DurableRootImage, String>>) -> Self {
        Self {
            armed: true,
            images,
            outcomes: HashMap::new(),
        }
    }

    /// 投影仍不完整时，执行体要用的那句回退原因。没武装（读穿 / mem / 测试直接调执行体）保持原句。
    pub(crate) fn incomplete_reason(&self, root: RefNo) -> String {
        if !self.armed {
            return "projection incomplete".to_string();
        }
        match self.outcomes.get(&root) {
            Some(Ok(())) => {
                "durable hydrate failed: projection still incomplete after load".to_string()
            }
            Some(Err(reason)) => reason.clone(),
            None => match self.images.get(&root) {
                Some(Err(reason)) => reason.clone(),
                _ => "durable hydrate failed: no durable image".to_string(),
            },
        }
    }

    /// 把武装好的根装进 `store`。没武装则什么都不做（读穿路径）。
    pub(crate) fn install_into(&mut self, store: &ModelMemoryStore, mesh_dir: &Path, specs: &[RepublishRoot]) {
        if !self.armed {
            return;
        }
        // 同库批量预热在读库前拍下的是同一个 `observed_epoch`；前一根 `restore_root` 自己经
        // `state.insert` 推进了该库的 `commit_epochs`，这里按库记住 `(起点纪元, 本批推进后的当前纪元)`，
        let mut self_advanced: HashMap<u32, (u64, u64)> = HashMap::new();
        for spec in specs {
            let Some(image) = self.images.remove(&spec.root) else {
                continue;
            };
            let outcome = match image {
                Err(error) => Err(error),
                Ok(image) => install_one(store, mesh_dir, spec, image, &mut self_advanced),
            };
            self.outcomes.insert(spec.root, outcome);
        }
    }
}

/// #146 的同一道门：只有持久介质、且不是读穿，才许按根回读。
pub(crate) fn enabled() -> bool {
    enabled_for(
        crate::options::store_mode().is_durable(),
        crate::options::data_face().is_read_through(),
    )
}

pub(crate) fn enabled_for(durable: bool, read_through: bool) -> bool { durable && !read_through }

fn install_one(
    store: &ModelMemoryStore,
    mesh_dir: &Path,
    spec: &RepublishRoot,
    image: DurableRootImage,
    self_advanced: &mut HashMap<u32, (u64, u64)>,
) -> Result<(), String> {
    if let Some(reason) = rejection(&image, spec.root, mesh_dir, spec.baseline_sesno, spec.target_sesno)
    {
        return Err(reason);
    }
    let dbnum = spec.root.dbno();
    let expected_epoch = match self_advanced.get(&dbnum).copied() {
        Some((base_epoch, current_epoch)) if base_epoch == image.observed_epoch => current_epoch,
        _ => image.observed_epoch,
    };
    let Some(new_epoch) = store.restore_root(
        spec.root,
        image.records,
        image.receipt,
        expected_epoch,
    ) else {
        return Err(format!(
            "durable hydrate failed: projection epoch changed while reading root {} (dbnum {dbnum})",
            spec.root
        ));
    };
    self_advanced.insert(dbnum, (image.observed_epoch, new_epoch));
    Ok(())
}

/// 校验不过就返回回退原因；通过返回 `None`。
pub(crate) fn rejection(
    image: &DurableRootImage,
    root: RefNo,
    mesh_dir: &Path,
    baseline_sesno: u32,
    target_sesno: u32,
) -> Option<String> {
    if image.records.is_empty() {
        return Some(format!("durable hydrate failed: no durable geometry rows for root {root}"));
    }
    if image.receipt.geometry_count != image.records.len() {
        return Some(format!(
            "durable receipt mismatch: receipt expects {} geometries, durable store has {} for root {root}",
            image.receipt.geometry_count,
            image.records.len()
        ));
    }
    if let Some(decoded) = refno_dbnum_of(root) {
        if let Some(record) = image.records.iter().find(|record| record.dbnum != decoded) {
            return Some(format!(
                "durable hydrate failed: record {} dbnum {} does not match root code {decoded}",
                record.record_id, record.dbnum
            ));
        }
    }
    let packed = packed_refno(root);
    if let Some(record) = image
        .records
        .iter()
        .find(|record| !record.ancestors.contains(&packed))
    {
        return Some(format!("durable hydrate failed: record {} is not under root {root}", record.record_id));
    }
    if let Some(record) = image
        .records
        .iter()
        .find(|record| record.source_sesno > image.receipt.source_sesno)
    {
        return Some(format!(
            "durable receipt mismatch: record {} sesno {} is newer than receipt sesno {}",
            record.record_id, record.source_sesno, image.receipt.source_sesno
        ));
    }
    // 旧库可能只有一部分行已到 T。缺少共同的输入时，不能让幂等闸把它认成已完整重放。
    if image.receipt.source_sesno == target_sesno && image.receipt.model_target.is_none() {
        return Some(format!("durable hydrate failed: no model target for replay of root {root}"));
    }
    if !receipt_sesno_agrees(image.receipt.source_sesno, baseline_sesno, target_sesno) {
        return Some(format!(
            "durable receipt mismatch: receipt sesno {} vs baseline {baseline_sesno} (target {target_sesno})",
            image.receipt.source_sesno
        ));
    }
    if let Some(record) = image.records.iter().find(|record| {
        !mesh_dir
            .join(format!("{}.mesh", record.mesh_id))
            .is_file()
    }) {
        return Some(format!(
            "durable hydrate failed: mesh {} missing for record {}",
            record.mesh_id, record.record_id
        ));
    }
    None
}

/// 回执停在本窗基线 S 或更早，或者已经在目标 T 上（重放）。比 S 新又不在 T，Δ 对不上。
pub(crate) fn receipt_sesno_agrees(receipt_sesno: u32, baseline_sesno: u32, target_sesno: u32) -> bool {
    receipt_sesno == target_sesno || receipt_sesno <= baseline_sesno
}

pub(crate) fn image_from_records(
    records: Vec<ProjectedGeometry>,
    observed_epoch: u64,
) -> Result<DurableRootImage, String> {
    if records.is_empty() {
        return Err("durable hydrate failed: no durable geometry rows".to_string());
    }
    let source_sesno = records
        .iter()
        .map(|record| record.source_sesno)
        .max().unwrap_or(0);
    if source_sesno == 0 {
        return Err("durable hydrate failed: durable rows have no model_sesno".to_string());
    }
    let (manifest_hash, _) = manifest_hash(&records)
        .map_err(|error| format!("durable hydrate failed: manifest: {error:#}"))?;
    Ok(DurableRootImage {
        receipt: RootReceipt {
            source_sesno,
            model_target: None,
            manifest_hash,
            geometry_count: records.len(),
            published_line_count: 0,
            published_via: HYDRATED_VIA.to_string(),
            room: None,
        },
        records,
        observed_epoch,
    })
}

/// 生产入口：只读这几根。整库失败时每根都带同一句可区分的原因，不把连接串写进回退理由。
pub(crate) async fn load_for_republish(roots: &[RefNo]) -> HashMap<RefNo, Result<DurableRootImage, String>> {
    if roots.is_empty() {
        return HashMap::new();
    }
    match load_on(&aios_core::SUL_DB, roots).await {
        Ok(map) => map,
        Err(error) => {
            let reason = format!("durable hydrate failed: {}", public_db_error(&error));
            roots
                .iter()
                .map(|root| (*root, Err(reason.clone())))
                .collect()
        }
    }
}

pub(crate) async fn load_on(
    db: &Surreal<Any>,
    roots: &[RefNo],
) -> anyhow::Result<HashMap<RefNo, Result<DurableRootImage, String>>> {
    let mut out = HashMap::new();
    for root in roots {
        let started = Instant::now();
        let epoch = ModelMemoryStore::global().commit_epoch(root.dbno());
        let loaded = load_root(db, *root, epoch).await;
        match &loaded {
            Ok(image) => println!(
                "[durable hydrate] root {root} records {} receipt_sesno {} elapsed_ms {}",
                image.records.len(),
                image.receipt.source_sesno,
                started.elapsed().as_millis()
            ),
            Err(error) => println!(
                "[durable hydrate] root {root} failed in {} ms: {error}",
                started.elapsed().as_millis()
            ),
        }
        out.insert(*root, loaded);
    }
    Ok(out)
}

async fn load_root(db: &Surreal<Any>, root: RefNo, observed_epoch: u64) -> Result<DurableRootImage, String> {
    let root_enum = refno_from_e3d(root);
    let insts = read_table(db, root_enum, Table::Inst)
        .await
        .map_err(|error| format!("durable hydrate failed: {}", public_db_error(&error)))?;
    let tubes = read_table(db, root_enum, Table::Tube)
        .await
        .map_err(|error| format!("durable hydrate failed: {}", public_db_error(&error)))?;
    let input = crate::model::geometry_input::common_input(insts.iter().chain(&tubes))
        .map(|(key, version)| (key.to_owned(), version.map(str::to_owned)));
    let mut records = Vec::new();
    let mut canonical_meshes = Vec::new();
    for row in insts {
        let (record, mesh_for_bounds) = decode_inst(&row)
            .map_err(|error| format!("durable hydrate failed: {error}"))?;
        if let Some(mesh_id) = mesh_for_bounds {
            canonical_meshes.push(mesh_id);
        }
        records.push(record);
    }
    let bounds = local_bounds_of(db, &canonical_meshes)
        .await
        .map_err(|error| format!("durable hydrate failed: {}", public_db_error(&error)))?;
    for record in &mut records {
        if let ProjectedShape::Canonical {
            local_bounds,
            ..
        } = &mut record.shape
        {
            let Some(found) = bounds.get(&record.mesh_id).copied() else {
                return Err(format!("durable hydrate failed: canonical mesh {} has no local bounds", record.mesh_id));
            };
            *local_bounds = found;
        }
    }
    for row in tubes {
        records.push(decode_tube(&row).map_err(|error| format!("durable hydrate failed: {error}"))?);
    }
    let line_count = crate::model::line_rows::durable_scope_line_count(db, root)
        .await
        .map_err(|error| format!("durable hydrate failed: {}", public_db_error(&error)))?;
    dedupe_records(&mut records);
    let mut image = image_from_records(records, observed_epoch)?;
    image.receipt.published_line_count = line_count;
    if let (Some((key, version)), Some(dbnum)) = (input, refno_dbnum_of(root)) {
        let target = crate::model::geometry_input::read(db, (&key, version.as_deref()), dbnum, image.receipt.source_sesno)
            .await
            .map_err(|error| format!("durable hydrate failed: {}", public_db_error(&error)))?;
        if let Some(target) = target {
            // 局部提交会保留未动构件的旧会话。整根发布版本以验证过的生成输入为准。
            image.receipt.source_sesno = target.design.session;
            image.receipt.model_target = Some(target);
        }
    }
    Ok(image)
}

fn dedupe_records(records: &mut Vec<ProjectedGeometry>) {
    let mut seen = BTreeMap::<String, usize>::new();
    let mut kept: Vec<ProjectedGeometry> = Vec::new();
    for record in records.drain(..) {
        if let Some(index) = seen.get(&record.record_id).copied() {
            if record.source_sesno >= kept[index].source_sesno {
                kept[index] = record;
            }
            continue;
        }
        seen.insert(record.record_id.clone(), kept.len());
        kept.push(record);
    }
    *records = kept;
}

#[derive(Clone, Copy)]
enum Table {
    Inst,
    Tube,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Self::Inst => "inst_relate",
            Self::Tube => "tubi_relate",
        }
    }
}

async fn read_table(db: &Surreal<Any>, root: RefnoEnum, table: Table) -> anyhow::Result<Vec<Value>> {
    let packed = root.refno().0;
    let owner = root.to_pe_key();
    let mut cursor: Option<Thing> = None;
    let mut rows = Vec::new();
    for _ in 0..MAX_PAGES {
        let page = read_page(db, table, packed, &owner, cursor.as_ref()).await?;
        let advanced = page
            .first()
            .map(|row| &row.rid);
        if let (Some(cursor), Some(first)) = (cursor.as_ref(), advanced) {
            anyhow::ensure!(first > cursor, "durable {} page of {root} did not move past its cursor", table.name());
        }
        let full = page.len() == PAGE_ROWS;
        if let Some(last) = page.last() {
            cursor = Some(last.rid.clone());
        }
        rows.extend(page.into_iter().map(|row| row.row));
        if !full {
            return Ok(rows);
        }
    }
    anyhow::bail!(
        "root {root} exceeded the {} row hydrate budget",
        PAGE_ROWS * MAX_PAGES
    );
}

#[derive(Debug, Deserialize)]
struct PageWire {
    rid: Thing,
    row: Value,
}

async fn read_page(
    db: &Surreal<Any>,
    table: Table,
    packed: u64,
    owner: &str,
    cursor: Option<&Thing>,
) -> anyhow::Result<Vec<PageWire>> {
    let literal = cursor.map(Thing::to_string);
    let sql = page_sql(table, packed, owner, literal.as_deref());
    let mut response = db.query(&sql).await?.check()?;
    let rows: Vec<PageWire> = response.take(0)?;
    Ok(rows)
}

fn page_sql(table: Table, packed: u64, owner: &str, cursor: Option<&str>) -> String {
    let cursor = cursor
        .map(|cursor| format!(" AND id > {cursor}"))
        .unwrap_or_default();
    let (projection, geometry) = match table {
        Table::Inst => (
            "id AS record_order, <string>record::id(id) AS record_id, <string>record::id(in) AS source, \
             anc, model_sesno, input_sha256, input_version, generic ?? '' AS noun, dbnum, booled ?? false AS booled, \
             booled_id ?? '' AS booled_id, \
             aabb_d AS aabb_d, world_trans_d AS world_trans_d, \
             insts_flat ?? [] AS insts_flat",
            "aabb_d != NONE AND world_trans_d != NONE AND model_sesno != NONE",
        ),
        Table::Tube => (
            // 管身的记录 id 不在行上：[`decode_tube`] 按直段身份（分支、两端、序号）现算。
            "id AS record_order, <string>record::id(in) AS source, \
             <string>record::id(out) AS mesh_id, \
             IF leave IS NONE { '' } ELSE { <string>record::id(leave) } AS tube_from, \
             IF arrive IS NONE { '' } ELSE { <string>record::id(arrive) } AS tube_to, \
             route_ordinal ?? 0 AS tube_ordinal, invalid ?? false AS tube_invalid, \
             anc, dbnum, model_sesno, input_sha256, input_version, aabb_d AS aabb_d, world_trans_d AS world_trans_d",
            "aabb_d != NONE AND world_trans_d != NONE AND model_sesno != NONE",
        ),
    };
    let object = match table {
        // 不要 `$this`：里面带着记录 id 这个 Thing，serde_json 解不了。
        Table::Inst => {
            "record_id: record_id, source: source, anc: anc, model_sesno: model_sesno, input_sha256: input_sha256, input_version: input_version, \
             noun: noun, dbnum: dbnum, booled: booled, booled_id: booled_id, \
             aabb_d: aabb_d, world_trans_d: world_trans_d, insts_flat: insts_flat"
        }
        Table::Tube => {
            "source: source, mesh_id: mesh_id, tube_from: tube_from, \
             tube_to: tube_to, tube_ordinal: tube_ordinal, tube_invalid: tube_invalid, \
             anc: anc, dbnum: dbnum, model_sesno: model_sesno, input_sha256: input_sha256, input_version: input_version, aabb_d: aabb_d, \
             world_trans_d: world_trans_d"
        }
    };
    let name = table.name();
    let by_anc = format!(
        "SELECT {projection} FROM {name} WHERE anc CONTAINS {packed}{cursor} AND {geometry}"
    );
    let by_owner = format!("SELECT {projection} FROM {name} WHERE in = {owner}{cursor} AND {geometry}");
    format!(
        "SELECT record_order AS rid, {{ {object} }} AS row \
         FROM array::union(({by_anc} LIMIT {PAGE_ROWS}), ({by_owner} LIMIT {PAGE_ROWS})) \
         ORDER BY rid LIMIT {PAGE_ROWS}"
    )
}

fn decode_inst(row: &Value) -> anyhow::Result<(ProjectedGeometry, Option<String>)> {
    let record_id = field_id(row, "record_id")?;
    let source = parse_refno(&field_id(row, "source")?)?;
    let noun = field_string(row, "noun").unwrap_or_default();
    let dbnum = field_u32(row, "dbnum")?;
    let source_sesno = field_u32(row, "model_sesno")?;
    let ancestors = field_anc(row)?;
    let world_bounds = field_bounds(row, "aabb_d")?;
    let world_transform = field_matrix(row, "world_trans_d")?;
    let booled = row.get("booled").and_then(Value::as_bool).unwrap_or(false);
    let booled_id = row
        .get("booled_id")
        .and_then(Value::as_str)
        .map(bare_id)
        .filter(|id| !id.is_empty() && id != "NONE");
    let insts = row
        .get("insts_flat")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let flat_hash = insts.first().and_then(|inst| {
        inst.get("geo_hash")
            .and_then(Value::as_str)
            .map(bare_id)
            .filter(|id| !id.is_empty())
    });
    let (shape, mesh_id, bounds_mesh) = if booled || booled_id.is_some() {
        let mesh_id = booled_id.or(flat_hash).context("baked row has no mesh id")?;
        (ProjectedShape::Baked, mesh_id, None)
    } else {
        let mesh_id = flat_hash.context("canonical row has no mesh id")?;
        let local = insts
            .first()
            .and_then(|inst| inst.get("transform"))
            .map(matrix_from_value).transpose()?.unwrap_or(DMat4::IDENTITY);
        (
            ProjectedShape::Canonical {
                // 库上不存图元键。刚体前移与 `/model/records` 只用本地变换和网格文件；
                key: PrimitiveMeshKey::CylinderV3 { segments: 32 },
                local_transform: local,
                local_bounds: [[0.0; 3], [0.0; 3]],
            },
            mesh_id.clone(),
            Some(mesh_id.clone()),
        )
    };
    Ok((
        ProjectedGeometry {
            record_id,
            geometry_id: GeometryId::Element { refno: source.to_string(), },
            source_refno: source,
            dbnum,
            source_sesno,
            noun,
            mesh_id,
            world_transform,
            world_bounds,
            ancestors,
            shape,
            tube: None,
        },
        bounds_mesh,
    ))
}

fn decode_tube(row: &Value) -> anyhow::Result<ProjectedGeometry> {
    let source = parse_refno(&field_id(row, "source")?)?;
    let from = parse_refno(&field_id(row, "tube_from")?)?;
    let to = parse_refno(&field_id(row, "tube_to")?)?;
    let route_ordinal = row.get("tube_ordinal").and_then(json_u32).unwrap_or(0);
    let invalid = row.get("tube_invalid").and_then(Value::as_bool).unwrap_or(false);
    let geometry_id = GeometryId::ImpliedTube {
        container_refno: source.to_string(),
        route_ordinal,
        from_refno: from.to_string(),
        to_refno: to.to_string(),
    };
    let record_id = geometry_record_id(&geometry_id, source);
    let mesh_id = field_id(row, "mesh_id")?;
    Ok(ProjectedGeometry {
        record_id,
        geometry_id,
        source_refno: source,
        dbnum: field_u32(row, "dbnum")?,
        source_sesno: field_u32(row, "model_sesno")?,
        noun: "TUBI".into(),
        mesh_id,
        world_transform: field_matrix(row, "world_trans_d")?,
        world_bounds: field_bounds(row, "aabb_d")?,
        ancestors: field_anc(row)?,
        shape: ProjectedShape::Baked,
        tube: Some(ProjectedTube { route_ordinal, from, to, invalid, }),
    })
}

async fn local_bounds_of(db: &Surreal<Any>, mesh_ids: &[String]) -> anyhow::Result<HashMap<String, [[f32; 3]; 2]>> {
    let mut out = HashMap::new();
    let mut unique = Vec::new();
    for mesh_id in mesh_ids {
        if safe_id(mesh_id) && !unique.iter().any(|seen: &String| seen == mesh_id) {
            unique.push(mesh_id.clone());
        }
    }
    for chunk in unique.chunks(32) {
        let mut sql = String::new();
        for mesh_id in chunk {
            sql.push_str(&format!(
                "SELECT <string>record::id(id) AS mesh_id, d AS bounds FROM ONLY type::thing('aabb', '{mesh_id}');\n"
            ));
        }
        let mut response = db.query(&sql).await?.check()?;
        for index in 0..chunk.len() {
            let row: Option<Value> = response.take(index)?;
            let Some(row) = row else { continue };
            let Some(mesh_id) = row.get("mesh_id").and_then(Value::as_str).map(bare_id) else {
                continue;
            };
            if let Some(bounds) = row.get("bounds").and_then(bounds_from_value) {
                out.insert(mesh_id, bounds);
            }
        }
    }
    Ok(out)
}

fn field_id(row: &Value, key: &str) -> anyhow::Result<String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(bare_id)
        .filter(|id| !id.is_empty() && id != "NONE")
        .with_context(|| format!("row is missing {key}"))
}

fn field_string(row: &Value, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(|text| text.to_string())
}

fn field_u32(row: &Value, key: &str) -> anyhow::Result<u32> {
    row.get(key)
        .and_then(json_u32)
        .with_context(|| format!("row is missing {key}"))
}

fn field_anc(row: &Value) -> anyhow::Result<Vec<i64>> {
    let Some(values) = row.get("anc").and_then(Value::as_array) else {
        anyhow::bail!("row is missing anc");
    };
    values
        .iter()
        .map(|value| {
            value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
                .context("anc entry is not an integer")
        })
        .collect()
}

fn field_bounds(row: &Value, key: &str) -> anyhow::Result<[[f32; 3]; 2]> {
    row.get(key)
        .and_then(bounds_from_value)
        .with_context(|| format!("row is missing {key}"))
}

fn field_matrix(row: &Value, key: &str) -> anyhow::Result<DMat4> {
    row.get(key)
        .map(matrix_from_value)
        .transpose()?
        .with_context(|| format!("row is missing {key}"))
}

fn bounds_from_value(value: &Value) -> Option<[[f32; 3]; 2]> {
    let mins = vec3(value.get("mins")?)?;
    let maxs = vec3(value.get("maxs")?)?;
    Some([mins, maxs])
}

fn vec3(value: &Value) -> Option<[f32; 3]> {
    let values = value.as_array()?;
    if values.len() < 3 {
        return None;
    }
    Some([values[0].as_f64()? as f32, values[1].as_f64()? as f32, values[2].as_f64()? as f32,])
}

fn matrix_from_value(value: &Value) -> anyhow::Result<DMat4> {
    let translation = vec3(value.get("translation").context("transform has no translation")?)
        .context("transform translation")?;
    let rotation = value.get("rotation").and_then(Value::as_array).context("transform has no rotation")?;
    anyhow::ensure!(rotation.len() >= 4, "transform rotation is short");
    let scale = value.get("scale").and_then(vec3).unwrap_or([1.0, 1.0, 1.0]);
    let scale = if scale == [0.0, 0.0, 0.0] {
        [1.0, 1.0, 1.0]
    } else {
        scale
    };
    let quat = |index: usize| rotation[index].as_f64().unwrap_or(0.0);
    let mut rotation = DQuat::from_xyzw(quat(0), quat(1), quat(2), quat(3));
    if rotation.length_squared() == 0.0 {
        rotation = DQuat::IDENTITY;
    } else {
        rotation = rotation.normalize();
    }
    Ok(DMat4::from_scale_rotation_translation(
        DVec3::new(scale[0] as f64, scale[1] as f64, scale[2] as f64),
        rotation,
        DVec3::new(translation[0] as f64, translation[1] as f64, translation[2] as f64),
    ))
}

fn json_u32(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| value.as_i64().and_then(|n| u32::try_from(n).ok()))
        .or_else(|| value.as_f64().and_then(|n| {
            (n >= 0.0 && n <= u32::MAX as f64).then_some(n as u32)
        }))
}

fn bare_id(raw: &str) -> String {
    let text = raw.trim().trim_matches(|ch| ch == '⟨' || ch == '⟩' || ch == '"');
    text.rsplit([':', '⟨'])
        .next()
        .unwrap_or(text)
        .trim_matches(|ch| ch == '⟨' || ch == '⟩')
        .to_string()
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn public_db_error(error: &anyhow::Error) -> String {
    let raw = format!("{error:#}");
    let lower = raw.to_ascii_lowercase();
    if lower.contains("://")
        || lower.contains("token")
        || lower.contains("password")
        || lower.contains("secret")
    {
        return "durable read failed".to_string();
    }
    let line = raw.lines().next().unwrap_or("durable read failed");
    if line.len() > 180 {
        format!("{}…", &line[..180])
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use e3d_model::elmodl::GeometryId;
    use glam::DMat4;
    use std::path::PathBuf;

    fn root() -> RefNo { RefNo::new(24384, 10) }

    fn record(mesh: &str, sesno: u32) -> ProjectedGeometry {
        let source = RefNo::new(24384, 11);
        ProjectedGeometry {
            record_id: "24384_11".into(),
            geometry_id: GeometryId::Element { refno: source.to_string(), },
            source_refno: source,
            dbnum: 8000,
            source_sesno: sesno,
            noun: "EQUI".into(),
            mesh_id: mesh.into(),
            world_transform: DMat4::from_translation(DVec3::new(1.0, 2.0, 3.0)),
            world_bounds: [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
            ancestors: vec![packed_refno(source), packed_refno(root())],
            shape: ProjectedShape::Baked,
            tube: None,
        }
    }

    fn image(records: Vec<ProjectedGeometry>, sesno: u32, count: usize, epoch: u64) -> DurableRootImage {
        DurableRootImage {
            receipt: RootReceipt {
                source_sesno: sesno,
                model_target: None,
                manifest_hash: "test".into(),
                geometry_count: count,
                published_line_count: 0,
                published_via: HYDRATED_VIA.into(),
                room: None,
            },
            records,
            observed_epoch: epoch,
        }
    }

    fn mesh_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "durable-hydrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn durable_hydrate_is_off_for_memory_and_read_through() {
        assert!(!enabled_for(false, false));
        assert!(!enabled_for(false, true));
        assert!(!enabled_for(true, true));
        assert!(enabled_for(true, false));
    }

    #[test]
    fn an_unarmed_executor_keeps_the_projection_incomplete_reason() {
        let store = ModelMemoryStore::default();
        let dir = mesh_dir();
        let mut hydrate = HydratedBatch::unarmed();
        hydrate.install_into(
            &store,
            &dir,
            &[RepublishRoot { root: root(), baseline_sesno: 41, target_sesno: 42, }],
        );
        assert_eq!(hydrate.incomplete_reason(root()), "projection incomplete");
        assert!(store.receipt(crate::model::memory_store::ProjectionScope::Current, root()).is_none());
    }

    #[test]
    fn a_failed_read_and_a_receipt_mismatch_are_distinct_fallbacks() {
        let store = ModelMemoryStore::default();
        let dir = mesh_dir();
        let spec = RepublishRoot { root: root(), baseline_sesno: 41, target_sesno: 42, };
        let mut hydrate = HydratedBatch::armed(HashMap::from([(root(), Err("durable hydrate failed: boom".into()))]));
        hydrate.install_into(&store, &dir, &[spec]);
        assert_eq!(hydrate.incomplete_reason(root()), "durable hydrate failed: boom");
        let mismatched = image(vec![record("mesh_a", 50)], 50, 1, 0);
        let reason = rejection(&mismatched, root(), &dir, 41, 42).unwrap();
        assert!(reason.starts_with("durable receipt mismatch:"), "{reason}");
        assert!(reason.contains("sesno 50"));
        assert!(reason.contains("baseline 41"));
        let unproven_replay = image(vec![record("mesh_a", 42)], 42, 1, 0);
        let mut batch = HydratedBatch::armed(HashMap::from([(root(), Ok(unproven_replay))]));
        batch.install_into(&store, &dir, &[spec]);
        assert!(batch.incomplete_reason(root()).contains("no model target"));
        assert!(store.receipt(crate::model::memory_store::ProjectionScope::Current, root()).is_none());
        let counted = image(vec![record("mesh_a", 41)], 41, 9, 0);
        let reason = rejection(&counted, root(), &dir, 41, 42).unwrap();
        assert!(reason.contains("durable receipt mismatch:") && reason.contains("expects 9"), "{reason}");
    }

    #[test]
    fn a_valid_image_installs_and_a_missing_mesh_or_stale_epoch_does_not() {
        let store = ModelMemoryStore::default();
        let dir = mesh_dir();
        std::fs::write(dir.join("mesh_a.mesh"), b"mesh").unwrap();
        let good = image(vec![record("mesh_a", 41)], 41, 1, 0);
        assert!(rejection(&good, root(), &dir, 41, 42).is_none());
        let mut hydrate = HydratedBatch::armed(HashMap::from([(root(), Ok(good))]));
        hydrate.install_into(
            &store,
            &dir,
            &[RepublishRoot { root: root(), baseline_sesno: 41, target_sesno: 42, }],
        );
        assert!(
            store.root_projection_complete(crate::model::memory_store::ProjectionScope::Current, root(), &dir),
            "installed root must satisfy the cheap-path precondition"
        );
        let store = ModelMemoryStore::default();
        let missing = image(vec![record("mesh_missing", 41)], 41, 1, 0);
        let reason = rejection(&missing, root(), &dir, 41, 42).unwrap();
        assert!(reason.contains("durable hydrate failed:") && reason.contains("mesh mesh_missing missing"), "{reason}");
        let stale = image(vec![record("mesh_a", 41)], 41, 1, 9);
        let mut stale_hydrate = HydratedBatch::armed(HashMap::from([(root(), Ok(stale))]));
        stale_hydrate.install_into(
            &store,
            &dir,
            &[RepublishRoot { root: root(), baseline_sesno: 41, target_sesno: 42, }],
        );
        let reason = stale_hydrate.incomplete_reason(root());
        assert!(reason.contains("durable hydrate failed:") && reason.contains("projection epoch"), "{reason}");
        assert!(store.receipt(crate::model::memory_store::ProjectionScope::Current, root()).is_none());
    }

    #[test]
    fn multiple_roots_in_same_dbnum_install_together_without_self_invalidating_epoch() {
        let store = ModelMemoryStore::default();
        let dir = mesh_dir();
        std::fs::write(dir.join("mesh_a.mesh"), b"mesh").unwrap();
        let outer = RefNo::new(24384, 100);
        let inner = RefNo::new(24384, 101);
        let peer = RefNo::new(24384, 102);
        let outer_only = ProjectedGeometry {
            record_id: "24384_200".into(),
            geometry_id: GeometryId::Element { refno: "24384/200".into(), },
            source_refno: RefNo::new(24384, 200),
            ancestors: vec![packed_refno(RefNo::new(24384, 200)), packed_refno(outer)],
            ..record("mesh_a", 1923)
        };
        let shared_pane = ProjectedGeometry {
            record_id: "24384_201".into(),
            geometry_id: GeometryId::Element { refno: "24384/201".into(), },
            source_refno: RefNo::new(24384, 201),
            ancestors: vec![packed_refno(RefNo::new(24384, 201)), packed_refno(inner), packed_refno(outer),],
            ..record("mesh_a", 1923)
        };
        let peer_box = ProjectedGeometry {
            record_id: "24384_202".into(),
            geometry_id: GeometryId::Element { refno: "24384/202".into(), },
            source_refno: RefNo::new(24384, 202),
            ancestors: vec![packed_refno(RefNo::new(24384, 202)), packed_refno(peer)],
            ..record("mesh_a", 1923)
        };
        let observed = store.commit_epoch(8000);
        let images = HashMap::from([
            (outer, Ok(image(vec![outer_only, shared_pane.clone()], 1923, 2, observed))),
            (inner, Ok(image(vec![shared_pane], 1923, 1, observed))),
            (peer, Ok(image(vec![peer_box], 1923, 1, observed))),
        ]);
        let specs = [
            RepublishRoot { root: outer, baseline_sesno: 1923, target_sesno: 1925 },
            RepublishRoot { root: inner, baseline_sesno: 1923, target_sesno: 1925 },
            RepublishRoot { root: peer, baseline_sesno: 1923, target_sesno: 1925 },
        ];
        let mut hydrate = HydratedBatch::armed(images);
        hydrate.install_into(&store, &dir, &specs);
        for r in [outer, inner, peer] {
            assert!(
                store.root_projection_complete(crate::model::memory_store::ProjectionScope::Current, r, &dir),
                "同库批量装回的根 {r} 必须全部装进内存投影，不能被前一根自己的装入抬纪元挡掉"
            );
        }
    }

    #[test]
    fn concurrent_commit_still_rejects_stale_batch_images() {
        let store = ModelMemoryStore::default();
        let dir = mesh_dir();
        std::fs::write(dir.join("mesh_a.mesh"), b"mesh").unwrap();
        let root_a = RefNo::new(24384, 300);
        let root_b = RefNo::new(24384, 301);
        let rec_a = ProjectedGeometry {
            record_id: "24384_310".into(),
            geometry_id: GeometryId::Element { refno: "24384/310".into() },
            source_refno: RefNo::new(24384, 310),
            ancestors: vec![packed_refno(RefNo::new(24384, 310)), packed_refno(root_a)],
            ..record("mesh_a", 41)
        };
        let rec_b = ProjectedGeometry {
            record_id: "24384_311".into(),
            geometry_id: GeometryId::Element { refno: "24384/311".into() },
            source_refno: RefNo::new(24384, 311),
            ancestors: vec![packed_refno(RefNo::new(24384, 311)), packed_refno(root_b)],
            ..record("mesh_a", 41)
        };
        let stale_epoch = store.commit_epoch(8000);
        let external = ProjectedGeometry {
            record_id: "24384_399".into(),
            geometry_id: GeometryId::Element { refno: "24384/399".into() },
            source_refno: RefNo::new(24384, 399),
            ancestors: vec![packed_refno(RefNo::new(24384, 399))],
            ..record("mesh_a", 42)
        };
        store.commit(
            crate::model::memory_store::ProjectionScope::Current,
            vec![crate::model::memory_store::ProjectionCommit { upserts: vec![external],..Default::default() }],
        );
        let fresh_epoch = store.commit_epoch(8000);
        assert_ne!(stale_epoch, fresh_epoch);
        let mut hydrate = HydratedBatch::armed(HashMap::from([
            (root_a, Ok(image(vec![rec_a], 41, 1, stale_epoch))),
            (root_b, Ok(image(vec![rec_b], 41, 1, fresh_epoch))),
        ]));
        hydrate.install_into(
            &store,
            &dir,
            &[
                RepublishRoot { root: root_a, baseline_sesno: 41, target_sesno: 42 },
                RepublishRoot { root: root_b, baseline_sesno: 41, target_sesno: 42 },
            ],
        );
        assert!(hydrate.incomplete_reason(root_a).contains("projection epoch"), "外部真实提交之前读出的陈旧镜像仍必须被拒绝");
        assert!(
            store.root_projection_complete(crate::model::memory_store::ProjectionScope::Current, root_b, &dir),
            "外部提交之后读出的新镜像照常装入"
        );
    }

    #[test]
    fn endpoint_text_is_not_copied_into_a_fallback_reason() {
        let error = anyhow::anyhow!("connect ws://10.1.2.3:8000/rpc failed");
        assert_eq!(public_db_error(&error), "durable read failed");
        let plain = anyhow::anyhow!("query timed out");
        assert_eq!(public_db_error(&plain), "query timed out");
    }

    #[tokio::test]
    async fn durable_rows_round_trip_into_a_projection_image() {
        use crate::model::types::transform_value;
        use crate::model::db_adapter::{render_records, WriteMode};
        let db = surrealdb::engine::any::connect("mem://")
            .await.expect("mem");
        db.use_ns("hydrate").use_db("hydrate").await.expect("ns");
        let root = RefNo::new(24384, 100);
        let baked_source = RefNo::new(24384, 101);
        let canonical_source = RefNo::new(24384, 102);
        let baked = ProjectedGeometry {
            record_id: "24384_101".into(),
            geometry_id: GeometryId::Element { refno: baked_source.to_string(), },
            source_refno: baked_source,
            dbnum: 8000,
            source_sesno: 40,
            noun: "EQUI".into(),
            mesh_id: "e3d_baked_v2_abc".into(),
            world_transform: DMat4::from_translation(DVec3::new(10.0, 20.0, 30.0)),
            world_bounds: [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
            ancestors: vec![packed_refno(baked_source), packed_refno(root)],
            shape: ProjectedShape::Baked,
            tube: None,
        };
        let canonical = ProjectedGeometry {
            record_id: "24384_102".into(),
            geometry_id: GeometryId::Element { refno: canonical_source.to_string(), },
            source_refno: canonical_source,
            dbnum: 8000,
            source_sesno: 42,
            noun: "BOX".into(),
            mesh_id: "123456789".into(),
            world_transform: DMat4::IDENTITY,
            world_bounds: [[0.0, 0.0, 0.0], [2.0, 2.0, 2.0]],
            ancestors: vec![packed_refno(canonical_source), packed_refno(root)],
            shape: ProjectedShape::Canonical {
                key: PrimitiveMeshKey::CylinderV3 { segments: 16 },
                local_transform: DMat4::from_translation(DVec3::new(5.0, 0.0, 0.0)),
                local_bounds: [[-1.0, -2.0, 0.0], [1.0, 2.0, 3.0]],
            },
            tube: None,
        };
        let sql = render_records(&[baked.clone(), canonical.clone()], WriteMode::Initial).expect("render");
        db.query(&sql).await.expect("write").check().expect("write ok");
        let loaded = load_root(&db, root, 0).await.expect("load");
        assert_eq!(loaded.receipt.source_sesno, 42);
        assert_eq!(loaded.receipt.geometry_count, 2);
        assert_eq!(loaded.receipt.published_line_count, 0);
        assert_eq!(loaded.receipt.published_via, HYDRATED_VIA);
        assert!(loaded.receipt.model_target.is_none());
        let mut by_id = loaded
            .records
            .into_iter()
            .map(|record| (record.record_id.clone(), record))
            .collect::<BTreeMap<_, _>>();
        let baked_back = by_id.remove("24384_101").expect("baked");
        assert_eq!(baked_back.noun, "EQUI");
        assert_eq!(baked_back.mesh_id, baked.mesh_id);
        assert_eq!(baked_back.source_sesno, 40);
        assert_eq!(baked_back.world_bounds, baked.world_bounds);
        assert_eq!(baked_back.ancestors, baked.ancestors);
        assert!(matches!(baked_back.shape, ProjectedShape::Baked));
        assert_eq!(transform_value(baked_back.world_transform), transform_value(baked.world_transform));
        let canonical_back = by_id.remove("24384_102").expect("canonical");
        assert_eq!(canonical_back.noun, "BOX");
        assert_eq!(canonical_back.mesh_id, "123456789");
        assert_eq!(canonical_back.source_sesno, 42);
        match canonical_back.shape {
            ProjectedShape::Canonical {
                local_transform,
                local_bounds,
                ..
            } => {
                assert_eq!(
                    transform_value(local_transform),
                    transform_value(DMat4::from_translation(DVec3::new(5.0, 0.0, 0.0)))
                );
                assert_eq!(local_bounds, [[-1.0, -2.0, 0.0], [1.0, 2.0, 3.0]]);
            }
            ProjectedShape::Baked => panic!("canonical row came back baked"),
        }

        let line = crate::model::memory_store::ProjectedLine {
            record_id: "mark_24384_100".into(),
            root,
            source_refno: root,
            dbnum: 8000,
            source_sesno: 42,
            noun: "AIDLIN".into(),
            name: None,
            kind: crate::model::mesh_store::LineKind::DraftingAid,
            line_id: "line_durable_fixture".into(),
            segment_offset: 0,
            segment_count: 1,
            world_bounds: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0]],
            ancestors: vec![packed_refno(root)],
        };
        let line_sql = crate::model::line_rows::render_rows(root, 42, &[line]);
        db.query(&line_sql).await.expect("write model_line").check().expect("write model_line ok");
        let loaded_with_line = load_root(&db, root, 0).await.expect("load with line");
        assert_eq!(loaded_with_line.receipt.published_line_count, 1);
    }
}
