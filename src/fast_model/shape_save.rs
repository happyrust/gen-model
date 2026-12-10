//! 模型实例保存的有界合批、不可变计划与统一 receiver。
//! 生产者的小尾批必须保持原样进入 [`FrozenShapeBatch`]；这里刻意不调用

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use aios_core::RefnoEnum;
use aios_core::geometry::{EleInstGeo, ShapeInstancesData};
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::pdms_types::*;
use aios_core::prim_geo::LCylinder;
use aios_core::types::*;
use bevy_transform::prelude::Transform;
use itertools::Itertools;

use crate::fast_model::pdms_inst::{ResolvedInstMeta, mark_insts_flat_dirty, resolve_inst_meta};
use crate::store_ops::relate_delete::delete_inst_relate_cascade;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SaveConflict {
    RecordContent {
        kind: &'static str,
        record_id: String,
    },
    NormalTubiOverlap {
        record_id: String,
    },
    NonFiniteTransform {
        kind: &'static str,
        record_id: String,
    },
    MissingTubiAabb {
        record_id: String,
    },
}

impl std::fmt::Display for SaveConflict {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RecordContent { kind, record_id } => {
                write!(formatter, "持久化记录 {record_id} 出现不同内容（{kind}）")
            }
            Self::NormalTubiOverlap { record_id } => write!(
                formatter,
                "同一个 inst_relate id 同时来自普通元素与隐含直管段: {record_id}"
            ),
            Self::NonFiniteTransform { kind, record_id } => {
                write!(formatter, "{kind} {record_id} 含 NaN transform")
            }
            Self::MissingTubiAabb { record_id } => {
                write!(formatter, "隐含直管段 {record_id} 缺少 AABB")
            }
        }
    }
}

impl std::error::Error for SaveConflict {}

pub(crate) const SOFT_INSTANCE_ROWS: usize = 300;
pub(crate) const SOFT_GEO_OCCURRENCES: usize = 1_200;
pub(crate) const HARD_INSTANCE_ROWS: usize = 1_000;
pub(crate) const HARD_GEO_OCCURRENCES: usize = 4_000;
pub(crate) const HARD_SOURCE_BATCHES: usize = 32;
pub(crate) const HARD_ESTIMATED_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const IDLE_FLUSH: Duration = Duration::from_millis(2);
pub(crate) const MAX_FLUSH_WAIT: Duration = Duration::from_millis(8);
pub(crate) const SQL_PACKET_ROWS: usize = 300;
pub(crate) const SQL_PACKET_BYTES: usize = 1024 * 1024;
pub(crate) const DIRECT_MAX_IN_FLIGHT: usize = 4;

static PRODUCER_BLOCKED_NANOS: AtomicU64 = AtomicU64::new(0);

/// 统一记录生产者在有界 channel 上的背压等待。
pub(crate) async fn send_shape_batch(
    sender: &flume::Sender<ShapeInstancesData>,
    batch: ShapeInstancesData,
) -> Result<(), flume::SendError<ShapeInstancesData>> {
    let started = Instant::now();
    let result = sender.send_async(batch).await;
    let nanos = started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
    PRODUCER_BLOCKED_NANOS.fetch_add(nanos, Ordering::Relaxed);
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SaveMode {
    TargetedReplace,
    FullBuild,
}

impl SaveMode {
    pub(crate) fn replaces_existing(self) -> bool {
        matches!(self, Self::TargetedReplace)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FlushReason {
    SoftLimit,
    HardLimit,
    NextBatchWouldOverflow,
    Idle,
    MaxWait,
    ChannelClosed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BatchMeasure {
    pub instance_rows: usize,
    pub geo_occurrences: usize,
    pub estimated_bytes: usize,
}

impl BatchMeasure {
    fn for_batch(batch: &ShapeInstancesData) -> anyhow::Result<Self> {
        let geo_occurrences = batch
            .inst_geos_map
            .values()
            .map(|data| data.insts.len())
            .sum();
        let relation_count = batch.neg_relate_map.values().map(Vec::len).sum::<usize>()
            + batch
                .ngmr_neg_relate_map
                .values()
                .map(Vec::len)
                .sum::<usize>();
        // serde 覆盖所有可持久字段；neg_relate 被上游标成 serde(skip)，按每个引用
        let estimated_bytes = serde_json::to_vec(batch)
            .map_err(|error| anyhow::anyhow!("估算 ShapeInstancesData 载荷失败: {error}"))?
            .len()
            .saturating_add(relation_count.saturating_mul(32));
        Ok(Self {
            instance_rows: batch.inst_cnt(),
            geo_occurrences,
            estimated_bytes,
        })
    }

    fn checked_add(self, other: Self) -> anyhow::Result<Self> {
        Ok(Self {
            instance_rows: self
                .instance_rows
                .checked_add(other.instance_rows)
                .ok_or_else(|| anyhow::anyhow!("实例行计数溢出"))?,
            geo_occurrences: self
                .geo_occurrences
                .checked_add(other.geo_occurrences)
                .ok_or_else(|| anyhow::anyhow!("几何 occurrence 计数溢出"))?,
            estimated_bytes: self
                .estimated_bytes
                .checked_add(other.estimated_bytes)
                .ok_or_else(|| anyhow::anyhow!("载荷估算计数溢出"))?,
        })
    }
}

/// 一次 flush 的冻结输入。保存原始批，不做有损 merge。
#[derive(Debug, Default)]
pub(crate) struct FrozenShapeBatch {
    batches: Vec<ShapeInstancesData>,
    measure: BatchMeasure,
}

impl FrozenShapeBatch {
    #[cfg(test)]
    pub(crate) fn from_batches_for_test(batches: Vec<ShapeInstancesData>) -> anyhow::Result<Self> {
        let mut frozen = Self::default();
        for batch in batches {
            let measure = BatchMeasure::for_batch(&batch)?;
            frozen.push_measured(batch, measure)?;
        }
        Ok(frozen)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    pub(crate) fn source_batch_count(&self) -> usize {
        self.batches.len()
    }

    pub(crate) fn instance_rows(&self) -> usize {
        self.measure.instance_rows
    }

    pub(crate) fn geo_occurrences(&self) -> usize {
        self.measure.geo_occurrences
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.measure.estimated_bytes
    }

    pub(crate) fn batches(&self) -> &[ShapeInstancesData] {
        &self.batches
    }

    fn would_exceed_hard(&self, next: BatchMeasure) -> bool {
        if self.is_empty() {
            return false;
        }
        let Ok(total) = self.measure.checked_add(next) else {
            return true;
        };
        total.instance_rows > HARD_INSTANCE_ROWS
            || total.geo_occurrences > HARD_GEO_OCCURRENCES
            || self.batches.len() + 1 > HARD_SOURCE_BATCHES
            || total.estimated_bytes > HARD_ESTIMATED_BYTES
    }

    fn push_measured(
        &mut self,
        batch: ShapeInstancesData,
        measure: BatchMeasure,
    ) -> anyhow::Result<()> {
        self.measure = self.measure.checked_add(measure)?;
        self.batches.push(batch);
        Ok(())
    }

    fn reached_soft(&self) -> bool {
        self.measure.instance_rows >= SOFT_INSTANCE_ROWS
            || self.measure.geo_occurrences >= SOFT_GEO_OCCURRENCES
    }

    fn reached_hard(&self) -> bool {
        self.measure.instance_rows >= HARD_INSTANCE_ROWS
            || self.measure.geo_occurrences >= HARD_GEO_OCCURRENCES
            || self.batches.len() >= HARD_SOURCE_BATCHES
            || self.measure.estimated_bytes >= HARD_ESTIMATED_BYTES
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SavePhase {
    SharedContent,
    Relations,
    InstanceRelations,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SqlPacket {
    pub phase: SavePhase,
    pub sql: String,
    pub row_count: usize,
    pub estimated_bytes: usize,
}

#[derive(Debug)]
pub(crate) struct SavePlan {
    pub(crate) mode: SaveMode,
    pub(crate) flush_reason: FlushReason,
    pub(crate) source_batch_count: usize,
    pub(crate) instance_rows: usize,
    pub(crate) geo_occurrences: usize,
    pub(crate) coalesce_wait: Duration,
    pub(crate) delete_refnos: Vec<RefnoEnum>,
    pub(crate) written_refnos: Vec<RefnoEnum>,
    pub(crate) packets: Vec<SqlPacket>,
    pub(crate) metadata_query_count: usize,
    pub(crate) conflict_count: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct SaveOutcome {
    pub written_refnos: Vec<RefnoEnum>,
    pub source_batch_count: usize,
    pub flush_reason: FlushReason,
    pub instance_rows: usize,
    pub geo_occurrences: usize,
    pub coalesce_wait: Duration,
    pub metadata_query_count: usize,
    pub sql_packet_count: usize,
    pub sql_bytes: usize,
    pub scoped_delete_count: usize,
    pub conflict_count: usize,
}

#[derive(Debug, Default)]
pub(crate) struct ShapeSaveRunOutcome {
    pub written_refnos: HashSet<RefnoEnum>,
    pub source_batch_count: usize,
    pub flush_count: usize,
    pub instance_rows: usize,
    pub geo_occurrences: usize,
    pub coalesce_wait: Duration,
    pub metadata_query_count: usize,
    pub sql_packet_count: usize,
    pub sql_bytes: usize,
    pub scoped_delete_count: usize,
    pub conflict_count: usize,
    pub producer_blocked: Duration,
}

impl ShapeSaveRunOutcome {
    fn record(&mut self, outcome: SaveOutcome) {
        self.written_refnos.extend(outcome.written_refnos);
        self.source_batch_count += outcome.source_batch_count;
        self.flush_count += 1;
        self.instance_rows += outcome.instance_rows;
        self.geo_occurrences += outcome.geo_occurrences;
        self.coalesce_wait += outcome.coalesce_wait;
        self.metadata_query_count += outcome.metadata_query_count;
        self.sql_packet_count += outcome.sql_packet_count;
        self.sql_bytes += outcome.sql_bytes;
        self.scoped_delete_count += outcome.scoped_delete_count;
        self.conflict_count += outcome.conflict_count;
    }
}

/// 渲染一批 `inst_relate` 行的**替换写入**：同一事务里先删同 id 的旧行，再整批插入。
/// 只发 `INSERT RELATION` 是不够的：本仓的 SurrealDB fork 撞已有 id 时**不报错、保留
/// 旧行**（ADR-010 D13 在 8009 上实测）。于是「这一行到底写没写进去」完全取决于前面
/// 那个级联删除集有没有覆盖到它，而那个集合是从**本次生成的产物**推出来的，天然漏掉
/// 为什么不用 `UPSERT`：本仓对边表一律 `RELATE` / `INSERT RELATION` 写、`DELETE` 删，
/// `UPSERT` 只用在普通表上（`pe` / `inst_info` / `aabb`），fork 对边表的 `UPSERT` 语义
/// 没有实证。真做成 `UPSERT ... MERGE` 还多一个好处——`aabb` 这类本函数不写的字段会留存
pub(crate) fn render_inst_relate_replace(rows: &[(String, String)]) -> String {
    let ids = rows.iter().map(|(id, _)| id.as_str()).join(", ");
    let values = rows.iter().map(|(_, json)| json.as_str()).join(",");
    format!(
        "BEGIN TRANSACTION;\n\
         DELETE {ids};\n\
         INSERT RELATION INTO inst_relate [{values}];\n\
         COMMIT TRANSACTION;"
    )
}

/// 用当前解析结果原子替换一个共享 CATA 身份的全部 `geo_relate`。
/// `inst_info` 会被同一 catalogue identity 的多个设计实例共享。定向重生成其中一个
/// 写入的关系。若随后只做 `INSERT RELATION`，旧、新关系会同时可见。7997 BEND
/// `24381/100848` 因 RTorus 轴缩放修复留下两条同源关系，正是这个失效模式。
fn render_geo_relate_replace(inst_info_id: &str, rows: &BTreeMap<String, String>) -> String {
    let values = rows.values().join(",");
    format!(
        "BEGIN TRANSACTION;\n\
         DELETE inst_info:⟨{inst_info_id}⟩->geo_relate;\n\
         INSERT RELATION INTO geo_relate [{values}];\n\
         COMMIT TRANSACTION;"
    )
}

/// 刷新确定性 `inst_geo` 的几何参数，同时保留已经生成的 mesh 派生字段。
/// `geo_hash` 相同意味着记录 id 相同——而**不同的 `PdmsGeoParam` 变体可以合法地
/// 走对象深合并：`UPSERT … MERGE { param: … }`（第一版 `INSERT IGNORE` 的替换写法）
/// 会把先后两个变体并成 `{ PrimLCylinder: …, PrimSCylinder: … }` 双键对象，enum
/// 全灭）。`UPSERT … SET param = …` 整值覆盖：行缺失时补齐、半成品被修复、已
pub(crate) fn render_inst_geo_upsert(
    geo_hash: u64,
    unit_param_json: &str,
    reset_bad: bool,
) -> String {
    let mut sql = format!("UPSERT inst_geo:⟨{geo_hash}⟩ SET param = {unit_param_json};");
    if reset_bad {
        sql.push_str(&format!("\nUPDATE inst_geo:⟨{geo_hash}⟩ SET bad = false;"));
    }
    sql
}

#[cfg(test)]
async fn finish_db_writes(
    mut tasks: futures::stream::FuturesUnordered<tokio::task::JoinHandle<anyhow::Result<()>>>,
) -> anyhow::Result<()> {
    use futures::StreamExt;

    let mut first_error = None;
    while let Some(result) = tasks.next().await {
        let error = match result {
            Ok(Ok(())) => continue,
            Ok(Err(error)) => error,
            Err(error) => anyhow::anyhow!("instance write task failed: {error}"),
        };
        if first_error.is_none() {
            first_error = Some(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn insert_unique_record(
    records: &mut BTreeMap<String, String>,
    kind: &'static str,
    record_id: String,
    rendered: String,
) -> anyhow::Result<()> {
    match records.get(&record_id) {
        Some(existing) if existing == &rendered => Ok(()),
        Some(_) => Err(SaveConflict::RecordContent { kind, record_id }.into()),
        None => {
            records.insert(record_id, rendered);
            Ok(())
        }
    }
}

fn push_array_packets(
    packets: &mut Vec<SqlPacket>,
    phase: SavePhase,
    prefix: &str,
    suffix: &str,
    rows: &BTreeMap<String, String>,
) {
    let mut current: Vec<String> = Vec::new();
    let mut current_bytes = prefix.len() + suffix.len();
    let flush =
        |current: &mut Vec<String>, current_bytes: &mut usize, packets: &mut Vec<SqlPacket>| {
            if current.is_empty() {
                return;
            }
            let sql = format!("{prefix}{}{suffix}", current.join(","));
            packets.push(SqlPacket {
                phase,
                row_count: current.len(),
                estimated_bytes: sql.len(),
                sql,
            });
            current.clear();
            *current_bytes = prefix.len() + suffix.len();
        };

    for row in rows.values() {
        let next_bytes = row.len() + usize::from(!current.is_empty());
        if !current.is_empty()
            && (current.len() >= SQL_PACKET_ROWS
                || current_bytes.saturating_add(next_bytes) > SQL_PACKET_BYTES)
        {
            flush(&mut current, &mut current_bytes, packets);
        }
        current_bytes = current_bytes.saturating_add(next_bytes);
        current.push(row.clone());
    }
    flush(&mut current, &mut current_bytes, packets);
}

fn push_statement_packets(
    packets: &mut Vec<SqlPacket>,
    phase: SavePhase,
    statements: &BTreeMap<String, String>,
) {
    let mut current: Vec<String> = Vec::new();
    let mut current_bytes = 0usize;
    let flush =
        |current: &mut Vec<String>, current_bytes: &mut usize, packets: &mut Vec<SqlPacket>| {
            if current.is_empty() {
                return;
            }
            let sql = current.join("\n");
            packets.push(SqlPacket {
                phase,
                row_count: current.len(),
                estimated_bytes: sql.len(),
                sql,
            });
            current.clear();
            *current_bytes = 0;
        };

    for statement in statements.values() {
        let next_bytes = statement.len() + usize::from(!current.is_empty());
        if !current.is_empty()
            && (current.len() >= SQL_PACKET_ROWS
                || current_bytes.saturating_add(next_bytes) > SQL_PACKET_BYTES)
        {
            flush(&mut current, &mut current_bytes, packets);
        }
        current_bytes = current_bytes.saturating_add(next_bytes);
        current.push(statement.clone());
    }
    flush(&mut current, &mut current_bytes, packets);
}

fn push_inst_relate_packets(packets: &mut Vec<SqlPacket>, rows: &BTreeMap<String, String>) {
    let entries = rows
        .iter()
        .map(|(id, json)| (id.clone(), json.clone()))
        .collect::<Vec<_>>();
    let mut start = 0usize;
    while start < entries.len() {
        let mut end = start;
        let mut best_sql = String::new();
        while end < entries.len() && end - start < SQL_PACKET_ROWS {
            let candidate = render_inst_relate_replace(&entries[start..=end]);
            if end > start && candidate.len() > SQL_PACKET_BYTES {
                break;
            }
            best_sql = candidate;
            end += 1;
        }
        if end == start {
            end += 1;
            best_sql = render_inst_relate_replace(&entries[start..end]);
        }
        packets.push(SqlPacket {
            phase: SavePhase::InstanceRelations,
            row_count: end - start,
            estimated_bytes: best_sql.len(),
            sql: best_sql,
        });
        start = end;
    }
}

/// 隐含直管段共用的那一行单位圆柱（`inst_geo:⟨2⟩` = `TUBI_GEO_HASH`）落库时带的段数。
/// **这是 T041 之后唯一一处不按真实半径算的段数，是笔具名的债。** 五类复用曲面原语
/// `resource/surreal/gy_common.surql` 按 `inst_geo:⟨2⟩` 汇总管长），口径只在实例变换
/// 取值就是 T041 之前 `unit_mesh_identity::CYLINDER_SEGMENTS` 写死的 32：管段的渲染
/// 与此前逐位相同，**这个数不是「合理取值」，只是原状**（32 段只对 R=100 一个尺寸对）。
const TUBI_UNIT_SEGMENTS: i32 = 32;

fn canonical_unit_param_json(inst: &EleInstGeo) -> anyhow::Result<String> {
    let param = if inst.geo_hash == aios_core::prim_geo::basic::TUBI_GEO_HASH {
        PdmsGeoParam::PrimLCylinder(LCylinder::unit_with_segments(TUBI_UNIT_SEGMENTS))
    } else {
        inst.geo_param.convert_to_unit_param()
    };
    serde_json::to_string(&param).map_err(Into::into)
}

fn build_canonical_save_plan(
    frozen: &FrozenShapeBatch,
    mode: SaveMode,
    flush_reason: FlushReason,
    coalesce_wait: Duration,
    inst_meta: &HashMap<RefU64, ResolvedInstMeta>,
    metadata_query_count: usize,
) -> anyhow::Result<SavePlan> {
    let missing_meta = ResolvedInstMeta::default();
    let mut transforms = BTreeMap::new();
    let mut aabbs = BTreeMap::new();
    let mut vec3s = BTreeMap::new();
    let mut inst_geos = BTreeMap::new();
    let mut inst_infos = BTreeMap::new();
    let mut geo_relates = BTreeMap::new();
    let mut geo_relates_by_inst_info: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut neg_relates = BTreeMap::new();
    let mut ngmr_relates = BTreeMap::new();
    let mut normal_inst_relates = BTreeMap::new();
    let mut tubi_inst_relates = BTreeMap::new();
    let mut written_by_id: BTreeMap<String, RefnoEnum> = BTreeMap::new();
    let mut canonical_neg_sequences: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for batch in frozen.batches() {
        let mut geo_keys = batch.inst_geos_map.keys().collect::<Vec<_>>();
        geo_keys.sort();
        for key in geo_keys {
            let data = &batch.inst_geos_map[key];
            for inst in &data.insts {
                if inst.transform.is_nan() {
                    return Err(SaveConflict::NonFiniteTransform {
                        kind: "geo_relate",
                        record_id: format!("{}:{}", data.id(), inst.geo_hash),
                    }
                    .into());
                }
                let transform_json = serde_json::to_string(&inst.transform)?;
                let transform_hash = aios_core::gen_transform_hash(&inst.transform);
                insert_unique_record(
                    &mut transforms,
                    "transform",
                    format!("trans:⟨{transform_hash}⟩"),
                    format!("{{'id':trans:⟨{transform_hash}⟩, 'd':{transform_json}}}"),
                )?;

                let mut point_ids = Vec::new();
                for point in inst.geo_param.key_points() {
                    let point_hash = point.gen_hash();
                    let point_json = serde_json::to_string(&point)?;
                    let point_id = format!("vec3:⟨{point_hash}⟩");
                    insert_unique_record(
                        &mut vec3s,
                        "vec3",
                        point_id.clone(),
                        format!("{{'id':{point_id}, 'd':{point_json}}}"),
                    )?;
                    point_ids.push(point_id);
                }

                let cat_negs = if inst.cata_neg_refnos.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", cata_neg: [{}]",
                        inst.cata_neg_refnos.iter().map(|x| x.to_pe_key()).join(",")
                    )
                };
                let relate_body = format!(
                    r#"in: inst_info:⟨{0}⟩, out: inst_geo:⟨{1}⟩, trans: trans:⟨{2}⟩, geom_refno: pe:{3}, pts: [{4}], geo_type: '{5}', visible: {6} {7}"#,
                    data.id(),
                    inst.geo_hash,
                    transform_hash,
                    inst.refno,
                    point_ids.join(","),
                    inst.geo_type,
                    inst.visible,
                    cat_negs,
                );
                let relate_id = gen_bytes_hash::<_, 64>(&relate_body);
                let relation_id = format!("geo_relate:{relate_id}");
                let relation = format!("{{ {relate_body}, id: '{relate_id}' }}");
                insert_unique_record(
                    &mut geo_relates,
                    "geo_relate",
                    relation_id.clone(),
                    relation.clone(),
                )?;
                insert_unique_record(
                    geo_relates_by_inst_info.entry(data.id()).or_default(),
                    "geo_relate for shared CATA identity",
                    relation_id,
                    relation,
                )?;

                let unit_param = canonical_unit_param_json(inst)?;
                insert_unique_record(
                    &mut inst_geos,
                    "inst_geo",
                    format!("inst_geo:⟨{}⟩", inst.geo_hash),
                    render_inst_geo_upsert(inst.geo_hash, &unit_param, mode.replaces_existing()),
                )?;
            }
        }

        let mut normal_keys = batch.inst_info_map.keys().collect::<Vec<_>>();
        normal_keys.sort_by_key(|refno| refno.to_string());
        for refno in normal_keys {
            let info = &batch.inst_info_map[refno];
            if info.world_transform.is_nan() {
                return Err(SaveConflict::NonFiniteTransform {
                    kind: "inst_relate",
                    record_id: refno.to_inst_relate_key(),
                }
                .into());
            }
            let mut ignored_vec3_map = HashMap::new();
            let info_json = info.gen_sur_json(&mut ignored_vec3_map);
            insert_unique_record(
                &mut inst_infos,
                "inst_info",
                format!("inst_info:⟨{}⟩", info.id_str()),
                info_json,
            )?;

            let transform_json = serde_json::to_string(&info.world_transform)?;
            let transform_hash = aios_core::gen_transform_hash(&info.world_transform);
            insert_unique_record(
                &mut transforms,
                "transform",
                format!("trans:⟨{transform_hash}⟩"),
                format!("{{'id':trans:⟨{transform_hash}⟩, 'd':{transform_json}}}"),
            )?;
            let meta = inst_meta.get(&refno.refno()).unwrap_or(&missing_meta);
            let rendered = format!(
                "{{id: {0}, in: {1}, out: inst_info:⟨{2}⟩, world_trans: trans:⟨{3}⟩, world_trans_d: {9}, generic: '{4}', anc: {5}, dbnum: {6}, has_cata_neg: {7}, solid: {8}}}",
                refno.to_inst_relate_key(),
                refno.to_pe_key(),
                info.id_str(),
                transform_hash,
                info.generic_type,
                meta.anc_literal(),
                meta.dbnum_literal(),
                info.has_cata_neg,
                info.is_solid,
                transform_json,
            );
            let record_id = refno.to_inst_relate_key();
            insert_unique_record(
                &mut normal_inst_relates,
                "normal inst_relate",
                record_id.clone(),
                rendered,
            )?;
            written_by_id.entry(record_id).or_insert(*refno);
        }

        let mut tubi_keys = batch.inst_tubi_map.keys().collect::<Vec<_>>();
        tubi_keys.sort_by_key(|refno| refno.to_string());
        for refno in tubi_keys {
            let info = &batch.inst_tubi_map[refno];
            if info.world_transform.is_nan() {
                return Err(SaveConflict::NonFiniteTransform {
                    kind: "tubi inst_relate",
                    record_id: refno.to_inst_relate_key(),
                }
                .into());
            }
            let aabb = info.aabb.ok_or_else(|| SaveConflict::MissingTubiAabb {
                record_id: refno.to_inst_relate_key(),
            })?;
            let aabb_json = serde_json::to_string(&aabb)?;
            let aabb_hash = gen_bytes_hash::<_, 64>(&aabb);
            insert_unique_record(
                &mut aabbs,
                "aabb",
                format!("aabb:⟨{aabb_hash}⟩"),
                format!("{{'id':aabb:⟨{aabb_hash}⟩, 'd':{aabb_json}}}"),
            )?;
            let transform_json = serde_json::to_string(&info.world_transform)?;
            let transform_hash = aios_core::gen_transform_hash(&info.world_transform);
            insert_unique_record(
                &mut transforms,
                "transform",
                format!("trans:⟨{transform_hash}⟩"),
                format!("{{'id':trans:⟨{transform_hash}⟩, 'd':{transform_json}}}"),
            )?;
            let meta = inst_meta.get(&refno.refno()).unwrap_or(&missing_meta);
            let rendered = format!(
                "{{id: {0}, in: {1}, out: inst_info:⟨{2}⟩, world_trans: trans:⟨{3}⟩, world_trans_d: {10}, aabb: aabb:⟨{4}⟩, aabb_d: {11}, generic: '{5}', anc: {6}, dbnum: {7}, has_cata_neg: {8}, solid: {9}}}",
                refno.to_inst_relate_key(),
                refno.to_pe_key(),
                info.id_str(),
                transform_hash,
                aabb_hash,
                info.generic_type,
                meta.anc_literal(),
                meta.dbnum_literal(),
                info.has_cata_neg,
                info.is_solid,
                transform_json,
                aabb_json,
            );
            let record_id = refno.to_inst_relate_key();
            insert_unique_record(
                &mut tubi_inst_relates,
                "tubi inst_relate",
                record_id.clone(),
                rendered,
            )?;
            written_by_id.entry(record_id).or_insert(*refno);
        }

        let mut neg_keys = batch.neg_relate_map.keys().collect::<Vec<_>>();
        neg_keys.sort_by_key(|refno| refno.to_string());
        for owner in neg_keys {
            let sequence = batch.neg_relate_map[owner]
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            let owner_key = owner.to_string();
            match canonical_neg_sequences.get(&owner_key) {
                Some(existing) if existing != &sequence => {
                    return Err(SaveConflict::RecordContent {
                        kind: "neg relation sequence",
                        record_id: owner_key,
                    }
                    .into());
                }
                Some(_) => continue,
                None => {
                    canonical_neg_sequences.insert(owner_key, sequence);
                }
            }
            for (index, related) in batch.neg_relate_map[owner].iter().enumerate() {
                let record_id = format!("neg_relate:[{related},{index}]");
                insert_unique_record(
                    &mut neg_relates,
                    "neg_relate",
                    record_id,
                    format!(
                        "{{ in: {}, id: [{}, {index}], out: {} }}",
                        related.to_pe_key(),
                        related,
                        owner.to_pe_key()
                    ),
                )?;
            }
        }

        let mut ngmr_keys = batch.ngmr_neg_relate_map.keys().collect::<Vec<_>>();
        ngmr_keys.sort_by_key(|refno| refno.to_string());
        for owner in ngmr_keys {
            for (element, geometry) in &batch.ngmr_neg_relate_map[owner] {
                let element_key = element.to_pe_key();
                let owner_key = owner.to_pe_key();
                let geometry_key = geometry.to_pe_key();
                let record_id = format!("ngmr_relate:[{element_key},{owner_key},{geometry_key}]");
                insert_unique_record(
                    &mut ngmr_relates,
                    "ngmr_relate",
                    record_id,
                    format!(
                        "{{ in: {0}, id: [{0}, {1}, {2}], out: {1}, ngmr: {2}}}",
                        element_key, owner_key, geometry_key
                    ),
                )?;
            }
        }
    }

    if let Some(record_id) = normal_inst_relates
        .keys()
        .find(|record_id| tubi_inst_relates.contains_key(*record_id))
    {
        return Err(SaveConflict::NormalTubiOverlap {
            record_id: record_id.clone(),
        }
        .into());
    }

    let has_persistent_rows = !transforms.is_empty()
        || !aabbs.is_empty()
        || !vec3s.is_empty()
        || !inst_geos.is_empty()
        || !inst_infos.is_empty()
        || !geo_relates.is_empty()
        || !neg_relates.is_empty()
        || !ngmr_relates.is_empty()
        || !normal_inst_relates.is_empty()
        || !tubi_inst_relates.is_empty();
    if has_persistent_rows {
        let identity_json = serde_json::to_string(&Transform::IDENTITY)?;
        insert_unique_record(
            &mut transforms,
            "transform",
            "trans:⟨0⟩".into(),
            format!("{{'id':trans:⟨0⟩, 'd':{identity_json}}}"),
        )?;
    }

    let mut packets = Vec::new();
    push_array_packets(
        &mut packets,
        SavePhase::SharedContent,
        "INSERT IGNORE INTO trans [",
        "];",
        &transforms,
    );
    push_array_packets(
        &mut packets,
        SavePhase::SharedContent,
        "INSERT IGNORE INTO aabb [",
        "];",
        &aabbs,
    );
    push_array_packets(
        &mut packets,
        SavePhase::SharedContent,
        "INSERT IGNORE INTO vec3 [",
        "];",
        &vec3s,
    );
    push_statement_packets(&mut packets, SavePhase::SharedContent, &inst_geos);
    push_array_packets(
        &mut packets,
        SavePhase::SharedContent,
        "INSERT IGNORE INTO inst_info [",
        "];",
        &inst_infos,
    );
    if mode.replaces_existing() {
        let mut replacements = BTreeMap::new();
        for (inst_info_id, rows) in &geo_relates_by_inst_info {
            let sql = render_geo_relate_replace(inst_info_id, rows);
            anyhow::ensure!(
                sql.len() <= SQL_PACKET_BYTES,
                "shared CATA identity {inst_info_id} geo_relate replacement is {} bytes, exceeding the {} byte packet limit",
                sql.len(),
                SQL_PACKET_BYTES
            );
            replacements.insert(inst_info_id.clone(), sql);
        }
        push_statement_packets(&mut packets, SavePhase::Relations, &replacements);
    } else {
        push_array_packets(
            &mut packets,
            SavePhase::Relations,
            "INSERT RELATION INTO geo_relate [",
            "];",
            &geo_relates,
        );
    }
    push_array_packets(
        &mut packets,
        SavePhase::Relations,
        "INSERT RELATION INTO neg_relate [",
        "];",
        &neg_relates,
    );
    push_array_packets(
        &mut packets,
        SavePhase::Relations,
        "INSERT RELATION INTO ngmr_relate [",
        "];",
        &ngmr_relates,
    );
    push_inst_relate_packets(&mut packets, &normal_inst_relates);
    push_inst_relate_packets(&mut packets, &tubi_inst_relates);

    let written_refnos = written_by_id.values().copied().collect::<Vec<_>>();
    let delete_refnos = if mode.replaces_existing() {
        written_refnos.clone()
    } else {
        Vec::new()
    };
    Ok(SavePlan {
        mode,
        flush_reason,
        source_batch_count: frozen.source_batch_count(),
        instance_rows: frozen.instance_rows(),
        geo_occurrences: frozen.geo_occurrences(),
        coalesce_wait,
        delete_refnos,
        written_refnos,
        packets,
        metadata_query_count,
        conflict_count: 0,
    })
}

pub(crate) async fn build_save_plan(
    frozen: &FrozenShapeBatch,
    mode: SaveMode,
    flush_reason: FlushReason,
    coalesce_wait: Duration,
) -> anyhow::Result<SavePlan> {
    let mut refnos_by_id = BTreeMap::new();
    for batch in frozen.batches() {
        for refno in batch.inst_info_map.keys().chain(batch.inst_tubi_map.keys()) {
            refnos_by_id.entry(refno.to_string()).or_insert(*refno);
        }
    }
    let refnos = refnos_by_id.values().copied().collect::<Vec<_>>();
    let metadata_query_count = usize::from(!refnos.is_empty());
    let inst_meta = resolve_inst_meta(&refnos).await?;
    build_canonical_save_plan(
        frozen,
        mode,
        flush_reason,
        coalesce_wait,
        &inst_meta,
        metadata_query_count,
    )
}

async fn execute_packet(packet: &SqlPacket) -> anyhow::Result<()> {
    crate::surreal_retry::execute_model_write(&packet.sql, "save instance data").await
}

pub(crate) async fn execute_save_plan(plan: SavePlan) -> anyhow::Result<SaveOutcome> {
    if plan.mode.replaces_existing() && !plan.delete_refnos.is_empty() {
        delete_inst_relate_cascade(&plan.delete_refnos, SQL_PACKET_ROWS).await?;
    }

    // 阶段之间严格有序；只在同一阶段内部放最多四个 packet 并发。
    for phase in [
        SavePhase::SharedContent,
        SavePhase::Relations,
        SavePhase::InstanceRelations,
    ] {
        let phase_packets = plan
            .packets
            .iter()
            .filter(|packet| packet.phase == phase)
            .collect::<Vec<_>>();
        for packet_group in phase_packets.chunks(DIRECT_MAX_IN_FLIGHT) {
            let mut handles = Vec::with_capacity(packet_group.len());
            for packet in packet_group {
                let packet = (*packet).clone();
                handles.push(tokio::spawn(async move { execute_packet(&packet).await }));
            }
            let mut first_error = None;
            for handle in handles {
                let error = match handle.await {
                    Ok(Ok(())) => continue,
                    Ok(Err(error)) => error,
                    Err(error) => anyhow::anyhow!("instance write task failed: {error}"),
                };
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
            if let Some(error) = first_error {
                return Err(error);
            }
        }
    }

    if !plan.packets.is_empty() {
        mark_insts_flat_dirty();
    }
    Ok(SaveOutcome {
        written_refnos: plan.written_refnos,
        source_batch_count: plan.source_batch_count,
        flush_reason: plan.flush_reason,
        instance_rows: plan.instance_rows,
        geo_occurrences: plan.geo_occurrences,
        coalesce_wait: plan.coalesce_wait,
        metadata_query_count: plan.metadata_query_count,
        sql_packet_count: plan.packets.len(),
        sql_bytes: plan
            .packets
            .iter()
            .map(|packet| packet.estimated_bytes)
            .sum(),
        scoped_delete_count: plan.delete_refnos.len(),
        conflict_count: plan.conflict_count,
    })
}

async fn flush_batch(
    frozen: FrozenShapeBatch,
    mode: SaveMode,
    reason: FlushReason,
    coalesce_wait: Duration,
) -> anyhow::Result<SaveOutcome> {
    let plan = build_save_plan(&frozen, mode, reason, coalesce_wait).await?;
    execute_save_plan(plan).await
}

/// 定向与全量生成共用的唯一实例保存 consumer。
pub(crate) async fn run_shape_save_receiver(
    receiver: flume::Receiver<ShapeInstancesData>,
    mode: SaveMode,
) -> anyhow::Result<ShapeSaveRunOutcome> {
    let producer_blocked_at_start = PRODUCER_BLOCKED_NANOS.load(Ordering::Relaxed);
    let mut run = ShapeSaveRunOutcome::default();
    let mut pending = None;

    loop {
        let first = match pending.take() {
            Some(batch) => batch,
            None => match receiver.recv_async().await {
                Ok(batch) => batch,
                Err(_) => break,
            },
        };

        let first_at = Instant::now();
        let mut last_receive_at = first_at;
        let first_measure = BatchMeasure::for_batch(&first)?;
        let mut frozen = FrozenShapeBatch::default();
        frozen.push_measured(first, first_measure)?;
        let reason = loop {
            if frozen.reached_hard() {
                break FlushReason::HardLimit;
            }
            if frozen.reached_soft() {
                break FlushReason::SoftLimit;
            }

            let idle_left = IDLE_FLUSH.saturating_sub(last_receive_at.elapsed());
            let absolute_left = MAX_FLUSH_WAIT.saturating_sub(first_at.elapsed());
            let wait = idle_left.min(absolute_left);
            if wait.is_zero() {
                break if absolute_left.is_zero() {
                    FlushReason::MaxWait
                } else {
                    FlushReason::Idle
                };
            }

            match tokio::time::timeout(wait, receiver.recv_async()).await {
                Ok(Ok(next)) => {
                    let next_measure = BatchMeasure::for_batch(&next)?;
                    if frozen.would_exceed_hard(next_measure) {
                        pending = Some(next);
                        break FlushReason::NextBatchWouldOverflow;
                    }
                    frozen.push_measured(next, next_measure)?;
                    last_receive_at = Instant::now();
                }
                Ok(Err(_)) => break FlushReason::ChannelClosed,
                Err(_) => {
                    break if first_at.elapsed() >= MAX_FLUSH_WAIT {
                        FlushReason::MaxWait
                    } else {
                        FlushReason::Idle
                    };
                }
            }
        };

        let outcome = flush_batch(frozen, mode, reason, first_at.elapsed()).await?;
        let channel_closed = reason == FlushReason::ChannelClosed;
        run.record(outcome);
        if channel_closed && pending.is_none() {
            break;
        }
    }

    run.producer_blocked = Duration::from_nanos(
        PRODUCER_BLOCKED_NANOS
            .load(Ordering::Relaxed)
            .saturating_sub(producer_blocked_at_start),
    );
    println!(
        "shape_save_summary mode={mode:?} source_batches={} flushes={} instances={} geos={} coalesce_wait_ms={} metadata_queries={} sql_packets={} sql_bytes={} scoped_deletes={} conflicts={} producer_blocked_ms={}",
        run.source_batch_count,
        run.flush_count,
        run.instance_rows,
        run.geo_occurrences,
        run.coalesce_wait.as_millis(),
        run.metadata_query_count,
        run.sql_packet_count,
        run.sql_bytes,
        run.scoped_delete_count,
        run.conflict_count,
        run.producer_blocked.as_millis(),
    );

    Ok(run)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::geometry::{EleGeosInfo, EleInstGeosData, ShapeInstancesData};
    use aios_core::parsed_data::{CateProfileParam, SRectData};
    use aios_core::prim_geo::spine::{Line3D, SweepPath3D};
    use aios_core::prim_geo::{LSnout, SCylinder, SweepSolid};
    use aios_core::shape::pdms_shape::BrepShapeTrait;
    use futures::stream::FuturesUnordered;
    use glam::{DVec3, Vec2, Vec3};
    use parry3d::bounding_volume::Aabb;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn per_flush_console_spam_is_absent_but_run_summary_remains() {
        let source = include_str!("shape_save.rs");
        assert!(
            !source.contains(concat!("shape_save_", "flush mode=")),
            "每次 flush 不应逐条打印到控制台"
        );
        assert!(
            source.contains(concat!("shape_save_", "summary mode=")),
            "每轮汇总日志仍应保留"
        );
    }

    fn measure(instances: usize, geos: usize, bytes: usize) -> BatchMeasure {
        BatchMeasure { instance_rows: instances, geo_occurrences: geos, estimated_bytes: bytes, }
    }

    #[test]
    fn next_batch_is_rejected_before_crossing_each_hard_limit() {
        let mut frozen = FrozenShapeBatch::default();
        frozen.measure = measure(HARD_INSTANCE_ROWS - 1, 1, 1);
        frozen.batches.push(ShapeInstancesData::default());
        assert!(frozen.would_exceed_hard(measure(2, 0, 0)));

        frozen.measure = measure(1, HARD_GEO_OCCURRENCES - 1, 1);
        assert!(frozen.would_exceed_hard(measure(0, 2, 0)));

        frozen.measure = measure(1, 1, HARD_ESTIMATED_BYTES - 1);
        assert!(frozen.would_exceed_hard(measure(0, 0, 2)));

        frozen.measure = measure(1, 1, 1);
        frozen.batches = (0..HARD_SOURCE_BATCHES)
            .map(|_| ShapeInstancesData::default())
            .collect();
        assert!(frozen.would_exceed_hard(measure(0, 0, 0)));
    }

    #[test]
    fn one_oversized_source_batch_is_accepted_then_immediately_flushed() {
        let frozen = FrozenShapeBatch::default();
        assert!(!frozen.would_exceed_hard(measure(
            HARD_INSTANCE_ROWS + 1,
            HARD_GEO_OCCURRENCES + 1,
            HARD_ESTIMATED_BYTES + 1,
        )));
    }

    #[test]
    fn soft_limits_are_inclusive() {
        let mut frozen = FrozenShapeBatch::default();
        frozen.measure = measure(SOFT_INSTANCE_ROWS, 0, 0);
        assert!(frozen.reached_soft());
        frozen.measure = measure(0, SOFT_GEO_OCCURRENCES, 0);
        assert!(frozen.reached_soft());
    }

    #[tokio::test]
    async fn channel_close_flushes_all_source_batches_once() {
        let (sender, receiver) = flume::bounded(32);
        for _ in 0..16 {
            sender
                .send_async(ShapeInstancesData::default())
                .await
                .expect("fixture send");
        }
        drop(sender);

        let outcome = run_shape_save_receiver(receiver, SaveMode::FullBuild)
            .await
            .expect("receiver flush");
        assert_eq!(outcome.source_batch_count, 16);
        assert_eq!(outcome.flush_count, 1);
        assert_eq!(outcome.sql_packet_count, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn idle_timer_flushes_without_waiting_for_channel_close() {
        let (sender, receiver) = flume::bounded(4);
        sender
            .send_async(ShapeInstancesData::default())
            .await
            .expect("first send");
        let task = tokio::spawn(run_shape_save_receiver(receiver, SaveMode::FullBuild));
        tokio::time::sleep(Duration::from_millis(40)).await;
        sender
            .send_async(ShapeInstancesData::default())
            .await
            .expect("second send");
        drop(sender);

        let outcome = task.await.expect("join").expect("receiver");
        assert_eq!(outcome.source_batch_count, 2);
        assert_eq!(outcome.flush_count, 2);
    }

    #[tokio::test]
    async fn source_batch_hard_limit_flushes_without_losing_the_tail() {
        let (sender, receiver) = flume::bounded(HARD_SOURCE_BATCHES + 1);
        for _ in 0..=HARD_SOURCE_BATCHES {
            sender
                .send_async(ShapeInstancesData::default())
                .await
                .expect("fixture send");
        }
        drop(sender);

        let outcome = run_shape_save_receiver(receiver, SaveMode::FullBuild)
            .await
            .expect("receiver flush");
        assert_eq!(outcome.source_batch_count, HARD_SOURCE_BATCHES + 1);
        assert_eq!(outcome.flush_count, 2);
    }

    fn normal_batch(refno_text: &str, visible: bool) -> ShapeInstancesData {
        let refno = RefnoEnum::from(refno_text);
        let mut info = EleGeosInfo::default();
        info.refno = refno;
        info.sesno = 1;
        info.visible = visible;
        info.world_transform = Transform::IDENTITY;
        let mut batch = ShapeInstancesData::default();
        batch.inst_info_map.insert(refno, info);
        batch
    }

    fn plan_for_test(batches: Vec<ShapeInstancesData>) -> anyhow::Result<SavePlan> {
        let frozen = FrozenShapeBatch::from_batches_for_test(batches)?;
        build_canonical_save_plan(
            &frozen,
            SaveMode::TargetedReplace,
            FlushReason::ChannelClosed,
            Duration::ZERO,
            &HashMap::new(),
            0,
        )
    }

    fn plan_sql(plan: &SavePlan) -> Vec<(SavePhase, String)> {
        plan.packets
            .iter()
            .map(|packet| (packet.phase, packet.sql.clone()))
            .collect()
    }

    #[test]
    fn equal_record_content_is_deduplicated_but_different_content_fails_closed() {
        let equal = plan_for_test(vec![
            normal_batch("1/101", true),
            normal_batch("1/101", true),
        ])
        .expect("equal rows deduplicate");
        assert_eq!(equal.written_refnos.len(), 1);
        let error = plan_for_test(vec![
            normal_batch("1/101", true),
            normal_batch("1/101", false),
        ])
        .expect_err("same record id with different content must fail");
        assert!(error.downcast_ref::<SaveConflict>().is_some(), "{error:#}");
    }

    #[test]
    fn normal_tubi_overlap_and_nan_fail_before_a_plan_can_execute() {
        let refno = RefnoEnum::from("1/102");
        let mut overlap = normal_batch("1/102", true);
        let mut tubi = EleGeosInfo::default();
        tubi.refno = refno;
        tubi.sesno = 1;
        tubi.world_transform = Transform::IDENTITY;
        tubi.aabb = Some(Aabb::new(Vec3::ZERO.into(), Vec3::ONE.into()));
        overlap.inst_tubi_map.insert(refno, tubi);
        let error = plan_for_test(vec![overlap]).expect_err("overlap must fail");
        assert!(
            matches!(
                error.downcast_ref::<SaveConflict>(),
                Some(SaveConflict::NormalTubiOverlap { .. })
            ),
            "{error:#}"
        );

        let mut nan = normal_batch("1/103", true);
        nan.inst_info_map
            .get_mut(&RefnoEnum::from("1/103"))
            .expect("fixture row").world_transform.translation.x = f32::NAN;
        let error = plan_for_test(vec![nan]).expect_err("NaN must fail");
        assert!(
            matches!(
                error.downcast_ref::<SaveConflict>(),
                Some(SaveConflict::NonFiniteTransform { .. })
            ),
            "{error:#}"
        );
    }

    #[test]
    fn negative_relation_sequence_is_not_sorted_or_last_wins() {
        let owner = RefnoEnum::from("1/110");
        let a = RefnoEnum::from("1/111");
        let b = RefnoEnum::from("1/112");
        let mut first = ShapeInstancesData::default();
        first.neg_relate_map.insert(owner, vec![a, b]);
        let mut second = ShapeInstancesData::default();
        second.neg_relate_map.insert(owner, vec![b, a]);
        let error = plan_for_test(vec![first, second]).expect_err("order conflict must fail");
        assert!(error.downcast_ref::<SaveConflict>().is_some(), "{error:#}");
    }

    fn cylinder_batch(geo_hash: u64, param: PdmsGeoParam) -> ShapeInstancesData {
        let refno = RefnoEnum::from("1/120");
        let inst = EleInstGeo {
            geo_hash,
            refno,
            geo_param: param,
            transform: Transform::IDENTITY,
            visible: true,
            ..Default::default()
        };
        let data = EleInstGeosData {
            inst_key: "shared-cylinder".into(),
            refno,
            insts: vec![inst],
            type_name: "CYLI".into(),
            ..Default::default()
        };
        let mut batch = ShapeInstancesData::default();
        batch.inst_geos_map.insert("shared-cylinder".into(), data);
        batch
    }

    #[test]
    fn shared_cylinder_id_has_one_canonical_single_variant_param() {
        let lcyl = LCylinder { pdia: 590.0, ..Default::default() };
        let scyl = SCylinder {
            pdia: 590.0,
            phei: 3000.0,
            ..Default::default()
        };
        let geo_hash = lcyl.hash_unit_mesh_params();
        assert_eq!(geo_hash, scyl.hash_unit_mesh_params(), "夹具：两个变体本该同键");
        let plan = plan_for_test(vec![
            cylinder_batch(geo_hash, PdmsGeoParam::PrimLCylinder(lcyl)),
            cylinder_batch(geo_hash, PdmsGeoParam::PrimSCylinder(scyl)),
        ])
        .expect("shared unit cylinder variants normalize");
        let sql = plan
            .packets
            .iter()
            .map(|packet| packet.sql.as_str())
            .join("\n");
        assert_eq!(
            sql.matches(&format!("UPSERT inst_geo:⟨{geo_hash}⟩"))
                .count(),
            1,
            "{sql}"
        );
        assert!(sql.contains("PrimLCylinder"), "{sql}");
        assert!(!sql.contains("PrimSCylinder"), "{sql}");
        assert!(sql.contains("\"segments\":56"), "单位行必须携带段数: {sql}");
        assert!(!sql.contains("MERGE"), "{sql}");
    }

    #[test]
    fn the_tubi_row_keeps_its_constant_id_and_named_segment_debt() {
        let plan = plan_for_test(vec![cylinder_batch(
            aios_core::prim_geo::basic::TUBI_GEO_HASH,
            PdmsGeoParam::PrimSCylinder(SCylinder::default()),
        )])
        .expect("tubi row normalizes");
        let sql = plan
            .packets
            .iter()
            .map(|packet| packet.sql.as_str())
            .join("\n");
        assert_eq!(sql.matches("UPSERT inst_geo:⟨2⟩").count(), 1, "{sql}");
        assert!(sql.contains("PrimLCylinder"), "{sql}");
        assert!(!sql.contains("PrimSCylinder"), "{sql}");
        assert!(
            sql.contains(&format!("\"segments\":{TUBI_UNIT_SEGMENTS}")),
            "{sql}"
        );
    }

    fn snout_batch(param: LSnout, refno_text: &str) -> ShapeInstancesData {
        let refno = RefnoEnum::from(refno_text);
        let geo_hash = param.hash_unit_mesh_params();
        let inst = EleInstGeo {
            geo_hash,
            refno,
            geo_param: PdmsGeoParam::PrimLSnout(param),
            transform: Transform::IDENTITY,
            visible: true,
            ..Default::default()
        };
        let data = EleInstGeosData {
            inst_key: refno_text.into(),
            refno,
            insts: vec![inst],
            type_name: "PrimLSnout".into(),
            ..Default::default()
        };
        let mut batch = ShapeInstancesData::default();
        batch.inst_geos_map.insert(refno_text.into(), data);
        batch
    }

    #[test]
    fn rounded_equal_snout_hashes_produce_one_canonical_param() {
        let from_ratio = LSnout { ptdi: 1.0, pbdi: 0.0, ptdm: 5.0, pbdm: 9.0, ..Default::default() };
        let copied_rounded = LSnout { ptdi: 1.0, pbdi: 0.0, ptdm: 0.555_555_5, pbdm: 1.0, ..Default::default() };
        assert_eq!(from_ratio.hash_unit_mesh_params(), copied_rounded.hash_unit_mesh_params());

        let plan = plan_for_test(vec![
            snout_batch(from_ratio, "1/125"),
            snout_batch(copied_rounded, "1/126"),
        ])
        .expect("hash-equal snouts must persist one canonical inst_geo row");
        let sql = plan
            .packets
            .iter()
            .map(|packet| packet.sql.as_str())
            .join("\n");
        assert_eq!(sql.matches("\"ptdm\":0.556").count(), 1, "{sql}");
    }

    use aios_mesh_tessellate::libgm_discretise::{self, FACET_TOL_MM};

    fn dish_of(dia: f32, height_ratio: f32, prad_ratio: f32) -> aios_core::prim_geo::Dish {
        aios_core::prim_geo::Dish { pdia: dia, pheig: dia * height_ratio, prad: dia * prad_ratio, ..Default::default() }
    }

    fn ctorus_of(rout: f32, ratio: f32, angle: f32) -> aios_core::prim_geo::CTorus {
        aios_core::prim_geo::CTorus { rins: rout * ratio, rout, angle, ..Default::default() }
    }

    fn rtorus_of(rout: f32, height: f32) -> aios_core::prim_geo::RTorus {
        aios_core::prim_geo::RTorus { rins: rout * 0.5, rout, height, angle: 90.0, ..Default::default() }
    }

    fn snout_of(pbdm: f32) -> LSnout {
        LSnout { ptdi: 0.5, pbdi: -0.5, pbdm, ptdm: pbdm * 0.5, poff: 0.0, ..Default::default() }
    }

    #[test]
    fn t041_a1_cylinders_in_different_segment_classes_need_their_own_rows() {
        use aios_core::prim_geo::LCylinder;
        assert_eq!(libgm_discretise::cylinder_segments(100.0, FACET_TOL_MM), 32);
        assert_eq!(libgm_discretise::cylinder_segments(295.0, FACET_TOL_MM), 56);

        let small = LCylinder { pdia: 200.0, pbdi: -0.5, ptdi: 0.5, ..Default::default() };
        let large = LCylinder { pdia: 590.0, ..small.clone() };
        assert_ne!(small.hash_unit_mesh_params(), large.hash_unit_mesh_params(), "32 段与 56 段的柱不能共用一行网格");
    }

    #[test]
    fn t041_a2_two_cylinders_in_one_segment_class_still_share_a_row() {
        use aios_core::prim_geo::LCylinder;
        assert_eq!(libgm_discretise::cylinder_segments(1.0, FACET_TOL_MM), 8);
        assert_eq!(libgm_discretise::cylinder_segments(2.0, FACET_TOL_MM), 8);

        let a = LCylinder { pdia: 2.0, pbdi: -0.5, ptdi: 0.5, ..Default::default() };
        let b = LCylinder { pdia: 4.0, ..a.clone() };
        assert_eq!(a.hash_unit_mesh_params(), b.hash_unit_mesh_params(), "同为 8 段的两根柱必须共享一行，否则复用垮掉");
    }

    #[test]
    fn t041_b1_a_dish_needs_all_three_segment_counts_in_its_key() {
        let (small, large) = (82.0_f32, 92.0_f32);
        let fs = libgm_discretise::elliptical_dish_facets(41.0, 41.0 * 0.25, FACET_TOL_MM)
            .expect("legal dish");
        let fl = libgm_discretise::elliptical_dish_facets(46.0, 46.0 * 0.25, FACET_TOL_MM)
            .expect("legal dish");
        assert_eq!((fs.around, fs.hub, fs.knuckle), (24, 2, 2));
        assert_eq!((fl.around, fl.hub, fl.knuckle), (24, 2, 3));
        assert_eq!(fs.around, fl.around, "夹具失效：绕轴本该相同");

        let (a, b) = (dish_of(small, 0.125, 0.2), dish_of(large, 0.125, 0.2));
        assert_eq!(
            (a.pdia / 2.0, a.pheig, b.pdia / 2.0, b.pheig),
            (41.0, 41.0 * 0.25, 46.0, 46.0 * 0.25),
            "夹具失效：两件碟必须就是上面自检的那两件（h/a = 0.25）"
        );
        assert_ne!(a.hash_unit_mesh_params(), b.hash_unit_mesh_params(), "绕轴相同而拐角段数不同的两件碟不能共用一行");
    }

    #[test]
    fn t041_b1b_geometrically_similar_dishes_in_one_segment_class_share_a_row() {
        let a = libgm_discretise::elliptical_dish_facets(5.0, 5.0 * 0.25, FACET_TOL_MM)
            .expect("legal dish");
        let b = libgm_discretise::elliptical_dish_facets(6.0, 6.0 * 0.25, FACET_TOL_MM)
            .expect("legal dish");
        assert_eq!((a.around, a.hub, a.knuckle), (8, 2, 2));
        assert_eq!((b.around, b.hub, b.knuckle), (8, 2, 2));

        assert_eq!(
            dish_of(10.0, 0.25, 0.2).hash_unit_mesh_params(),
            dish_of(12.0, 0.25, 0.2).hash_unit_mesh_params(),
            "比例相同、段数相同的两件碟必须共享一行（今天红在 raw prad 进了键）"
        );
    }

    #[test]
    fn t041_b1c_dishes_that_are_not_similar_must_not_collide_on_one_row() {
        let a = dish_of(10.0, 0.25, 0.2);
        let b = dish_of(12.0, 0.25, 2.0 / 12.0);
        let unit_prad =
            |d: &aios_core::prim_geo::Dish| match d.gen_unit_shape().convert_to_geo_param() {
                Some(PdmsGeoParam::PrimDish(unit)) => unit.prad,
                _ => panic!("夹具失效：单位形状本该还是碟"),
            };
        assert_eq!(a.prad, b.prad, "夹具失效：两件的 raw prad 本该相同");
        assert_ne!(unit_prad(&a), unit_prad(&b), "夹具失效：两件落库的单位几何本该不同，否则这条测的不是撞键");
        assert_ne!(a.hash_unit_mesh_params(), b.hash_unit_mesh_params(), "prad/dia 不同的两件碟不能共用一行（今天红在 raw prad 进了键）");
    }

    #[test]
    fn t041_b2_the_two_dish_branches_must_not_collide_on_a_shared_prefix() {
        let ell = libgm_discretise::elliptical_dish_facets(1000.0, 5.0, FACET_TOL_MM)
            .expect("legal elliptical dish");
        let sph = libgm_discretise::spherical_dish_facets(1000.0, 35.0, FACET_TOL_MM)
            .expect("legal spherical dish");
        assert_eq!((ell.around, ell.hub, ell.knuckle), (100, 2, 2));
        assert_eq!((sph.around, sph.meridional), (100, 2));
        assert_eq!((ell.around, ell.hub), (sph.around, sph.meridional), "夹具失效：这一对本该前两位相同");

        let elliptical = dish_of(2000.0, 5.0 / 2000.0, 0.2);
        let spherical = dish_of(2000.0, 35.0 / 2000.0, 0.0);
        assert_ne!(elliptical.hash_unit_mesh_params(), spherical.hash_unit_mesh_params(), "球碟的二元组不得与椭圆碟三元组的前两位撞成同一个键");
    }

    #[test]
    fn t041_b3_a_circular_torus_needs_both_the_ring_and_the_tube_count() {
        for (rout, ring, tube) in [(104.0_f64, 36, 16), (105.0_f64, 36, 20)] {
            assert_eq!(
                libgm_discretise::torus_ring_segments(rout, FACET_TOL_MM, 360.0),
                ring
            );
            assert_eq!(
                libgm_discretise::circular_torus_tube_segments(rout * 0.5, rout, FACET_TOL_MM),
                tube
            );
        }
        assert_ne!(
            ctorus_of(104.0, 0.5, 360.0).hash_unit_mesh_params(),
            ctorus_of(105.0, 0.5, 360.0).hash_unit_mesh_params(),
            "环向相同而管截面段数不同的两件圆环面不能共用一行"
        );
    }

    #[test]
    fn t041_b4_a_rectangular_torus_key_ignores_height() {
        assert_eq!(
            rtorus_of(250.0, 40.0).hash_unit_mesh_params(),
            rtorus_of(250.0, 900.0).hash_unit_mesh_params(),
            "height 被归一化掉了，不该进键"
        );
    }

    #[test]
    fn t041_b4b_a_rectangular_torus_splits_by_its_ring_segment_class() {
        assert_eq!(
            libgm_discretise::torus_ring_segments(250.0, FACET_TOL_MM, 90.0),
            13
        );
        assert_eq!(
            libgm_discretise::torus_ring_segments(1000.0, FACET_TOL_MM, 90.0),
            25
        );
        assert_ne!(
            rtorus_of(250.0, 40.0).hash_unit_mesh_params(),
            rtorus_of(1000.0, 40.0).hash_unit_mesh_params(),
            "13 段与 25 段的矩形环面要分行"
        );
    }

    #[test]
    fn t041_b5_a_sphere_key_carries_exactly_one_segment_count() {
        use aios_core::prim_geo::Sphere;
        assert_eq!(libgm_discretise::cylinder_segments(100.0, FACET_TOL_MM), 32);
        assert_eq!(libgm_discretise::cylinder_segments(295.0, FACET_TOL_MM), 56);

        let small = Sphere {
            radius: 100.0,
            ..Default::default()
        };
        let large = Sphere {
            radius: 295.0,
            ..Default::default()
        };
        assert_ne!(small.hash_unit_mesh_params(), large.hash_unit_mesh_params(), "32 段与 56 段的球要分行");
        let same = Sphere {
            radius: 101.0,
            ..Default::default()
        };
        assert_eq!(libgm_discretise::cylinder_segments(101.0, FACET_TOL_MM), 32);
        assert_eq!(small.hash_unit_mesh_params(), same.hash_unit_mesh_params(), "同为 32 段的两个球仍要共享一行");
    }

    #[test]
    fn t041_b6_the_already_sized_variants_keep_their_keys() {
        let sscl = SCylinder {
            pdia: 590.0,
            phei: 1000.0,
            btm_shear_angles: [15.0, 0.0],
            top_shear_angles: [0.0, 0.0],
            ..Default::default()
        };
        assert!(sscl.is_sscl(), "夹具失效：这件本该是切角柱");
        let eccentric = LSnout { poff: 12.06, ..snout_of(66.33) };
        assert_eq!(sscl.hash_unit_mesh_params(), 4_898_598_737_821_989_684);
        assert_eq!(eccentric.hash_unit_mesh_params(), 3_389_970_894_213_923_445);
    }

    #[test]
    fn t041_a_snout_splits_by_its_larger_end_segment_class() {
        assert_eq!(
            libgm_discretise::snout_segments(50.0, 25.0, FACET_TOL_MM),
            24
        );
        assert_eq!(
            libgm_discretise::snout_segments(300.0, 150.0, FACET_TOL_MM),
            56
        );
        assert_ne!(
            snout_of(100.0).hash_unit_mesh_params(),
            snout_of(600.0).hash_unit_mesh_params(),
            "24 段与 56 段的异径管要分行"
        );
        assert_eq!(snout_of(1.0).hash_unit_mesh_params(), snout_of(2.0).hash_unit_mesh_params(), "同为 8 段的两件必须共享一行");
    }

    fn reusable_linear_loft() -> SweepSolid {
        SweepSolid {
            profile: CateProfileParam::UNKOWN,
            path: SweepPath3D::Line(Line3D { start: Vec3::ZERO, end: Vec3::X * 7.0, is_spine: true }),
            drns: Some(DVec3::NEG_X),
            drne: Some(DVec3::X),
            ..Default::default()
        }
    }

    fn loft_batch(param: SweepSolid, geo_hash: u64, refno_text: &str) -> ShapeInstancesData {
        let refno = RefnoEnum::from(refno_text);
        let inst = EleInstGeo {
            geo_hash,
            refno,
            geo_param: PdmsGeoParam::PrimLoft(param),
            transform: Transform::IDENTITY,
            visible: true,
            ..Default::default()
        };
        let data = EleInstGeosData {
            inst_key: refno_text.into(),
            refno,
            insts: vec![inst],
            type_name: "PrimLoft".into(),
            ..Default::default()
        };
        let mut batch = ShapeInstancesData::default();
        batch.inst_geos_map.insert(refno_text.into(), data);
        batch
    }

    #[test]
    fn reusable_linear_loft_aliases_emit_one_canonical_inst_geo() {
        let left = reusable_linear_loft();
        let mut right = left.clone();
        right.drns = Some(DVec3::NEG_X);
        right.drne = Some(DVec3::X);
        right.bangle = 37.0;
        right.plax = Vec3::Y;
        right.extrude_dir = DVec3::X;
        right.height = 42.0;
        right.lmirror = true;
        right.path = SweepPath3D::Line(Line3D {
            start: Vec3::ZERO,
            end: Vec3::X * 11.0,
            is_spine: false,
        });
        let geo_hash = left.hash_unit_mesh_params();
        assert_eq!(geo_hash, right.hash_unit_mesh_params());

        let plan = plan_for_test(vec![
            loft_batch(left, geo_hash, "1/121"),
            loft_batch(right, geo_hash, "1/122"),
        ])
        .expect("profile-identical reusable lofts share one canonical row");
        let sql = plan
            .packets
            .iter()
            .map(|packet| packet.sql.as_str())
            .join("\n");
        assert_eq!(
            sql.matches(&format!("UPSERT inst_geo:⟨{geo_hash}⟩"))
                .count(),
            1,
            "{sql}"
        );
    }

    #[test]
    fn forced_linear_loft_hash_collision_still_fails_closed() {
        let left = reusable_linear_loft();
        let mut right = left.clone();
        right.profile = CateProfileParam::SREC(SRectData { size: Vec2::new(2.0, 3.0), ..Default::default() });
        let forced_hash = left.hash_unit_mesh_params();

        let error = plan_for_test(vec![
            loft_batch(left, forced_hash, "1/123"),
            loft_batch(right, forced_hash, "1/124"),
        ])
        .expect_err("different canonical profiles sharing an id must fail");
        assert!(
            matches!(
                error.downcast_ref::<SaveConflict>(),
                Some(SaveConflict::RecordContent {
                    kind: "inst_geo",
                    ..
                })
            ),
            "{error:#}"
        );
    }

    #[test]
    fn input_permutations_produce_identical_plan_and_reduce_requests_by_seventy_percent() {
        let ids = (1..=16)
            .map(|i| format!("1/{}", 200 + i))
            .collect::<Vec<_>>();
        let baseline_packets = ids
            .iter()
            .map(|id| {
                plan_for_test(vec![normal_batch(id, true)])
                    .unwrap()
                    .packets
                    .len()
            })
            .sum::<usize>();
        let canonical = plan_for_test(ids.iter().map(|id| normal_batch(id, true)).collect())
            .expect("canonical plan");
        let expected = plan_sql(&canonical);
        assert_eq!(canonical.source_batch_count, 16);
        assert!(
            canonical.packets.len() * 10 <= baseline_packets * 3,
            "combined={} baseline={baseline_packets}",
            canonical.packets.len()
        );
        let mut seed = 0x5eed_u64;
        for _ in 0..100 {
            let mut order = ids.clone();
            for i in (1..order.len()).rev() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                order.swap(i, seed as usize % (i + 1));
            }
            let actual = plan_for_test(order.iter().map(|id| normal_batch(id, true)).collect())
                .expect("permutation plan");
            assert_eq!(plan_sql(&actual), expected);
        }
    }

    #[test]
    fn sql_packets_obey_row_and_byte_limits_and_phase_order() {
        let rows = (0..301)
            .map(|index| (format!("row:{index:03}"), format!("{{id: row:{index:03}}}")))
            .collect::<BTreeMap<_, _>>();
        let mut packets = Vec::new();
        push_array_packets(
            &mut packets,
            SavePhase::SharedContent,
            "INSERT IGNORE INTO row [",
            "];",
            &rows,
        );
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0].row_count, SQL_PACKET_ROWS);
        assert_eq!(packets[1].row_count, 1);
        let large_rows = (0..3)
            .map(|index| (format!("large:{index}"), "x".repeat(600 * 1024)))
            .collect::<BTreeMap<_, _>>();
        let mut byte_packets = Vec::new();
        push_array_packets(
            &mut byte_packets,
            SavePhase::Relations,
            "INSERT RELATION INTO large [",
            "];",
            &large_rows,
        );
        assert_eq!(byte_packets.len(), 3);
        assert!(
            byte_packets
                .iter()
                .all(|packet| packet.estimated_bytes <= SQL_PACKET_BYTES)
        );

        let plan = plan_for_test(vec![normal_batch("1/401", true)]).expect("plan");
        let ranks = plan
            .packets
            .iter()
            .map(|packet| match packet.phase {
                SavePhase::SharedContent => 0,
                SavePhase::Relations => 1,
                SavePhase::InstanceRelations => 2,
            })
            .collect::<Vec<_>>();
        assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]), "{ranks:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn inst_geo_upsert_repairs_partial_rows_and_preserves_mesh_fields() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("pdms_inst")
            .use_db("inst_geo_replay")
            .await
            .expect("use db");
        db.query(
            "UPSERT inst_geo:⟨42⟩ CONTENT { meshed: true, bad: true, aabb: aabb:keep, pts: [vec3:keep] };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed partial row");

        let statement = render_inst_geo_upsert(42, "{ kind: 'box', size: [1, 2, 3] }", true);
        db.query(format!("{statement}\n{statement}"))
            .await
            .expect("replay transport")
            .check()
            .expect("replay twice");

        let mut response = db
            .query(
                "RETURN [inst_geo:⟨42⟩.param.kind = 'box', \
                         inst_geo:⟨42⟩.bad = false, \
                         inst_geo:⟨42⟩.meshed = true, \
                         inst_geo:⟨42⟩.aabb = aabb:keep, \
                         inst_geo:⟨42⟩.pts = [vec3:keep]];",
            )
            .await
            .expect("verify transport")
            .check()
            .expect("verify query");
        let flags: Vec<bool> = response.take(0).expect("take flags");
        assert_eq!(flags, vec![true, true, true, true, true]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_variant_switch_on_a_shared_unit_row_replaces_param_wholesale() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("pdms_inst")
            .use_db("inst_geo_variant_switch")
            .await
            .expect("use db");

        let first = render_inst_geo_upsert(
            7,
            r#"{"PrimLCylinder":{"pdia":1.0,"pbdi":-0.5,"ptdi":0.5}}"#,
            false,
        );
        let second =
            render_inst_geo_upsert(7, r#"{"PrimSCylinder":{"pdia":1.0,"phei":1.0}}"#, false);
        db.query(format!("{first}\n{second}"))
            .await
            .expect("variant switch transport")
            .check()
            .expect("variant switch statements");

        let mut response = db
            .query(
                "RETURN [object::len(inst_geo:⟨7⟩.param) = 1, \
                         inst_geo:⟨7⟩.param.PrimSCylinder != NONE, \
                         inst_geo:⟨7⟩.param.PrimLCylinder = NONE];",
            )
            .await
            .expect("verify transport")
            .check()
            .expect("verify query");
        let flags: Vec<bool> = response.take(0).expect("take flags");
        assert_eq!(flags, vec![true, true, true], "param 必须是后写变体的单键对象，绝不能深合并出双键");
    }

    #[test]
    fn production_inst_geo_writes_replace_param_wholesale() {
        let sql = render_inst_geo_upsert(7, r#"{"PrimLCylinder":{}}"#, true);
        assert!(sql.contains("UPSERT inst_geo:⟨7⟩ SET param ="), "{sql}");
        assert!(!sql.to_ascii_lowercase().contains("insert ignore"), "{sql}");
        assert!(!sql.contains("MERGE"), "{sql}");
    }

    #[tokio::test]
    async fn failed_instance_write_reaches_the_caller() {
        let mut tasks = FuturesUnordered::new();
        tasks.push(tokio::spawn(async {
            Err::<(), anyhow::Error>(anyhow::anyhow!("forced instance write failure"))
        }));

        let error = finish_db_writes(tasks)
            .await
            .expect_err("a failed database write must fail model generation");
        assert!(
            format!("{error:#}").contains("forced instance write failure"),
            "unexpected error: {error:#}"
        );
    }

    #[tokio::test]
    async fn failed_instance_write_still_waits_for_the_other_writes_to_settle() {
        let completed = Arc::new(AtomicBool::new(false));
        let delayed_completed = completed.clone();
        let mut tasks = FuturesUnordered::new();
        tasks.push(tokio::spawn(async {
            Err::<(), anyhow::Error>(anyhow::anyhow!("first write failed"))
        }));
        tasks.push(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            delayed_completed.store(true, Ordering::SeqCst);
            Ok(())
        }));

        finish_db_writes(tasks)
            .await
            .expect_err("the write set must fail");
        assert!(
            completed.load(Ordering::SeqCst),
            "returning early would detach a database write into the retry window"
        );
    }

    #[test]
    fn inst_relate_rows_are_replaced_by_id_in_one_transaction() {
        let rows = vec![
            (
                "inst_relate:7997_1".to_string(),
                "{id: inst_relate:7997_1, in: pe:7997_1}".to_string(),
            ),
            (
                "inst_relate:7997_2".to_string(),
                "{id: inst_relate:7997_2, in: pe:7997_2}".to_string(),
            ),
        ];
        let sql = render_inst_relate_replace(&rows);

        assert!(sql.starts_with("BEGIN TRANSACTION;\n"), "{sql}");
        assert!(sql.ends_with("COMMIT TRANSACTION;"), "{sql}");
        let delete_at = sql
            .find("DELETE inst_relate:7997_1, inst_relate:7997_2;")
            .expect("按本批 id 删旧行");
        let insert_at = sql
            .find("INSERT RELATION INTO inst_relate [")
            .expect("再整批插入");
        assert!(delete_at < insert_at, "删必须排在插之前: {sql}");
        assert_eq!(sql.matches("inst_relate:7997_1").count(), 2, "{sql}");
        assert_eq!(sql.matches("inst_relate:7997_2").count(), 2, "{sql}");
    }

    #[test]
    fn the_write_path_never_inserts_inst_relate_without_replacing() {
        let source = include_str!("shape_save.rs");
        let body = source
            .split_once("fn build_canonical_save_plan(")
            .expect("canonical SavePlan builder 必须存在")
            .1
            .split_once("\npub(crate) async fn build_save_plan(")
            .map(|(head, _)| head)
            .expect("builder 边界");
        assert!(
            !body.contains("INSERT RELATION INTO inst_relate"),
            "inst_relate 必须走 render_inst_relate_replace 的替换写入: {body}"
        );
        assert!(
            body.matches("push_inst_relate_packets").count() == 2,
            "两处 inst_relate 写入都要走同一个渲染函数: {body}"
        );
    }
}
