use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::increment_tail::render_watermark_advance;
use crate::phase::parse_extract_file_name;
use crate::surql::escape_surql_str;

pub const WATERMARK_TABLE: &str = "dbnum_watermark";

pub const INCREMENT_STATE_SCHEMA: &str = r#"
DEFINE TABLE IF NOT EXISTS dbnum_watermark SCHEMALESS;
DEFINE TABLE IF NOT EXISTS dbnum_write_state SCHEMALESS;
DEFINE INDEX IF NOT EXISTS idx_inst_info_dbnum ON inst_info FIELDS dbnum;
DEFINE TABLE IF NOT EXISTS queue_control SCHEMALESS;
DEFINE TABLE IF NOT EXISTS model_scope_regen SCHEMALESS;
"#;

pub const CURRENT_DATABASE_WATERMARKS: &str = "SELECT dbnum, math::max(sesno) AS sesno FROM pe \
     WHERE dbnum != NONE AND sesno != NONE GROUP BY dbnum;";

pub const MODEL_WATERMARK_COLUMNS: &str = "model_sesno, model_sesno_time, \
     IF model_settled_at != NONE THEN type::string(model_settled_at) ELSE NONE END AS model_settled_at, \
     model_lazy_roots, \
     model_dead_roots, model_roots_observed_at, model_catalogue_sessions, model_room_generation, \
     model_room_stray_generations";

pub const SEED_MARKER: &str = "queue_control:watermark_seed";

pub const LEGACY_MODEL_WATERMARK_CANDIDATES: &str = "SELECT dbnum, applied_sesno FROM dbnum_watermark \
     WHERE dbnum != NONE AND model_sesno = NONE AND applied_sesno != NONE AND applied_sesno > 0;";

#[derive(Debug, Clone, Default)]
pub struct FileObservation {
    pub dbnum: u32,
    pub project: String,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub file_latest_sesno: i32,
    pub file_modified_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbnumState {
    pub dbnum: u32,
    #[serde(default)]
    pub state_revision: u64,
    #[serde(default)]
    pub owner_project: String,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub file_latest_sesno: i32,
    pub applied_sesno: i32,
    #[serde(default)]
    pub applied_sesno_time: Option<String>,
    #[serde(default)]
    pub confirmed_empty_baseline_sesno: Option<i32>,
    #[serde(default)]
    pub model_sesno: i32,
    #[serde(default)]
    pub model_sesno_time: Option<String>,
    #[serde(default)]
    pub model_settled_at: Option<String>,
    #[serde(default)]
    pub model_lazy_roots: Option<u32>,
    #[serde(default)]
    pub model_dead_roots: Option<u32>,
    #[serde(default)]
    pub model_roots_observed_at: Option<i32>,
    #[serde(default)]
    pub model_catalogue_sessions: Vec<CatalogueStampRow>,
    #[serde(default)]
    pub model_room_generation: Option<String>,
    #[serde(default)]
    pub model_room_stray_generations: Vec<String>,
    pub initialized: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CatalogueStampRow {
    pub dbnum: u32,
    pub session: u32,
}

impl DbnumState {
    pub fn recovery_stage(&self) -> RecoveryStage {
        if self.applied_sesno < self.model_sesno || self.file_latest_sesno < self.applied_sesno {
            return RecoveryStage::InvalidWatermarks;
        }
        if !self.initialized || self.applied_sesno < self.file_latest_sesno {
            return RecoveryStage::Data;
        }
        if self.model_sesno < self.applied_sesno {
            return RecoveryStage::Model;
        }
        RecoveryStage::Complete
    }

    pub fn model_caught_up(&self) -> bool {
        self.applied_sesno > 0 && self.model_sesno == self.applied_sesno
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStage {
    InvalidWatermarks,
    Data,
    Model,
    Complete,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StateRow {
    #[serde(default)]
    pub dbnum: Option<u32>,
    #[serde(default)]
    pub state_revision: Option<u64>,
    #[serde(default)]
    pub owner_project: Option<String>,
    #[serde(default)]
    pub db_type: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
    #[serde(default)]
    pub file_latest_sesno: Option<i32>,
    #[serde(default)]
    pub applied_sesno: Option<i32>,
    #[serde(default)]
    pub applied_sesno_time: Option<String>,
    #[serde(default)]
    pub confirmed_empty_baseline_sesno: Option<i32>,
    #[serde(default)]
    pub model_sesno: Option<i32>,
    #[serde(default)]
    pub model_sesno_time: Option<String>,
    #[serde(default)]
    pub model_settled_at: Option<String>,
    #[serde(default)]
    pub model_lazy_roots: Option<u32>,
    #[serde(default)]
    pub model_dead_roots: Option<u32>,
    #[serde(default)]
    pub model_roots_observed_at: Option<i32>,
    #[serde(default)]
    pub model_catalogue_sessions: Option<Vec<CatalogueStampRow>>,
    #[serde(default)]
    pub model_room_generation: Option<String>,
    #[serde(default)]
    pub model_room_stray_generations: Option<Vec<String>>,
    #[serde(default)]
    pub sesno: Option<i32>,
}

#[derive(Debug, Deserialize)]
pub struct DatabaseWatermark {
    pub dbnum: u32,
    pub sesno: i32,
}

pub fn applied_time_of(row: &StateRow, effective_applied: Option<i32>) -> Option<String> {
    if effective_applied.is_none() || effective_applied != row.applied_sesno {
        return None;
    }
    row.applied_sesno_time.clone()
}

pub fn model_time_of(row: &StateRow) -> Option<String> {
    if row.model_sesno.unwrap_or_default() <= 0 {
        return None;
    }
    row.model_sesno_time.clone()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileAnomaly {
    Rollback {
        file_latest_sesno: i32,
        applied_sesno: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_latest_sesno_time: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        applied_sesno_time: Option<String>,
    },
    PathMigrated {
        old_path: String,
        new_path: String,
    },
    NameChanged {
        old_path: String,
        new_path: String,
    },
    TypeChanged {
        stored_db_type: String,
        observed_db_type: String,
    },
    Duplicate {
        paths: Vec<String>,
    },
    Missing {
        path: String,
    },
    ForeignProject {
        stored_project: String,
        observed_project: String,
    },
}

impl FileAnomaly {
    pub fn blocks(&self) -> bool {
        !matches!(self, FileAnomaly::PathMigrated { .. })
    }

    pub fn block_reason(&self) -> Option<String> {
        match self {
            FileAnomaly::PathMigrated { .. } => None,
            FileAnomaly::NameChanged { old_path, new_path } => Some(format!(
                "文件名与登记不符（登记 {old_path} → 现场 {new_path}），已跳过该文件：库的身份是 \
                 dbnum + 约定文件名，只有换目录、或母库换成它自己的 extract 才按迁移处理"
            )),
            FileAnomaly::Rollback {
                file_latest_sesno,
                applied_sesno,
                ..
            } => Some(format!(
                "文件回退或被替换（file_latest_sesno={file_latest_sesno} < \
                 applied_sesno={applied_sesno}），已阻断"
            )),
            FileAnomaly::TypeChanged {
                stored_db_type,
                observed_db_type,
            } => Some(format!(
                "库类型变更（登记 {stored_db_type} → 现场 {observed_db_type}），已阻断"
            )),
            FileAnomaly::Duplicate { paths } => Some(format!(
                "同 dbnum 存在多个文件，已阻断: {}",
                paths.join("; ")
            )),
            FileAnomaly::Missing { path } => Some(format!("登记文件缺失，已阻断: {path}")),
            FileAnomaly::ForeignProject {
                stored_project,
                observed_project,
            } => Some(format!(
                "该 dbnum 的登记行属于项目 {stored_project}，现场文件来自 {observed_project}，\
                 已阻断（dbnum 只在项目内唯一，本库只承载主项目的系统库）"
            )),
        }
    }

    pub fn is_foreign_project(&self) -> bool {
        matches!(self, FileAnomaly::ForeignProject { .. })
    }

    pub fn observed_another_file(&self) -> bool {
        matches!(
            self,
            FileAnomaly::ForeignProject { .. } | FileAnomaly::NameChanged { .. }
        )
    }

    pub fn requires_reinit(&self) -> bool {
        matches!(self, FileAnomaly::Rollback { .. })
    }
}

#[derive(Debug, Clone)]
pub struct ScanVerdict {
    pub prior: Option<DbnumState>,
    pub anomaly: Option<FileAnomaly>,
}

impl ScanVerdict {
    pub fn applied_sesno(&self) -> i32 {
        self.prior.as_ref().map(|s| s.applied_sesno).unwrap_or(0)
    }

    pub fn confirmed_empty_baseline_sesno(&self) -> Option<i32> {
        self.prior
            .as_ref()
            .and_then(|state| state.confirmed_empty_baseline_sesno)
    }

    pub fn previous_file_latest_sesno(&self) -> i32 {
        self.prior
            .as_ref()
            .map(|s| s.file_latest_sesno)
            .unwrap_or(0)
    }

    pub fn blocked(&self) -> bool {
        self.anomaly.as_ref().is_some_and(FileAnomaly::blocks)
    }

    pub fn block_reason(&self) -> Option<String> {
        self.anomaly.as_ref().and_then(FileAnomaly::block_reason)
    }
}

pub fn resolve_migrated_applied_sesno(
    existing_applied: Option<i32>,
    legacy_watermark_sesno: Option<i32>,
) -> Option<i32> {
    existing_applied.or(legacy_watermark_sesno)
}

pub fn resolve_read_applied(dedicated: Option<(Option<i32>, Option<i32>)>) -> Option<i32> {
    dedicated.and_then(|(applied, legacy)| resolve_migrated_applied_sesno(applied, legacy))
}

pub fn resolve_initializing_applied(
    initializing: bool,
    dedicated: Option<(Option<i32>, Option<i32>)>,
) -> Option<i32> {
    if initializing {
        dedicated.and_then(|(applied, _)| applied)
    } else {
        resolve_read_applied(dedicated)
    }
}

pub fn resolve_dbnum_applied_with(
    in_flight: bool,
    dedicated: Option<(Option<i32>, Option<i32>)>,
) -> Option<i32> {
    resolve_initializing_applied(in_flight, dedicated)
}

pub fn effective_applied_sesno_with(
    in_flight: bool,
    applied_sesno: Option<i32>,
    sesno: Option<i32>,
) -> i32 {
    resolve_dbnum_applied_with(in_flight, Some((applied_sesno, sesno))).unwrap_or_default()
}

pub fn state_of(dbnum: u32, row: StateRow, in_flight: bool) -> DbnumState {
    let effective = resolve_dbnum_applied_with(in_flight, Some((row.applied_sesno, row.sesno)));
    let applied_sesno_time = applied_time_of(&row, effective);
    let model_sesno_time = model_time_of(&row);
    DbnumState {
        dbnum: row.dbnum.unwrap_or(dbnum),
        state_revision: row.state_revision.unwrap_or_default(),
        owner_project: row.owner_project.unwrap_or_default(),
        db_type: row.db_type.unwrap_or_default(),
        file_name: row.file_name.unwrap_or_default(),
        file_path: row.file_path.unwrap_or_default(),
        file_size: row.file_size.unwrap_or_default(),
        file_latest_sesno: row.file_latest_sesno.unwrap_or_default(),
        applied_sesno: effective.unwrap_or_default(),
        applied_sesno_time,
        confirmed_empty_baseline_sesno: row.confirmed_empty_baseline_sesno,
        model_sesno: row.model_sesno.unwrap_or_default(),
        model_sesno_time,
        model_settled_at: row.model_settled_at,
        model_lazy_roots: row.model_lazy_roots,
        model_dead_roots: row.model_dead_roots,
        model_roots_observed_at: row.model_roots_observed_at,
        model_catalogue_sessions: row.model_catalogue_sessions.unwrap_or_default(),
        model_room_generation: row.model_room_generation,
        model_room_stray_generations: row.model_room_stray_generations.unwrap_or_default(),
        initialized: effective.is_some(),
    }
}

pub fn states_from_rows(
    rows: Vec<StateRow>,
    is_in_flight: impl Fn(u32) -> bool,
) -> Vec<DbnumState> {
    rows.into_iter()
        .filter_map(|row| {
            let dbnum = row.dbnum?;
            Some(state_of(dbnum, row, is_in_flight(dbnum)))
        })
        .collect()
}

pub fn render_legacy_applied_migration(protected: &[u32]) -> String {
    let ids = protected
        .iter()
        .map(|n| format!("{WATERMARK_TABLE}:{n}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "UPDATE {WATERMARK_TABLE} SET applied_sesno = sesno WHERE applied_sesno = NONE AND sesno != NONE AND id NOT IN [{ids}];"
    )
}

pub fn normalize_stored_file_path(path: &str) -> String {
    if path
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\unc\"))
    {
        format!(r"\\{}", &path[8..])
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

pub fn check_file_against_state(
    stored_db_type: Option<&str>,
    stored_path: Option<&str>,
    applied_sesno: i32,
    observed_db_type: &str,
    observed_path: &str,
    observed_file_latest_sesno: i32,
) -> Option<FileAnomaly> {
    if let Some(stored_path) = stored_path
        && stored_path != observed_path
        && !keeps_file_identity(stored_path, observed_path)
    {
        return Some(FileAnomaly::NameChanged {
            old_path: stored_path.to_string(),
            new_path: observed_path.to_string(),
        });
    }
    if observed_file_latest_sesno < applied_sesno {
        return Some(FileAnomaly::Rollback {
            file_latest_sesno: observed_file_latest_sesno,
            applied_sesno,
            file_latest_sesno_time: None,
            applied_sesno_time: None,
        });
    }
    if let (Some(stored_path), Some(stored_db_type)) = (stored_path, stored_db_type) {
        if stored_db_type != observed_db_type {
            return Some(FileAnomaly::TypeChanged {
                stored_db_type: stored_db_type.to_string(),
                observed_db_type: observed_db_type.to_string(),
            });
        }
        if stored_db_type == observed_db_type && stored_path != observed_path {
            return Some(FileAnomaly::PathMigrated {
                old_path: stored_path.to_string(),
                new_path: observed_path.to_string(),
            });
        }
    }
    None
}

fn keeps_file_identity(stored_path: &str, observed_path: &str) -> bool {
    let file_name = |path: &str| {
        path.rsplit(|c: char| c == '/' || c == '\\')
            .next()
            .unwrap_or(path)
            .to_ascii_lowercase()
    };
    let (stored, observed) = (file_name(stored_path), file_name(observed_path));
    if stored == observed {
        return true;
    }
    match (
        parse_extract_file_name(&stored),
        parse_extract_file_name(&observed),
    ) {
        (Some(master), Some(leaf)) => {
            master.extract.is_none()
                && leaf.extract.is_some()
                && master.prefix == leaf.prefix
                && master.dbnum == leaf.dbnum
        }
        _ => false,
    }
}

pub fn database_has_table(info: &serde_json::Value, table: &str) -> bool {
    info.get("tables")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|tables| tables.contains_key(table))
}

pub fn should_seed_from_current_database(
    watermark_table_missing: bool,
    watermark_rows: usize,
    seed_marker_present: bool,
) -> bool {
    watermark_table_missing || watermark_rows == 0 || !seed_marker_present
}

pub fn partition_seedable(
    watermarks: Vec<DatabaseWatermark>,
    suspect: &BTreeSet<u32>,
) -> (Vec<DatabaseWatermark>, Vec<u32>) {
    let mut seedable = Vec::with_capacity(watermarks.len());
    let mut held_back = Vec::new();
    for row in watermarks {
        if suspect.contains(&row.dbnum) {
            held_back.push(row.dbnum);
        } else {
            seedable.push(row);
        }
    }
    (seedable, held_back)
}

async fn count_watermark_rows_on(db: &Surreal<Any>) -> anyhow::Result<usize> {
    #[derive(Deserialize)]
    struct CountRow {
        count: usize,
    }
    let mut response = db
        .query(format!(
            "SELECT count() AS count FROM {WATERMARK_TABLE} GROUP ALL;"
        ))
        .await
        .map_err(|e| anyhow::anyhow!("统计增量水位行数失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("统计增量水位行数语句失败: {e}"))?;
    let rows: Vec<CountRow> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码增量水位行数失败: {e}"))?;
    Ok(rows.first().map(|row| row.count).unwrap_or_default())
}

async fn seed_marker_present_on(db: &Surreal<Any>) -> anyhow::Result<bool> {
    #[derive(Deserialize)]
    struct MarkerRow {
        #[serde(default)]
        #[allow(dead_code)]
        dbnum_count: Option<i64>,
    }
    let mut response = db
        .query(format!("SELECT dbnum_count FROM {SEED_MARKER};"))
        .await
        .map_err(|e| anyhow::anyhow!("读取播种完成标记失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取播种完成标记语句失败: {e}"))?;
    let rows: Vec<MarkerRow> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码播种完成标记失败: {e}"))?;
    Ok(!rows.is_empty())
}

async fn write_seed_marker_on(
    db: &Surreal<Any>,
    source_name: &str,
    seeded_dbnums: usize,
    skipped_dbnums: &[u32],
) -> anyhow::Result<()> {
    let skipped = skipped_dbnums
        .iter()
        .map(|dbnum| dbnum.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "UPSERT {SEED_MARKER} SET source = '{source_name}', \
         dbnum_count = {seeded_dbnums}, skipped_dbnums = [{skipped}], \
         completed_at = time::now();"
    );
    db.query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("写播种完成标记失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("写播种完成标记语句失败: {e}"))?;
    Ok(())
}

#[derive(Debug, Deserialize)]
struct LegacyModelWatermarkCandidate {
    dbnum: u32,
    applied_sesno: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum LegacyModelWatermarkSeed {
    Adopted { dbnum: u32, sesno: i32 },
    DataOnly { dbnum: u32 },
}

pub fn render_legacy_model_watermark_adoption(dbnum: u32, applied_sesno: i32) -> String {
    format!(
        "UPDATE {WATERMARK_TABLE}:{dbnum} SET \
         model_sesno = model_sesno ?? {applied_sesno}, model_settled_at = time::now(), \
         state_revision = (state_revision ?? 0) + 1, updated_at = time::now() RETURN NONE;"
    )
}

pub fn render_legacy_model_watermark_data_only(dbnum: u32) -> String {
    format!(
        "UPDATE {WATERMARK_TABLE}:{dbnum} SET model_sesno = model_sesno ?? 0, \
         state_revision = (state_revision ?? 0) + 1, updated_at = time::now() RETURN NONE;"
    )
}

pub fn projection_presence_expr(dbnum: u32) -> String {
    ["inst_relate", "tubi_relate"]
        .into_iter()
        .map(|table| {
            format!(
                "array::len((SELECT VALUE id FROM {table} WHERE dbnum={dbnum} LIMIT 1)) > 0 OR \
         array::len((SELECT VALUE id FROM pe WHERE dbnum={dbnum} AND \
         array::len((SELECT VALUE id FROM {table} WHERE in=$parent.id LIMIT 1)) > 0 LIMIT 1)) > 0"
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub async fn seed_legacy_model_watermarks_on(
    db: &Surreal<Any>,
    protected: &[u32],
) -> anyhow::Result<Vec<LegacyModelWatermarkSeed>> {
    let mut response = db
        .query(LEGACY_MODEL_WATERMARK_CANDIDATES)
        .await
        .map_err(|e| anyhow::anyhow!("读取模型水位兼容播种候选失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取模型水位兼容播种候选语句失败: {e}"))?;
    let candidates: Vec<LegacyModelWatermarkCandidate> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码模型水位兼容播种候选失败: {e}"))?;
    let mut outcomes = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let dbnum = candidate.dbnum;
        if protected.contains(&dbnum) {
            continue;
        }
        let projection = projection_presence_expr(dbnum);
        let mut probe = db
            .query(format!("RETURN {projection};"))
            .await
            .map_err(|e| anyhow::anyhow!("探测 dbnum={dbnum} 的模型投影失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("探测 dbnum={dbnum} 的模型投影语句失败: {e}"))?;
        let has_projection: Option<bool> = probe
            .take(0)
            .map_err(|e| anyhow::anyhow!("解码 dbnum={dbnum} 的模型投影探测失败: {e}"))?;
        let (sql, outcome) = if has_projection.unwrap_or(false) {
            (
                render_legacy_model_watermark_adoption(dbnum, candidate.applied_sesno),
                LegacyModelWatermarkSeed::Adopted {
                    dbnum,
                    sesno: candidate.applied_sesno,
                },
            )
        } else {
            (
                render_legacy_model_watermark_data_only(dbnum),
                LegacyModelWatermarkSeed::DataOnly { dbnum },
            )
        };
        db.query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("写 dbnum={dbnum} 的模型 / 房间兼容水位失败: {e}"))?
            .check()
            .map_err(|e| {
                anyhow::anyhow!("写 dbnum={dbnum} 的模型 / 房间兼容水位语句失败: {e}")
            })?;
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

pub fn legacy_model_watermark_seed_lines(seeds: &[LegacyModelWatermarkSeed]) -> Vec<String> {
    fn sample(dbnums: &[String]) -> String {
        let shown = dbnums
            .iter()
            .take(12)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        if dbnums.len() > 12 {
            format!("{shown} …")
        } else {
            shown
        }
    }
    let adopted: Vec<String> = seeds
        .iter()
        .filter_map(|seed| match seed {
            LegacyModelWatermarkSeed::Adopted { dbnum, sesno } => Some(format!("{dbnum}@{sesno}")),
            LegacyModelWatermarkSeed::DataOnly { .. } => None,
        })
        .collect();
    let data_only: Vec<String> = seeds
        .iter()
        .filter_map(|seed| match seed {
            LegacyModelWatermarkSeed::DataOnly { dbnum } => Some(dbnum.to_string()),
            LegacyModelWatermarkSeed::Adopted { .. } => None,
        })
        .collect();
    let mut lines = Vec::new();
    if !adopted.is_empty() {
        lines.push(format!(
            "模型 / 房间水位兼容播种：{} 个已有模型投影的库按数据水位接管为追平（ADR-060 D10，\
             不排恢复 Task）：{}",
            adopted.len(),
            sample(&adopted)
        ));
    }
    if !data_only.is_empty() {
        lines.push(format!(
            "模型 / 房间水位兼容播种：{} 个库数据在、模型一行没有，模型水位记 0，照旧由模型面生成：{}",
            data_only.len(),
            sample(&data_only)
        ));
    }
    lines
}

pub async fn ensure_increment_state_storage_on(
    db: &Surreal<Any>,
    protected: &[u32],
) -> anyhow::Result<usize> {
    let mut response = db
        .query("INFO FOR DB;")
        .await
        .map_err(|e| anyhow::anyhow!("检查增量状态表失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("检查增量状态表语句失败: {e}"))?;
    let database_info: Option<serde_json::Value> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码数据库表信息失败: {e}"))?;
    let database_info =
        database_info.ok_or_else(|| anyhow::anyhow!("数据库表信息为空，无法安全初始化增量状态"))?;
    let watermark_table_missing = !database_has_table(&database_info, WATERMARK_TABLE);
    let watermark_rows = if watermark_table_missing {
        0
    } else {
        count_watermark_rows_on(db).await?
    };
    let marker_present = seed_marker_present_on(db).await?;
    let seed_from_current_database =
        should_seed_from_current_database(watermark_table_missing, watermark_rows, marker_present);

    db.query(INCREMENT_STATE_SCHEMA)
        .await
        .map_err(|e| anyhow::anyhow!("初始化增量状态表失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("初始化增量状态表语句失败: {e}"))?;

    db.query(render_legacy_applied_migration(protected))
        .await
        .map_err(|e| anyhow::anyhow!("迁移旧 DBNUM 水位失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("迁移旧 DBNUM 水位语句失败: {e}"))?;

    if !seed_from_current_database {
        println!("增量水位回填检查完成：播种早已完成，无需回填");
        return Ok(0);
    }
    let source_name = "现有 PE 数据";
    let reason = if watermark_table_missing {
        "水位表缺失"
    } else if watermark_rows == 0 {
        "水位表为空"
    } else {
        "播种完成标记缺失（上次播种中断，或首次升级到带标记的版本）"
    };
    println!(
        "增量水位播种开始：{reason}，按{source_name}（每个 dbnum 的最大 sesno）建立基线，大库上可能耗时较长…"
    );
    let seed_started = std::time::Instant::now();
    let mut response = db
        .query(CURRENT_DATABASE_WATERMARKS)
        .await
        .map_err(|e| anyhow::anyhow!("读取{source_name}水位失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取{source_name}水位语句失败: {e}"))?;
    let watermarks: Vec<DatabaseWatermark> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码{source_name}水位失败: {e}"))?;
    let protected: BTreeSet<u32> = protected.iter().copied().collect();
    let (watermarks, held_back) = partition_seedable(watermarks, &protected);
    if !held_back.is_empty() {
        eprintln!(
            "播种跳过 {} 个初始化未完成的 dbnum（保留完整导入路径）: {held_back:?}",
            held_back.len()
        );
    }

    for chunk in watermarks.chunks(500) {
        let sql = chunk
            .iter()
            .map(|row| {
                format!(
                    "UPSERT {WATERMARK_TABLE}:{dbnum} SET dbnum = {dbnum}, \
                     applied_sesno = applied_sesno ?? {sesno}, \
                     sesno = sesno ?? {sesno}, updated_at = time::now();",
                    dbnum = row.dbnum,
                    sesno = row.sesno,
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        db.query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("固化{source_name}水位失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("固化{source_name}水位语句失败: {e}"))?;
    }
    if let Err(error) = write_seed_marker_on(db, source_name, watermarks.len(), &held_back).await {
        eprintln!("写播种完成标记失败（下次启动会重新播种一遍，幂等无损）: {error:#}");
    }
    println!(
        "增量水位回填检查完成：源={source_name}，固化 {} 个 dbnum，跳过 {} 个，耗时 {:.1} 秒",
        watermarks.len(),
        held_back.len(),
        seed_started.elapsed().as_secs_f32()
    );
    Ok(watermarks.len())
}

pub async fn registered_rows_on(db: &Surreal<Any>) -> anyhow::Result<Vec<StateRow>> {
    let sql = format!(
        "SELECT dbnum, state_revision, owner_project, db_type, file_name, file_path, file_size, file_latest_sesno, \
         applied_sesno, applied_sesno_time, confirmed_empty_baseline_sesno, \
         {MODEL_WATERMARK_COLUMNS}, sesno \
         FROM {WATERMARK_TABLE};"
    );
    let mut response = db
        .query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("读取 DBNUM 注册表失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取 DBNUM 注册表语句失败: {e}"))?;
    response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码 DBNUM 注册表失败: {e}"))
}

pub async fn list_registered_on(
    db: &Surreal<Any>,
    is_in_flight: impl Fn(u32) -> bool,
) -> anyhow::Result<Vec<DbnumState>> {
    Ok(states_from_rows(registered_rows_on(db).await?, is_in_flight))
}

pub async fn read_row_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<StateRow>> {
    let sql = format!(
        "SELECT dbnum, state_revision, owner_project, db_type, file_name, file_path, file_size, file_latest_sesno, \
         applied_sesno, applied_sesno_time, confirmed_empty_baseline_sesno, \
         {MODEL_WATERMARK_COLUMNS}, sesno \
         FROM {WATERMARK_TABLE}:{dbnum};"
    );
    let mut response = db
        .query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("读取 DBNUM 状态失败 dbnum={dbnum}: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取 DBNUM 状态语句失败 dbnum={dbnum}: {e}"))?;
    let rows: Vec<StateRow> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解析 DBNUM 状态失败 dbnum={dbnum}: {e}"))?;
    Ok(rows.into_iter().next())
}

pub async fn read_on(
    db: &Surreal<Any>,
    dbnum: u32,
    is_in_flight: impl Fn(u32) -> bool,
) -> anyhow::Result<Option<DbnumState>> {
    Ok(read_row_on(db, dbnum)
        .await?
        .map(|row| state_of(dbnum, row, is_in_flight(dbnum))))
}

pub async fn applied_sesno_on(
    db: &Surreal<Any>,
    dbnum: u32,
    is_in_flight: impl Fn(u32) -> bool,
) -> anyhow::Result<i32> {
    let row = read_row_on(db, dbnum).await?;
    Ok(resolve_dbnum_applied_with(
        is_in_flight(dbnum),
        row.map(|r| (r.applied_sesno, r.sesno)),
    )
    .unwrap_or(0))
}

/// 水位行上的库级生成器落款：`dbnum -> model_generator`，仅收已盖过模型水位的库。
pub async fn stamped_generators_on(
    db: &Surreal<Any>,
) -> anyhow::Result<BTreeMap<u32, Option<String>>> {
    #[derive(Deserialize)]
    struct Row {
        dbnum: u32,
        #[serde(default)]
        model_generator: Option<String>,
    }
    let mut response = db
        .query(
            "SELECT dbnum, model_generator FROM dbnum_watermark \
             WHERE dbnum != NONE AND model_sesno != NONE AND model_sesno > 0;",
        )
        .await?
        .check()?;
    let rows: Vec<Row> = response.take(0)?;
    Ok(rows
        .into_iter()
        .map(|row| (row.dbnum, row.model_generator))
        .collect())
}

/// 每个设计库的库级目录落款：`DESI dbnum -> (CATA dbnum -> 最小会话)`。
pub async fn library_catalogue_stamps_on(
    db: &Surreal<Any>,
) -> anyhow::Result<BTreeMap<u32, BTreeMap<u32, u32>>> {
    #[derive(Deserialize)]
    struct Row {
        dbnum: u32,
        #[serde(default)]
        model_catalogue_sessions: Option<Vec<CatalogueStampRow>>,
    }
    let mut response = db
        .query(
            "SELECT dbnum, model_catalogue_sessions FROM dbnum_watermark \
             WHERE model_catalogue_sessions != NONE AND array::len(model_catalogue_sessions) > 0;",
        )
        .await?
        .check()?;
    let mut out: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    for row in response.take::<Vec<Row>>(0)? {
        let stamps = row.model_catalogue_sessions.unwrap_or_default();
        if stamps.is_empty() {
            continue;
        }
        let entry = out.entry(row.dbnum).or_default();
        for stamp in stamps {
            entry
                .entry(stamp.dbnum)
                .and_modify(|kept| *kept = (*kept).min(stamp.session))
                .or_insert(stamp.session);
        }
    }
    Ok(out)
}

pub fn classify_scan_against_prior(
    prior: Option<DbnumState>,
    obs: &FileObservation,
    resolve_session_time: impl Fn(&str, &Path, i32) -> Option<String>,
) -> ScanVerdict {
    if let Some(state) = prior.as_ref() {
        let stored = state.owner_project.trim();
        let observed = obs.project.trim();
        if !stored.is_empty() && !observed.is_empty() && !stored.eq_ignore_ascii_case(observed) {
            return ScanVerdict {
                anomaly: Some(FileAnomaly::ForeignProject {
                    stored_project: stored.to_string(),
                    observed_project: observed.to_string(),
                }),
                prior,
            };
        }
    }

    let normalized_observed_path = normalize_stored_file_path(&obs.file_path);
    let anomaly = check_file_against_state(
        prior
            .as_ref()
            .map(|s| s.db_type.as_str())
            .filter(|s| !s.is_empty()),
        prior
            .as_ref()
            .map(|s| s.file_path.as_str())
            .filter(|s| !s.is_empty()),
        prior.as_ref().map(|s| s.applied_sesno).unwrap_or(0),
        &obs.db_type,
        &normalized_observed_path,
        obs.file_latest_sesno,
    );
    let anomaly = match anomaly {
        Some(FileAnomaly::Rollback {
            file_latest_sesno,
            applied_sesno,
            ..
        }) => Some(FileAnomaly::Rollback {
            file_latest_sesno,
            applied_sesno,
            file_latest_sesno_time: resolve_session_time(
                &obs.project,
                Path::new(&normalized_observed_path),
                file_latest_sesno,
            ),
            applied_sesno_time: prior
                .as_ref()
                .and_then(|state| state.applied_sesno_time.clone()),
        }),
        other => other,
    };
    ScanVerdict { prior, anomaly }
}

pub async fn classify_scan_on(
    db: &Surreal<Any>,
    obs: &FileObservation,
    is_in_flight: impl Fn(u32) -> bool,
    resolve_session_time: impl Fn(&str, &Path, i32) -> Option<String>,
) -> anyhow::Result<ScanVerdict> {
    let prior = read_on(db, obs.dbnum, is_in_flight).await?;
    Ok(classify_scan_against_prior(prior, obs, resolve_session_time))
}

pub fn render_record_scan(obs: &FileObservation) -> String {
    let modified_expr = obs
        .file_modified_at
        .as_deref()
        .map(|s| format!("type::datetime('{}')", escape_surql_str(s)))
        .unwrap_or_else(|| "time::now()".to_string());

    format!(
        "UPSERT {WATERMARK_TABLE}:{dbnum} SET \
         dbnum = {dbnum}, owner_project = '{owner_project}', \
         db_type = '{db_type}', file_name = '{file_name}', \
         file_path = '{file_path}', file_size = {file_size}, \
         file_latest_sesno = {file_latest_sesno}, file_modified_at = {modified_expr}, \
         state_revision = (state_revision ?? 0) + 1, \
         scanned_at = time::now(), updated_at = time::now();",
        dbnum = obs.dbnum,
        owner_project = escape_surql_str(&obs.project),
        db_type = escape_surql_str(&obs.db_type),
        file_name = escape_surql_str(&obs.file_name),
        file_path = escape_surql_str(&normalize_stored_file_path(&obs.file_path)),
        file_size = obs.file_size,
        file_latest_sesno = obs.file_latest_sesno,
    )
}

pub fn render_record_blocked_observation(obs: &FileObservation) -> String {
    format!(
        "UPSERT {WATERMARK_TABLE}:{dbnum} SET dbnum = {dbnum}, \
         file_size = {file_size}, file_latest_sesno = {file_latest_sesno}, \
         state_revision = (state_revision ?? 0) + 1, \
         scanned_at = time::now(), updated_at = time::now();",
        dbnum = obs.dbnum,
        file_size = obs.file_size,
        file_latest_sesno = obs.file_latest_sesno,
    )
}

pub fn render_duplicate_identity_block(dbnum: u32) -> String {
    format!(
        "UPDATE {WATERMARK_TABLE}:{dbnum} SET file_name = '', file_path = '', \
         state_revision = (state_revision ?? 0) + 1, scanned_at = time::now(), updated_at = time::now();"
    )
}

pub async fn record_scan_on(db: &Surreal<Any>, obs: &FileObservation) -> anyhow::Result<()> {
    let sql = render_record_scan(obs);
    db.query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("记录扫描观察失败 dbnum={}: {}", obs.dbnum, e))?
        .check()
        .map_err(|e| anyhow::anyhow!("记录扫描观察语句失败 dbnum={}: {}", obs.dbnum, e))?;
    Ok(())
}

pub async fn record_blocked_observation_on(
    db: &Surreal<Any>,
    obs: &FileObservation,
) -> anyhow::Result<()> {
    let sql = render_record_blocked_observation(obs);
    db.query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("记录阻断观察失败 dbnum={}: {}", obs.dbnum, e))?
        .check()
        .map_err(|e| anyhow::anyhow!("记录阻断观察语句失败 dbnum={}: {}", obs.dbnum, e))?;
    Ok(())
}

pub async fn record_observation_on(
    db: &Surreal<Any>,
    obs: &FileObservation,
    verdict: &ScanVerdict,
) -> anyhow::Result<bool> {
    if let Some(anomaly) = verdict
        .anomaly
        .as_ref()
        .filter(|anomaly| anomaly.observed_another_file())
    {
        if anomaly.is_foreign_project() {
            log::warn!(
                "dbnum={} 的登记行不归项目 {} 所有，跳过落库（连观察值也不写）",
                obs.dbnum,
                obs.project
            );
        } else {
            log::warn!(
                "dbnum={} 现场文件 {} 不是登记的那份文件（文件名不符），跳过落库（连观察值也不写）",
                obs.dbnum,
                obs.file_path
            );
        }
        return Ok(false);
    }
    if verdict.blocked() {
        record_blocked_observation_on(db, obs).await?;
    } else {
        record_scan_on(db, obs).await?;
    }
    Ok(true)
}

pub async fn block_duplicate_file_identity_on(
    db: &Surreal<Any>,
    dbnum: u32,
    project: &str,
    is_in_flight: impl Fn(u32) -> bool,
) -> anyhow::Result<bool> {
    let Some(state) = read_on(db, dbnum, is_in_flight).await? else {
        return Ok(false);
    };
    let owner = state.owner_project.trim();
    if !owner.is_empty() && !owner.eq_ignore_ascii_case(project.trim()) {
        anyhow::bail!(
            "dbnum={dbnum} 的登记行属于项目 {}，拒绝由项目 {project} 清除重复身份",
            state.owner_project
        );
    }
    let sql = render_duplicate_identity_block(dbnum);
    db.query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("阻断重复文件身份失败 dbnum={dbnum}: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("阻断重复文件身份语句失败 dbnum={dbnum}: {e}"))?;
    Ok(true)
}

pub async fn advance_applied_on(
    db: &Surreal<Any>,
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    source_token: Option<&str>,
) -> anyhow::Result<()> {
    let sql = render_watermark_advance(dbnum, end_sesno, end_sesno_time, source_token);
    db.query(sql)
        .await
        .map_err(|e| anyhow::anyhow!("推进应用水位失败 dbnum={}: {}", dbnum, e))?
        .check()
        .map_err(|e| anyhow::anyhow!("推进应用水位语句失败 dbnum={}: {}", dbnum, e))?;
    Ok(())
}

/// 在指定数据库持久化全局暂停标志。
pub async fn set_paused_persistent_on(db: &Surreal<Any>, paused: bool) -> anyhow::Result<()> {
    db.query(format!(
        "UPSERT queue_control:main SET paused = {paused}, updated_at = time::now();"
    ))
    .await
    .map_err(|e| anyhow::anyhow!("持久化队列暂停标志失败: {e}"))?
    .check()
    .map_err(|e| anyhow::anyhow!("持久化队列暂停标志语句失败: {e}"))?;
    Ok(())
}

/// 从指定数据库读取持久化的全局暂停标志（未记录时返回 `false`）。
pub async fn restore_persisted_pause_on(db: &Surreal<Any>) -> anyhow::Result<bool> {
    let mut response = db
        .query("SELECT VALUE paused FROM queue_control:main;")
        .await
        .map_err(|e| anyhow::anyhow!("读取队列暂停标志失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取队列暂停标志语句失败: {e}"))?;
    let stored: Vec<bool> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解码队列暂停标志失败: {e}"))?;
    Ok(stored.first().copied().unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_first_observation_on_another_connection_registers_in_that_library() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("observe_on").await.unwrap();
        let obs = FileObservation {
            dbnum: 7998,
            project: "AMS".into(),
            db_type: "DESI".into(),
            file_name: "ams7998".into(),
            file_path: r"D:\ams\ams000\ams7998".into(),
            file_size: 4096,
            file_latest_sesno: 31,
            file_modified_at: None,
        };

        let verdict = classify_scan_on(&db, &obs, |_| false, |_, _, _| None)
            .await
            .unwrap();
        assert!(verdict.prior.is_none(), "这个库里从未登记过");
        assert!(verdict.anomaly.is_none(), "首次观察没有异常");
        record_observation_on(&db, &obs, &verdict).await.unwrap();
        let state = read_on(&db, 7998, |_| false)
            .await
            .unwrap()
            .expect("观察落进了这个库");
        assert_eq!(state.owner_project, "AMS");
        assert_eq!(state.db_type, "DESI");
        assert_eq!(state.file_path, r"D:\ams\ams000\ams7998");
        assert_eq!(state.file_latest_sesno, 31);
        assert_eq!(state.applied_sesno, 0, "观察不推进应用水位");
        assert!(!state.initialized);
    }

    #[test]
    fn two_watermarks_recover_only_the_missing_stage() {
        let mut state = DbnumState {
            initialized: true,
            file_latest_sesno: 12,
            applied_sesno: 12,
            model_sesno: 12,
            ..Default::default()
        };
        assert_eq!(state.recovery_stage(), RecoveryStage::Complete);
        for _ in 0..3 {
            state = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
            assert_eq!(state.recovery_stage(), RecoveryStage::Complete);
        }
        state.model_sesno = 11;
        assert_eq!(state.recovery_stage(), RecoveryStage::Model);
        state.applied_sesno = 11;
        assert_eq!(state.recovery_stage(), RecoveryStage::Data);
        state.model_sesno = 12;
        assert_eq!(state.recovery_stage(), RecoveryStage::InvalidWatermarks);
        state.model_sesno = 11;
        state.file_latest_sesno = 10;
        assert_eq!(state.recovery_stage(), RecoveryStage::InvalidWatermarks);
        let cold = DbnumState {
            initialized: false,
            ..Default::default()
        };
        assert_eq!(cold.recovery_stage(), RecoveryStage::Data);
    }

    #[test]
    fn duplicate_identity_block_removes_only_the_locator_fields() {
        let sql = render_duplicate_identity_block(7997);
        assert!(sql.contains("file_name = ''"), "{sql}");
        assert!(sql.contains("file_path = ''"), "{sql}");
        assert!(!sql.contains("applied_sesno"), "{sql}");
        assert!(!sql.contains("db_type ="), "{sql}");
    }

    #[test]
    fn startup_schema_covers_every_increment_state_table() {
        for table in [
            WATERMARK_TABLE,
            crate::write_state::WRITE_STATE_TABLE,
            "queue_control",
            "model_scope_regen",
        ] {
            assert!(
                INCREMENT_STATE_SCHEMA.contains(&format!("IF NOT EXISTS {table} ")),
                "missing startup definition for {table}"
            );
        }
        for retired in ["dbnum_info_table", "dbnum_stats_state"] {
            assert!(
                !INCREMENT_STATE_SCHEMA.contains(retired),
                "Ref0 统计已退役，启动只删表不建表: {retired}"
            );
        }
    }

    #[test]
    fn missing_watermark_table_uses_current_pe_sessions_for_compatibility() {
        let before = serde_json::json!({"tables": {"pe": "DEFINE TABLE pe SCHEMALESS"}});
        let after = serde_json::json!({
            "tables": {
                "pe": "DEFINE TABLE pe SCHEMALESS",
                "dbnum_watermark": "DEFINE TABLE dbnum_watermark SCHEMALESS"
            }
        });

        let missing = !database_has_table(&before, WATERMARK_TABLE);
        let existing = !database_has_table(&after, WATERMARK_TABLE);
        assert!(should_seed_from_current_database(missing, 0, false));
        assert!(
            !should_seed_from_current_database(existing, 7, true),
            "播种完成的库不再回填：没有第二个源"
        );
        assert!(CURRENT_DATABASE_WATERMARKS.contains("FROM pe"));
        assert!(CURRENT_DATABASE_WATERMARKS.contains("GROUP BY dbnum"));
    }

    #[test]
    fn an_interrupted_seed_resumes_from_current_pe_data() {
        assert!(should_seed_from_current_database(true, 0, false));
        assert!(should_seed_from_current_database(false, 0, false));
        assert!(should_seed_from_current_database(false, 500, false));
        assert!(!should_seed_from_current_database(false, 1, true));
        assert!(!should_seed_from_current_database(false, 300, true));
        assert!(should_seed_from_current_database(false, 0, true));
        assert!(should_seed_from_current_database(true, 0, true));
    }

    #[test]
    fn seeding_holds_back_only_in_flight_dbnums_and_no_longer_reconciles_pe_with_info() {
        let candidates = vec![
            DatabaseWatermark {
                dbnum: 7997,
                sesno: 84,
            },
            DatabaseWatermark {
                dbnum: 8000,
                sesno: 41,
            },
            DatabaseWatermark {
                dbnum: 8191,
                sesno: 169,
            },
        ];
        let protected = BTreeSet::from([8000u32]);
        let (seedable, held_back) = partition_seedable(candidates, &protected);
        assert_eq!(
            seedable.iter().map(|row| row.dbnum).collect::<Vec<_>>(),
            vec![7997, 8191]
        );
        assert_eq!(held_back, vec![8000]);

        let source = include_str!("dbnum_state.rs");
        let body = source
            .split_once("pub async fn ensure_increment_state_storage_on(")
            .expect("ensure_increment_state_storage_on 必须存在")
            .1
            .split_once("\npub async fn registered_rows_on(")
            .expect("它之后是 registered_rows_on")
            .0;
        let partition_at = body
            .find("partition_seedable(watermarks, &protected)")
            .expect("播种候选按任务在飞过滤");
        let upsert_at = body
            .find("for chunk in watermarks.chunks(500)")
            .expect("固化循环必须还在");
        assert!(partition_at < upsert_at, "过滤要发生在固化之前: {body}");
        for retired in [
            "seed_suspect_dbnums(",
            "fetch_seed_integrity_counts(",
            "seed_integrity_warnings(",
            "dbnum_info_table",
        ] {
            assert!(
                !body.contains(retired),
                "播种不再碰 Ref0 统计（对账与回填源都已退役）: {retired}"
            );
        }
    }

    #[test]
    fn migration_prefers_established_applied_over_legacy() {
        assert_eq!(resolve_migrated_applied_sesno(Some(50), Some(99)), Some(50));
    }

    #[test]
    fn migration_inherits_legacy_watermark_when_not_established() {
        assert_eq!(resolve_migrated_applied_sesno(None, Some(99)), Some(99));
    }

    #[test]
    fn migration_none_when_all_sources_absent() {
        assert_eq!(resolve_migrated_applied_sesno(None, None), None);
    }

    #[test]
    fn without_a_dedicated_watermark_a_dbnum_is_uninitialized() {
        assert_eq!(resolve_read_applied(None), None);
        assert_eq!(resolve_read_applied(Some((None, None))), None);
        assert_eq!(resolve_read_applied(Some((None, Some(99)))), Some(99));
    }

    #[test]
    fn migration_preserves_zero_applied() {
        assert_eq!(resolve_migrated_applied_sesno(Some(0), Some(99)), Some(0));
    }

    #[test]
    fn every_anomaly_declares_whether_it_blocks() {
        let cases = [
            FileAnomaly::Rollback {
                file_latest_sesno: 80,
                applied_sesno: 120,
                file_latest_sesno_time: None,
                applied_sesno_time: None,
            },
            FileAnomaly::PathMigrated {
                old_path: "/old".into(),
                new_path: "/new".into(),
            },
            FileAnomaly::NameChanged {
                old_path: "/p/ams8000_0001".into(),
                new_path: "/p/zdj8000_0001".into(),
            },
            FileAnomaly::TypeChanged {
                stored_db_type: "DESI".into(),
                observed_db_type: "CATA".into(),
            },
            FileAnomaly::Duplicate {
                paths: vec!["/a".into(), "/b".into()],
            },
            FileAnomaly::Missing {
                path: "/gone".into(),
            },
            FileAnomaly::ForeignProject {
                stored_project: "AvevaMarineSample".into(),
                observed_project: "ZDJ".into(),
            },
        ];
        for anomaly in &cases {
            let expected = match anomaly {
                FileAnomaly::PathMigrated { .. } => false,
                FileAnomaly::Rollback { .. }
                | FileAnomaly::NameChanged { .. }
                | FileAnomaly::TypeChanged { .. }
                | FileAnomaly::Duplicate { .. }
                | FileAnomaly::Missing { .. }
                | FileAnomaly::ForeignProject { .. } => true,
            };
            assert_eq!(anomaly.blocks(), expected, "{anomaly:?} 的阻断口径不符");
        }
    }

    #[test]
    fn only_a_rollback_requires_reinit() {
        let cases = [
            FileAnomaly::Rollback {
                file_latest_sesno: 80,
                applied_sesno: 120,
                file_latest_sesno_time: None,
                applied_sesno_time: None,
            },
            FileAnomaly::PathMigrated {
                old_path: "/old".into(),
                new_path: "/new".into(),
            },
            FileAnomaly::TypeChanged {
                stored_db_type: "DESI".into(),
                observed_db_type: "SYST".into(),
            },
            FileAnomaly::Duplicate {
                paths: vec!["/a".into(), "/b".into()],
            },
            FileAnomaly::Missing {
                path: "/gone".into(),
            },
            FileAnomaly::ForeignProject {
                stored_project: "AMS".into(),
                observed_project: "ZDJ".into(),
            },
            FileAnomaly::NameChanged {
                old_path: "/p/ams8000_0001".into(),
                new_path: "/p/ams8000_0002".into(),
            },
        ];
        for anomaly in &cases {
            let expected = match anomaly {
                FileAnomaly::Rollback { .. } => true,
                FileAnomaly::PathMigrated { .. }
                | FileAnomaly::NameChanged { .. }
                | FileAnomaly::TypeChanged { .. }
                | FileAnomaly::Duplicate { .. }
                | FileAnomaly::Missing { .. }
                | FileAnomaly::ForeignProject { .. } => false,
            };
            assert_eq!(
                anomaly.requires_reinit(),
                expected,
                "{anomaly:?} 的整库重建口径不符"
            );
        }
    }

    #[test]
    fn file_rollback_is_rejected() {
        let anomaly = check_file_against_state(
            Some("DESI"),
            Some("/p/desi_1"),
            120,
            "DESI",
            "/p/desi_1",
            80,
        );
        assert_eq!(
            anomaly,
            Some(FileAnomaly::Rollback {
                file_latest_sesno: 80,
                applied_sesno: 120,
                file_latest_sesno_time: None,
                applied_sesno_time: None,
            })
        );
    }

    #[test]
    fn file_rollback_takes_precedence_over_path_change() {
        let anomaly = check_file_against_state(
            Some("DESI"),
            Some("/old/path"),
            120,
            "DESI",
            "/new/path",
            80,
        );
        assert!(matches!(anomaly, Some(FileAnomaly::Rollback { .. })));
    }

    #[test]
    fn legal_path_migration_is_detected() {
        let anomaly = check_file_against_state(
            Some("DESI"),
            Some("/old/path"),
            120,
            "DESI",
            "/new/path",
            130,
        );
        assert_eq!(
            anomaly,
            Some(FileAnomaly::PathMigrated {
                old_path: "/old/path".to_string(),
                new_path: "/new/path".to_string(),
            })
        );
    }

    #[test]
    fn a_renamed_file_is_another_file_not_a_migration() {
        let check = |stored: &str, observed: &str, sesno: i32| {
            check_file_against_state(Some("DESI"), Some(stored), 120, "DESI", observed, sesno)
        };
        let name_changed = |stored: &str, observed: &str| {
            Some(FileAnomaly::NameChanged {
                old_path: stored.to_string(),
                new_path: observed.to_string(),
            })
        };
        for (stored, observed) in [
            (r"D:\ams000\AMS8000_0001", r"E:\moved\ams000\ams8000_0001"),
            ("/p/ams000/ams8000_0001", "/q/ams000/ams8000_0001"),
            (r"D:\ams000\ams7355", r"D:\ams000\ams7355_0001"),
        ] {
            assert!(
                matches!(
                    check(stored, observed, 130),
                    Some(FileAnomaly::PathMigrated { .. })
                ),
                "{stored} → {observed} 应是迁移"
            );
        }
        for (stored, observed) in [
            (r"D:\ams000\ams8000_0001", r"D:\ams000\zdj8000_0001"),
            (r"D:\ams000\ams8000_0001", r"D:\ams000\ams8000_0002"),
            (r"D:\ams000\ams7355_0001", r"D:\ams000\ams7355"),
            (r"D:\ams000\ams8000_0001", r"D:\ams000\ams8001_0001"),
            (r"D:\ams000\amssys", r"D:\ams000\zdjsys"),
        ] {
            assert_eq!(check(stored, observed, 130), name_changed(stored, observed));
        }
        assert_eq!(
            check(r"D:\ams000\ams8000_0001", r"D:\ams000\zdj8000_0001", 80),
            name_changed(r"D:\ams000\ams8000_0001", r"D:\ams000\zdj8000_0001")
        );
    }

    #[test]
    fn db_type_change_is_blocked() {
        let anomaly = check_file_against_state(
            Some("DESI"),
            Some("/old/path"),
            120,
            "CATA",
            "/new/path",
            130,
        );
        assert_eq!(
            anomaly,
            Some(FileAnomaly::TypeChanged {
                stored_db_type: "DESI".to_string(),
                observed_db_type: "CATA".to_string(),
            })
        );
    }

    #[test]
    fn normal_file_reports_no_anomaly() {
        let anomaly = check_file_against_state(
            Some("DESI"),
            Some("/p/desi_1"),
            120,
            "DESI",
            "/p/desi_1",
            130,
        );
        assert_eq!(anomaly, None);
    }

    #[test]
    fn escape_handles_windows_paths_and_quotes() {
        assert_eq!(
            escape_surql_str(r"C:\proj\d'esi"),
            r"C:\\proj\\d\'esi".to_string()
        );
    }

    #[test]
    fn every_blocking_anomaly_says_why_and_only_those() {
        let cases = [
            FileAnomaly::Rollback {
                file_latest_sesno: 80,
                applied_sesno: 120,
                file_latest_sesno_time: None,
                applied_sesno_time: None,
            },
            FileAnomaly::PathMigrated {
                old_path: "/old".into(),
                new_path: "/new".into(),
            },
            FileAnomaly::TypeChanged {
                stored_db_type: "DESI".into(),
                observed_db_type: "SYST".into(),
            },
            FileAnomaly::Duplicate {
                paths: vec!["/a".into(), "/b".into()],
            },
            FileAnomaly::Missing {
                path: "/gone".into(),
            },
            FileAnomaly::NameChanged {
                old_path: "/p/ams8000_0001".into(),
                new_path: "/p/zdj8000_0001".into(),
            },
        ];
        for anomaly in &cases {
            assert_eq!(
                anomaly.block_reason().is_some(),
                anomaly.blocks(),
                "{anomaly:?}：阻断与理由必须同时有或同时无"
            );
        }
    }

    #[test]
    fn the_rollback_reason_matches_the_published_receipt_wording() {
        let with_times = FileAnomaly::Rollback {
            file_latest_sesno: 812,
            applied_sesno: 1005,
            file_latest_sesno_time: Some("2026-07-01T10:00:00+08:00".into()),
            applied_sesno_time: Some("2026-08-05T18:24:00+08:00".into()),
        }
        .block_reason()
        .expect("回退是阻断类异常");
        assert_eq!(
            with_times,
            "文件回退或被替换（file_latest_sesno=812 < applied_sesno=1005），已阻断"
        );
        let without_times = FileAnomaly::Rollback {
            file_latest_sesno: 812,
            applied_sesno: 1005,
            file_latest_sesno_time: None,
            applied_sesno_time: None,
        }
        .block_reason()
        .expect("回退是阻断类异常");
        assert_eq!(with_times, without_times, "诊断串与时刻无关");
    }

    #[test]
    fn the_pure_verdict_leaves_both_rollback_times_to_the_caller() {
        let anomaly = check_file_against_state(
            Some("DESI"),
            Some("/p/desi_1"),
            1005,
            "DESI",
            "/p/desi_1",
            812,
        );
        assert_eq!(
            anomaly,
            Some(FileAnomaly::Rollback {
                file_latest_sesno: 812,
                applied_sesno: 1005,
                file_latest_sesno_time: None,
                applied_sesno_time: None,
            })
        );
    }

    #[test]
    fn an_unregistered_dbnum_yields_a_clean_verdict() {
        let verdict = ScanVerdict {
            prior: None,
            anomaly: None,
        };
        assert_eq!(verdict.applied_sesno(), 0);
        assert_eq!(verdict.previous_file_latest_sesno(), 0);
        assert!(!verdict.blocked());
        assert!(verdict.block_reason().is_none());
    }

    #[test]
    fn a_migrated_path_does_not_block_the_batch() {
        let verdict = ScanVerdict {
            prior: Some(DbnumState {
                dbnum: 8000,
                db_type: "DESI".into(),
                file_path: "/old/desi_1".into(),
                file_latest_sesno: 120,
                applied_sesno: 120,
                initialized: true,
                ..Default::default()
            }),
            anomaly: Some(FileAnomaly::PathMigrated {
                old_path: "/old/desi_1".into(),
                new_path: "/new/desi_1".into(),
            }),
        };
        assert_eq!(verdict.applied_sesno(), 120);
        assert_eq!(verdict.previous_file_latest_sesno(), 120);
        assert!(!verdict.blocked());
        assert!(verdict.block_reason().is_none());
    }

    #[tokio::test]
    async fn partial_initialization_never_inherits_legacy_watermarks() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("partial_init").use_db("test").await.unwrap();
        db.query(
            "CREATE dbnum_watermark:7997 SET sesno=105; CREATE dbnum_watermark:8000 SET sesno=12;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        db.query(render_legacy_applied_migration(&[7997]))
            .await
            .unwrap()
            .check()
            .unwrap();
        let mut result = db
            .query("SELECT applied_sesno FROM dbnum_watermark:7997; SELECT applied_sesno FROM dbnum_watermark:8000;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let held: Vec<serde_json::Value> = result.take(0).unwrap();
        let normal: Vec<serde_json::Value> = result.take(1).unwrap();
        assert!(held[0]["applied_sesno"].is_null());
        assert_eq!(normal[0]["applied_sesno"], 12);
        assert_eq!(
            resolve_initializing_applied(true, Some((None, Some(105)))),
            None
        );
        assert_eq!(resolve_initializing_applied(true, None), None);
        assert_eq!(
            resolve_initializing_applied(true, Some((Some(112), Some(105)))),
            Some(112)
        );
        assert_eq!(
            resolve_initializing_applied(false, Some((None, Some(105)))),
            Some(105)
        );
        let (seedable, held) = partition_seedable(
            vec![
                DatabaseWatermark {
                    dbnum: 7997,
                    sesno: 105,
                },
                DatabaseWatermark {
                    dbnum: 8000,
                    sesno: 12,
                },
            ],
            &BTreeSet::from([7997]),
        );
        assert_eq!(seedable.len(), 1);
        assert_eq!(seedable[0].dbnum, 8000);
        assert_eq!(held, vec![7997]);
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct LegacyRow {
        #[serde(default)]
        applied_sesno: Option<i32>,
        #[serde(default)]
        model_sesno: Option<i32>,
        #[serde(default)]
        model_sesno_time: Option<String>,
    }

    async fn legacy_row(db: &Surreal<Any>, dbnum: u32) -> LegacyRow {
        let mut response = db
            .query(format!(
                "SELECT applied_sesno, model_sesno, model_sesno_time \
                 FROM ONLY dbnum_watermark:{dbnum};"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        let row: Option<LegacyRow> = response.take(0).unwrap();
        row.expect("水位行还在")
    }

    #[tokio::test]
    async fn legacy_libraries_with_a_projection_adopt_the_data_watermark_and_the_rest_do_not() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("legacy_seed").use_db("test").await.unwrap();
        db.query(
            "CREATE pe:24381_1 SET dbnum = 8000, sesno = 26;\
             CREATE inst_relate:24381_1 SET in = pe:24381_1, dbnum = 8000;\
             CREATE dbnum_watermark:8000 SET dbnum = 8000, applied_sesno = 26;\
             CREATE pe:24382_1 SET dbnum = 8001, sesno = 30;\
             CREATE tubi_relate:24382_1 SET in = pe:24382_1;\
             CREATE dbnum_watermark:8001 SET dbnum = 8001, applied_sesno = 30;\
             CREATE pe:24383_1 SET dbnum = 8002, sesno = 12;\
             CREATE dbnum_watermark:8002 SET dbnum = 8002, applied_sesno = 12;\
             CREATE pe:24384_1 SET dbnum = 8003, sesno = 9;\
             CREATE inst_relate:24384_1 SET in = pe:24384_1, dbnum = 8003;\
             CREATE dbnum_watermark:8003 SET dbnum = 8003, applied_sesno = 9, model_sesno = 0;\
             CREATE inst_relate:24385_1 SET dbnum = 8004;\
             CREATE dbnum_watermark:8004 SET dbnum = 8004, applied_sesno = 0;\
             CREATE pe:24386_1 SET dbnum = 8005, sesno = 40;\
             CREATE inst_relate:24386_1 SET in = pe:24386_1, dbnum = 8005;\
             CREATE dbnum_watermark:8005 SET dbnum = 8005, applied_sesno = 40;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let mut seeds = seed_legacy_model_watermarks_on(&db, &[8005]).await.unwrap();
        seeds.sort();
        assert_eq!(
            seeds,
            vec![
                LegacyModelWatermarkSeed::Adopted {
                    dbnum: 8000,
                    sesno: 26
                },
                LegacyModelWatermarkSeed::Adopted {
                    dbnum: 8001,
                    sesno: 30
                },
                LegacyModelWatermarkSeed::DataOnly { dbnum: 8002 },
            ]
        );

        let adopted = legacy_row(&db, 8000).await;
        assert_eq!(adopted.model_sesno, Some(26));
        assert_eq!(
            adopted.model_sesno_time, None,
            "接管不贴时刻：没有哪一条保存盖出它"
        );
        let adopted_via_in = legacy_row(&db, 8001).await;
        assert_eq!(adopted_via_in.model_sesno, Some(30));
        let data_only = legacy_row(&db, 8002).await;
        assert_eq!(
            data_only.model_sesno,
            Some(0),
            "数据在模型无：显式记 0，退出候选集"
        );
        let explicit_zero = legacy_row(&db, 8003).await;
        assert_eq!(explicit_zero.model_sesno, Some(0));
        let never_applied = legacy_row(&db, 8004).await;
        assert_eq!(never_applied.model_sesno, None);
        let protected = legacy_row(&db, 8005).await;
        assert_eq!(protected.model_sesno, None);

        assert!(
            seed_legacy_model_watermarks_on(&db, &[8005])
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(legacy_row(&db, 8000).await, adopted);

        assert_eq!(
            seed_legacy_model_watermarks_on(&db, &[]).await.unwrap(),
            vec![LegacyModelWatermarkSeed::Adopted {
                dbnum: 8005,
                sesno: 40
            }]
        );
        assert_eq!(legacy_row(&db, 8005).await.model_sesno, Some(40));
    }

    #[test]
    fn the_adoption_statement_is_fill_only_and_never_stamps_a_time() {
        let sql = render_legacy_model_watermark_adoption(8000, 26);
        assert!(sql.contains("model_sesno = model_sesno ?? 26"));
        assert!(!sql.contains("math::max"));
        assert!(!sql.contains("model_sesno_time"), "时刻纪律：不贴 {sql}");
        assert!(
            !sql.contains("room_"),
            "库上只剩两枚水位，接管不填房间格 {sql}"
        );

        let zero = render_legacy_model_watermark_data_only(8002);
        assert!(zero.contains("model_sesno = model_sesno ?? 0"));
        assert!(!zero.contains("room_"));
    }

    #[test]
    fn the_seed_lines_stay_silent_when_nothing_happened_and_split_the_two_cases() {
        assert!(legacy_model_watermark_seed_lines(&[]).is_empty());
        let lines = legacy_model_watermark_seed_lines(&[
            LegacyModelWatermarkSeed::Adopted {
                dbnum: 8000,
                sesno: 26,
            },
            LegacyModelWatermarkSeed::DataOnly { dbnum: 8002 },
        ]);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("1 个已有模型投影的库") && lines[0].contains("8000@26"));
        assert!(lines[1].contains("1 个库数据在、模型一行没有") && lines[1].contains("8002"));
    }

    #[tokio::test]
    async fn normalize_stored_file_path_strips_verbatim_and_avoids_false_migration() {
        assert_eq!(
            normalize_stored_file_path(r"\\?\D:\ams\ams7997_0001"),
            r"D:\ams\ams7997_0001"
        );
        assert_eq!(
            normalize_stored_file_path(r"\\?\UNC\srv\share\ams7997_0001"),
            r"\\srv\share\ams7997_0001"
        );
        assert_eq!(
            normalize_stored_file_path(r"\\?\unc\srv\share\ams7997_0001"),
            r"\\srv\share\ams7997_0001"
        );

        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("normalize_path").use_db("test").await.unwrap();
        let obs_verbatim = FileObservation {
            dbnum: 7997,
            project: "AvevaMarineSample".into(),
            db_type: "DESI".into(),
            file_name: "ams7997_0001".into(),
            file_path: r"\\?\D:\ams\ams000\ams7997_0001".into(),
            file_size: 4096,
            file_latest_sesno: 10,
            file_modified_at: None,
        };
        let v1 = classify_scan_on(&db, &obs_verbatim, |_| false, |_, _, _| None)
            .await
            .unwrap();
        assert!(v1.anomaly.is_none());
        record_observation_on(&db, &obs_verbatim, &v1)
            .await
            .unwrap();
        let stored = read_on(&db, 7997, |_| false).await.unwrap().unwrap();
        assert_eq!(stored.file_path, r"D:\ams\ams000\ams7997_0001");

        let obs_plain = FileObservation {
            file_path: r"D:\ams\ams000\ams7997_0001".into(),
            ..obs_verbatim
        };
        let v2 = classify_scan_on(&db, &obs_plain, |_| false, |_, _, _| None)
            .await
            .unwrap();
        assert!(
            v2.anomaly.is_none(),
            "剥离 \\\\?\\ 后后续普通路径不应触发 PathMigrated: {:?}",
            v2.anomaly
        );
    }

    #[tokio::test]
    async fn paused_flag_persists_and_restores_across_cycles_on_mem_db() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("paused_persist").await.unwrap();
        assert!(!restore_persisted_pause_on(&db).await.unwrap());
        set_paused_persistent_on(&db, true).await.unwrap();
        assert!(restore_persisted_pause_on(&db).await.unwrap());
        set_paused_persistent_on(&db, false).await.unwrap();
        assert!(!restore_persisted_pause_on(&db).await.unwrap());
    }

    #[tokio::test]
    async fn watermark_stamp_queries_read_generator_and_catalogue_stamps_from_mem_db() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("watermark_stamps").await.unwrap();
        db.query(
            "CREATE dbnum_watermark:8000 SET dbnum = 8000, model_sesno = 10, model_generator = 'gen-v2', \
             model_catalogue_sessions = [{ dbnum: 7000, session: 50 }, { dbnum: 7000, session: 40 }, { dbnum: 7001, session: 8 }];\
             CREATE dbnum_watermark:8001 SET dbnum = 8001, model_sesno = 5, model_catalogue_sessions = [];\
             CREATE dbnum_watermark:8002 SET dbnum = 8002, model_sesno = 0, model_generator = 'gen-v1';\
             CREATE dbnum_watermark:8003 SET dbnum = 8003, model_sesno = 3, model_catalogue_sessions = NONE;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let generators = stamped_generators_on(&db).await.unwrap();
        assert_eq!(generators.len(), 3, "model_sesno == 0 的 8002 不收入");
        assert_eq!(generators.get(&8000), Some(&Some("gen-v2".to_string())));
        assert_eq!(generators.get(&8001), Some(&None));
        assert_eq!(generators.get(&8003), Some(&None));
        assert!(!generators.contains_key(&8002));

        let cata = library_catalogue_stamps_on(&db).await.unwrap();
        assert_eq!(cata.len(), 1, "忽略空数组 8001 与 NONE 8003");
        let lib8000 = cata.get(&8000).unwrap();
        assert_eq!(lib8000.get(&7000), Some(&40), "同目录多条落款取最小会话");
        assert_eq!(lib8000.get(&7001), Some(&8));
    }
}
