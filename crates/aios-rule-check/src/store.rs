//! 规则校验 CheckRun 与违规项 SurrealDB 持久化层（GitHub #513）。
//!
//! 表与索引定义在 `rs_surreal/rule_check/rule_check_tables.surql`，经 `include_str!` 冻进二进制。
//! 遵循本仓锁定 SurrealDB 2.1.4 fork 的查询约束：
//! - 分页查询一律外包内层子查询 + `id` 平手键，避免复合索引上的 `ORDER BY ... LIMIT ... START` 缺陷；
//! - 计数走 `array::len((SELECT VALUE id ...))`，避免未索引 `AND` + `GROUP ALL` 陷阱；
//! - 所有时间戳以 RFC3339 字符串落库，规避 `type::string(NONE)` 报错；
//! - 所有读/写均提供 `*_on(db, ...)` 入口以便在 `mem://` 上做真实 SurrealDB 实跑测试。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use aios_core::SUL_DB;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use tokio::sync::OnceCell;

use super::attr_rules::{AttrRuleResultJson, AttrViolationJson};
use super::bran_rules::{BranRunAllRuleJson, BranViolationJson};
use crate::types::{DbnumWatermarkSnapshot, ReadinessStatus};
use super::room_rules::{RoomRuleResultJson, RoomViolationJson};
use super::{RuleResultJson, ViolationJson, WitnessJson};

/// 表与索引 DDL 的编译期快照。
pub const RULE_CHECK_SCHEMA_SURQL: &str =
    include_str!("../../../rs_surreal/rule_check/rule_check_tables.surql");

/// 批量写 `rule_check_findings` 时的单批条数，控制单事务大小。
pub const FINDINGS_INSERT_CHUNK_SIZE: usize = 200;
/// 分页上限保护。
pub const MAX_PAGE_LIMIT: usize = 500;
pub const DEFAULT_PAGE_LIMIT: usize = 100;

static RULE_CHECK_SCHEMA_READY: OnceCell<()> = OnceCell::const_new();

/// 确保规则校验表与索引在 `SUL_DB` 上已就位（进程内只跑一次，失败自动重试）。
pub async fn ensure_rule_check_schema() -> Result<()> {
    RULE_CHECK_SCHEMA_READY
        .get_or_try_init(|| apply_rule_check_schema_on(&SUL_DB))
        .await?;
    Ok(())
}

/// 在指定 Surreal 句柄上执行规则校验 DDL（幂等，供测试与首启复用）。
pub async fn apply_rule_check_schema_on(db: &Surreal<Any>) -> Result<()> {
    db.query(RULE_CHECK_SCHEMA_SURQL)
        .await
        .context("apply rule_check_tables.surql")?
        .check()
        .context("check rule_check_tables.surql")?;
    Ok(())
}

/// 一次统一规则校验任务的生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunStatus {
    Queued,
    Running,
    Completed,
    Degraded,
    Failed,
    Cancelled,
}

impl CheckRunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Degraded | Self::Failed | Self::Cancelled
        )
    }
}

/// 可持久化/反序列化的精确表面距 3D 见证点（拥有 `String` method）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredWitnessJson {
    pub source_point: [f32; 3],
    pub target_point: [f32; 3],
    pub intersects: bool,
    pub method: String,
}

impl From<WitnessJson> for StoredWitnessJson {
    fn from(w: WitnessJson) -> Self {
        Self {
            source_point: w.source_point,
            target_point: w.target_point,
            intersects: w.intersects,
            method: w.method.to_string(),
        }
    }
}

/// CheckRun 汇总统计（随主记录一起持久化，避免列表页扫 `rule_check_findings`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunSummary {
    pub total_findings: usize,
    pub rules_run: usize,
    #[serde(default)]
    pub by_engine: BTreeMap<String, usize>,
    #[serde(default)]
    pub by_discipline: BTreeMap<String, usize>,
    #[serde(default)]
    pub by_severity: BTreeMap<String, usize>,
    #[serde(default)]
    pub by_rule: BTreeMap<String, usize>,
    #[serde(default)]
    pub degraded_reasons: Vec<String>,
}

/// 增量规则校验统计（#513 M3-2：`POST /api/v1/rule-check/run-delta`）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeltaRunStats {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_run_id: Option<String>,
    pub changed_count: usize,
    pub seed_count: usize,
    pub dirty_cone_count: usize,
    pub total_spatial_items: usize,
    pub dirty_ratio: f64,
    pub max_search_radius_mm: f32,
    pub fallback_full: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub added: usize,
    pub resolved: usize,
    pub unchanged: usize,
}

/// `rule_check_runs` 表的完整持久化记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckRunRecord {
    pub run_id: String,
    pub project: String,
    pub mdb: String,
    pub namespace: String,
    pub status: CheckRunStatus,
    pub durable: bool,
    #[serde(default)]
    pub engines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Vec<String>>,
    pub precise: bool,
    pub respect_scope: bool,
    pub readiness_status: ReadinessStatus,
    #[serde(default)]
    pub watermarks: Vec<DbnumWatermarkSnapshot>,
    #[serde(default)]
    pub summary: CheckRunSummary,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub rule_pack_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_pack_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_stats: Option<DeltaRunStats>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub elapsed_ms: u64,
}

/// `rule_check_findings` 表的统一违规记录（覆盖 spatial / bran / rooms / attrs 四引擎）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckRunFinding {
    pub run_id: String,
    pub seq: i64,
    pub engine: String,
    pub rule_id: String,
    pub issue: u32,
    pub discipline: String,
    pub severity: String,
    /// 与 #513 M2-1（PR #514）同口径的确定性身份指纹：`v1:<24-hex>`。
    pub fingerprint: String,
    pub source_refno: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_refno: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_num: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_refno: Option<String>,
    #[serde(default)]
    pub highlight_refnos: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_mm: Option<f64>,
    pub accuracy: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub witness: Option<StoredWitnessJson>,
}

aios_core::impl_surreal_value_via_serde!(
    CheckRunStatus,
    CheckRunSummary,
    DeltaRunStats,
    CheckRunRecord,
    CheckRunFinding
);

/// 违规项分页查询过滤条件。
#[derive(Debug, Clone, Default)]
pub struct FindingFilter {
    pub engine: Option<String>,
    pub rule_id: Option<String>,
    pub discipline: Option<String>,
    pub severity: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

impl FindingFilter {
    pub fn normalized_limit(&self) -> usize {
        if self.limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            self.limit.min(MAX_PAGE_LIMIT)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindingPage {
    pub run_id: String,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub items: Vec<CheckRunFinding>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunPage {
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub items: Vec<CheckRunRecord>,
}

// ============================================================================
// 确定性 v1:<24-hex> 指纹（与 #513 M2-1 / PR #514 字节级一致）
// ============================================================================

/// 将 E3D refno 统一规范化为 `a_b`（保留隐式管身前缀 `~`），去除首尾空白。
pub fn normalize_refno_key(raw: &str) -> String {
    raw.trim().replace('/', "_")
}

fn canonical_sorted_refnos(items: &[String]) -> Vec<String> {
    let mut out: Vec<String> = items
        .iter()
        .map(|s| normalize_refno_key(s))
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

fn update_len_str(hasher: &mut Sha256, s: &str) {
    hasher.update((s.len() as u64).to_le_bytes());
    hasher.update(s.as_bytes());
}

fn update_len_slice(hasher: &mut Sha256, items: &[String]) {
    hasher.update((items.len() as u64).to_le_bytes());
    for item in items {
        update_len_str(hasher, item);
    }
}

fn format_v1_digest(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(3 + 24);
    out.push_str("v1:");
    for b in &digest[..12] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn hash_collision_salt(base: &[u8; 32], occ: usize) -> [u8; 32] {
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1-occ");
    h.update(base);
    h.update((occ as u64).to_le_bytes());
    h.finalize().into()
}

fn assign_salted_fingerprints<T>(
    items: &[T],
    mut base_hash_fn: impl FnMut(&T) -> [u8; 32],
    mut tie_fn: impl FnMut(&T) -> String,
) -> Vec<String> {
    let mut out = vec![String::new(); items.len()];
    let mut groups: BTreeMap<[u8; 32], Vec<usize>> = BTreeMap::new();
    for (idx, item) in items.iter().enumerate() {
        groups.entry(base_hash_fn(item)).or_default().push(idx);
    }
    for (base, mut indices) in groups {
        if indices.len() == 1 {
            out[indices[0]] = format_v1_digest(&base);
            continue;
        }
        let mut keyed: Vec<(String, usize)> = indices
            .drain(..)
            .map(|idx| (tie_fn(&items[idx]), idx))
            .collect();
        keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (occ, (_, idx)) in keyed.into_iter().enumerate() {
            out[idx] = if occ == 0 {
                format_v1_digest(&base)
            } else {
                format_v1_digest(&hash_collision_salt(&base, occ))
            };
        }
    }
    out
}

fn spatial_base_digest(rule_id: &str, v: &ViolationJson) -> [u8; 32] {
    let a = normalize_refno_key(&v.source.refno.to_pdms_str());
    let b = normalize_refno_key(&v.target.refno.to_pdms_str());
    let (p1, p2) = if a <= b { (a, b) } else { (b, a) };
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "spatial");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &p1);
    update_len_str(&mut h, &p2);
    h.finalize().into()
}

fn bran_base_digest(rule_id: &str, branch_refno: &str, v: &BranViolationJson) -> [u8; 32] {
    let branch = normalize_refno_key(branch_refno);
    let src = normalize_refno_key(&v.source.refno);
    let tgt = normalize_refno_key(&v.target.refno);
    let sw = v.source.weld_number.as_deref().unwrap_or("").trim();
    let tw = v.target.weld_number.as_deref().unwrap_or("").trim();
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "bran");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &branch);
    update_len_str(&mut h, &src);
    update_len_str(&mut h, &tgt);
    update_len_str(&mut h, sw);
    update_len_str(&mut h, tw);
    h.finalize().into()
}

fn room_base_digest(rule_id: &str, v: &RoomViolationJson) -> [u8; 32] {
    let room = v.room_num.trim().to_ascii_uppercase();
    let src = canonical_sorted_refnos(&v.source_refnos);
    let tgt = canonical_sorted_refnos(&v.target_refnos);
    let (s1, s2) = if src <= tgt { (&src, &tgt) } else { (&tgt, &src) };
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "rooms");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &room);
    update_len_slice(&mut h, s1);
    update_len_slice(&mut h, s2);
    h.finalize().into()
}

fn attr_base_digest(rule_id: &str, v: &AttrViolationJson) -> [u8; 32] {
    let src = normalize_refno_key(&v.source_refno);
    let tgt = if rule_id == "elec-013" {
        String::new()
    } else {
        v.target_refno
            .as_deref()
            .map(normalize_refno_key)
            .unwrap_or_default()
    };
    let room = v
        .room_num
        .as_deref()
        .map(|r| r.trim().to_ascii_uppercase())
        .unwrap_or_default();
    let color = v.highlight_color.unwrap_or("");
    let mut h = Sha256::new();
    update_len_str(&mut h, "v1");
    update_len_str(&mut h, "attrs");
    update_len_str(&mut h, rule_id);
    update_len_str(&mut h, &src);
    update_len_str(&mut h, &tgt);
    update_len_str(&mut h, &room);
    update_len_str(&mut h, color);
    h.finalize().into()
}

/// 将空间净距引擎结果归一化为 [`CheckRunFinding`] 列表。
pub fn normalize_spatial_results(
    run_id: &str,
    results: &[RuleResultJson],
    next_seq: &mut i64,
) -> Vec<CheckRunFinding> {
    let mut out = Vec::new();
    for rule in results {
        let fps = assign_salted_fingerprints(
            &rule.violations,
            |v| spatial_base_digest(rule.id, v),
            |v| {
                format!(
                    "{}:{}:{:016x}:{}",
                    normalize_refno_key(&v.source.refno.to_pdms_str()),
                    normalize_refno_key(&v.target.refno.to_pdms_str()),
                    v.threshold_mm.to_bits(),
                    v.accuracy
                )
            },
        );
        for (v, fp) in rule.violations.iter().zip(fps) {
            let src = v.source.refno.to_pdms_str();
            let tgt = v.target.refno.to_pdms_str();
            let seq = *next_seq;
            *next_seq += 1;
            let detail = format!(
                "{}（{}）与 {}（{}）实测 {:.1} mm，要求 {}（口径 {}）",
                src,
                v.source.noun,
                tgt,
                v.target.noun,
                v.measured_mm,
                rule.requirement,
                v.accuracy
            );
            out.push(CheckRunFinding {
                run_id: run_id.to_string(),
                seq,
                engine: "spatial".to_string(),
                rule_id: rule.id.to_string(),
                issue: rule.issue,
                discipline: rule.discipline.to_string(),
                severity: "error".to_string(),
                fingerprint: fp,
                source_refno: src,
                target_refno: Some(tgt),
                room_num: None,
                branch_refno: None,
                highlight_refnos: v.highlight_refnos.clone(),
                measured_mm: Some(f64::from(v.measured_mm)),
                threshold_mm: Some(v.threshold_mm),
                accuracy: v.accuracy.to_string(),
                detail,
                witness: v.witness.map(StoredWitnessJson::from),
            });
        }
    }
    out
}

/// 将 BRAN 全项目汇总结果归一化为 [`CheckRunFinding`] 列表。
pub fn normalize_bran_results(
    run_id: &str,
    results: &[BranRunAllRuleJson],
    next_seq: &mut i64,
) -> Vec<CheckRunFinding> {
    let mut out = Vec::new();
    for rule in results {
        let fps = assign_salted_fingerprints(
            &rule.violations,
            |item| bran_base_digest(rule.id, &item.branch_refno, &item.violation),
            |item| {
                let v = &item.violation;
                format!(
                    "{}:{}:{}:{}:{}:{:016x}",
                    normalize_refno_key(&v.source.refno),
                    v.source.order,
                    normalize_refno_key(&v.target.refno),
                    v.target.order,
                    v.severity.unwrap_or(""),
                    v.threshold_mm.to_bits()
                )
            },
        );
        for (item, fp) in rule.violations.iter().zip(fps) {
            let v = &item.violation;
            let seq = *next_seq;
            *next_seq += 1;
            out.push(CheckRunFinding {
                run_id: run_id.to_string(),
                seq,
                engine: "bran".to_string(),
                rule_id: rule.id.to_string(),
                issue: rule.issue,
                discipline: rule.discipline.to_string(),
                severity: v.severity.unwrap_or("error").to_string(),
                fingerprint: fp,
                source_refno: v.source.refno.clone(),
                target_refno: Some(v.target.refno.clone()),
                room_num: None,
                branch_refno: Some(item.branch_refno.clone()),
                highlight_refnos: v.highlight_refnos.clone(),
                measured_mm: Some(v.measured_mm),
                threshold_mm: Some(v.threshold_mm),
                accuracy: "topology".to_string(),
                detail: v.detail.clone(),
                witness: None,
            });
        }
    }
    out
}

/// 将房间语义规则结果归一化为 [`CheckRunFinding`] 列表。
pub fn normalize_room_results(
    run_id: &str,
    results: &[RoomRuleResultJson],
    next_seq: &mut i64,
) -> Vec<CheckRunFinding> {
    let mut out = Vec::new();
    for rule in results {
        let fps = assign_salted_fingerprints(
            &rule.violations,
            |v| room_base_digest(rule.id, v),
            |v| {
                let src = canonical_sorted_refnos(&v.source_refnos).join(",");
                let tgt = canonical_sorted_refnos(&v.target_refnos).join(",");
                format!(
                    "{}:{src}:{tgt}:{:016x}:{}",
                    v.room_num.trim().to_ascii_uppercase(),
                    v.threshold_mm.to_bits(),
                    v.has_column
                )
            },
        );
        for (v, fp) in rule.violations.iter().zip(fps) {
            let seq = *next_seq;
            *next_seq += 1;
            let src = v
                .source_refnos
                .first()
                .cloned()
                .or_else(|| v.highlight_refnos.first().cloned())
                .unwrap_or_else(|| v.room_num.clone());
            let tgt = v.target_refnos.first().cloned();
            out.push(CheckRunFinding {
                run_id: run_id.to_string(),
                seq,
                engine: "rooms".to_string(),
                rule_id: rule.id.to_string(),
                issue: rule.issue,
                discipline: rule.discipline.to_string(),
                severity: "error".to_string(),
                fingerprint: fp,
                source_refno: src,
                target_refno: tgt,
                room_num: Some(v.room_num.clone()),
                branch_refno: None,
                highlight_refnos: v.highlight_refnos.clone(),
                measured_mm: Some(v.measured_mm),
                threshold_mm: Some(v.threshold_mm),
                accuracy: "room".to_string(),
                detail: v.detail.clone(),
                witness: None,
            });
        }
    }
    out
}

/// 将属性/命名/火灾分区规则结果归一化为 [`CheckRunFinding`] 列表。
pub fn normalize_attr_results(
    run_id: &str,
    results: &[AttrRuleResultJson],
    next_seq: &mut i64,
) -> Vec<CheckRunFinding> {
    let mut out = Vec::new();
    for rule in results {
        let fps = assign_salted_fingerprints(
            &rule.violations,
            |v| attr_base_digest(rule.id, v),
            |v| {
                let tgt = if rule.id == "elec-013" {
                    String::new()
                } else {
                    v.target_refno
                        .as_deref()
                        .map(normalize_refno_key)
                        .unwrap_or_default()
                };
                format!(
                    "{}:{}:{}:{}:{}:{:016x}",
                    normalize_refno_key(&v.source_refno),
                    tgt,
                    v.room_num
                        .as_deref()
                        .map(|r| r.trim().to_ascii_uppercase())
                        .unwrap_or_default(),
                    v.highlight_color.unwrap_or(""),
                    v.source_noun,
                    v.threshold_mm.unwrap_or(0.0).to_bits()
                )
            },
        );
        for (v, fp) in rule.violations.iter().zip(fps) {
            let seq = *next_seq;
            *next_seq += 1;
            out.push(CheckRunFinding {
                run_id: run_id.to_string(),
                seq,
                engine: "attrs".to_string(),
                rule_id: rule.id.to_string(),
                issue: rule.issue,
                discipline: rule.discipline.to_string(),
                severity: "error".to_string(),
                fingerprint: fp,
                source_refno: v.source_refno.clone(),
                target_refno: v.target_refno.clone(),
                room_num: v.room_num.clone(),
                branch_refno: None,
                highlight_refnos: v.highlight_refnos.clone(),
                measured_mm: v.measured_mm,
                threshold_mm: v.threshold_mm,
                accuracy: "attribute".to_string(),
                detail: v.detail.clone(),
                witness: None,
            });
        }
    }
    out
}

/// 根据全量违规列表汇总统计。
pub fn summarize_findings(
    findings: &[CheckRunFinding],
    rules_run: usize,
    degraded_reasons: Vec<String>,
) -> CheckRunSummary {
    let mut summary = CheckRunSummary {
        total_findings: findings.len(),
        rules_run,
        degraded_reasons,
        ..Default::default()
    };
    for f in findings {
        *summary.by_engine.entry(f.engine.clone()).or_default() += 1;
        *summary
            .by_discipline
            .entry(f.discipline.clone())
            .or_default() += 1;
        *summary.by_severity.entry(f.severity.clone()).or_default() += 1;
        *summary.by_rule.entry(f.rule_id.clone()).or_default() += 1;
    }
    summary
}

// ============================================================================
// SurrealDB CRUD（均提供 `*_on` 供 `mem://` 单测实跑）
// ============================================================================

const RUN_PROJECTION: &str = "run_id, project, mdb, namespace, status, durable, engines, rules, \
    scope, precise, respect_scope, readiness_status, watermarks, summary, warnings, error, \
    rule_pack_revision, rule_pack_checksum, parent_run_id, delta_stats, created_at, started_at, \
    finished_at, elapsed_ms";

const FINDING_PROJECTION: &str = "run_id, seq, engine, rule_id, issue, discipline, severity, \
    fingerprint, source_refno, target_refno, room_num, branch_refno, highlight_refnos, \
    measured_mm, threshold_mm, accuracy, detail, witness";

pub async fn create_run(record: &CheckRunRecord) -> Result<()> {
    ensure_rule_check_schema().await?;
    create_run_on(&SUL_DB, record).await
}

pub async fn create_run_on(db: &Surreal<Any>, record: &CheckRunRecord) -> Result<()> {
    db.query("CREATE rule_check_runs CONTENT $record;")
        .bind(("record", record.clone()))
        .await
        .context("create rule_check_runs record")?
        .check()
        .context("check create rule_check_runs record")?;
    Ok(())
}

pub async fn update_run_if_active(record: &CheckRunRecord) -> Result<bool> {
    ensure_rule_check_schema().await?;
    update_run_if_active_on(&SUL_DB, record).await
}

/// 仅当数据库中的记录仍处于 `queued` / `running` 态时才更新（防止异步任务覆盖并发 `cancel` 落下的终态）。
pub async fn update_run_if_active_on(
    db: &Surreal<Any>,
    record: &CheckRunRecord,
) -> Result<bool> {
    let mut response = db
        .query(
            "UPDATE rule_check_runs SET \
                status = $status, \
                summary = $summary, \
                warnings = $warnings, \
                error = $error, \
                rule_pack_revision = $rule_pack_revision, \
                rule_pack_checksum = $rule_pack_checksum, \
                parent_run_id = $parent_run_id, \
                delta_stats = $delta_stats, \
                started_at = $started_at, \
                finished_at = $finished_at, \
                elapsed_ms = $elapsed_ms \
             WHERE run_id = $run_id AND status IN ['queued', 'running'] \
             RETURN VALUE run_id;",
        )
        .bind(("run_id", record.run_id.clone()))
        .bind(("status", record.status))
        .bind(("summary", record.summary.clone()))
        .bind(("warnings", record.warnings.clone()))
        .bind(("error", record.error.clone()))
        .bind(("rule_pack_revision", record.rule_pack_revision))
        .bind(("rule_pack_checksum", record.rule_pack_checksum.clone()))
        .bind(("parent_run_id", record.parent_run_id.clone()))
        .bind(("delta_stats", record.delta_stats.clone()))
        .bind(("started_at", record.started_at.clone()))
        .bind(("finished_at", record.finished_at.clone()))
        .bind(("elapsed_ms", record.elapsed_ms))
        .await
        .context("update active rule_check_runs record")?
        .check()
        .context("check update active rule_check_runs record")?;
    let updated: Vec<String> = response
        .take(0)
        .context("decode update active rule_check_runs result")?;
    Ok(!updated.is_empty())
}

pub async fn delete_findings_for_run(run_id: &str) -> Result<()> {
    ensure_rule_check_schema().await?;
    delete_findings_for_run_on(&SUL_DB, run_id).await
}

pub async fn delete_findings_for_run_on(db: &Surreal<Any>, run_id: &str) -> Result<()> {
    db.query("DELETE rule_check_findings WHERE run_id = $run_id;")
        .bind(("run_id", run_id.to_string()))
        .await
        .context("delete rule_check_findings for run")?
        .check()
        .context("check delete rule_check_findings for run")?;
    Ok(())
}

pub async fn get_run(run_id: &str) -> Result<Option<CheckRunRecord>> {
    ensure_rule_check_schema().await?;
    get_run_on(&SUL_DB, run_id).await
}

pub async fn get_run_on(db: &Surreal<Any>, run_id: &str) -> Result<Option<CheckRunRecord>> {
    let sql = format!("SELECT {RUN_PROJECTION} FROM rule_check_runs WHERE run_id = $run_id LIMIT 1;");
    let mut response = db
        .query(sql)
        .bind(("run_id", run_id.to_string()))
        .await
        .context("select rule_check_runs by run_id")?
        .check()
        .context("check select rule_check_runs by run_id")?;
    let rows: Vec<CheckRunRecord> = response.take(0).context("decode CheckRunRecord")?;
    Ok(rows.into_iter().next())
}

pub async fn list_runs(limit: usize, offset: usize) -> Result<RunPage> {
    ensure_rule_check_schema().await?;
    list_runs_on(&SUL_DB, limit, offset).await
}

pub async fn list_runs_on(db: &Surreal<Any>, limit: usize, offset: usize) -> Result<RunPage> {
    let lim = if limit == 0 {
        DEFAULT_PAGE_LIMIT
    } else {
        limit.min(MAX_PAGE_LIMIT)
    };
    let count_sql = "RETURN array::len((SELECT VALUE id FROM rule_check_runs));";
    let Ok(offset_i64) = i64::try_from(offset) else {
        let mut resp = db
            .query(count_sql)
            .await
            .context("count rule_check_runs")?
            .check()
            .context("check count rule_check_runs")?;
        let total: usize = resp
            .take::<Option<usize>>(0)
            .context("decode rule_check_runs total")?
            .unwrap_or(0);
        return Ok(RunPage {
            total,
            limit: lim,
            offset,
            items: Vec::new(),
        });
    };
    let page_sql = format!(
        "SELECT * FROM (\
            SELECT id, {RUN_PROJECTION} FROM rule_check_runs\
         ) ORDER BY created_at DESC, id DESC LIMIT $limit START $offset;"
    );
    let mut response = db
        .query(format!("{count_sql}\n{page_sql}"))
        .bind(("limit", lim as i64))
        .bind(("offset", offset_i64))
        .await
        .context("list rule_check_runs")?
        .check()
        .context("check list rule_check_runs")?;
    let total: usize = response
        .take::<Option<usize>>(0)
        .context("decode rule_check_runs total")?
        .unwrap_or(0);
    let items: Vec<CheckRunRecord> = response.take(1).context("decode rule_check_runs page")?;
    Ok(RunPage {
        total,
        limit: lim,
        offset,
        items,
    })
}

pub async fn insert_findings_batch(findings: &[CheckRunFinding]) -> Result<()> {
    ensure_rule_check_schema().await?;
    insert_findings_batch_on(&SUL_DB, findings).await
}

pub async fn insert_findings_batch_on(
    db: &Surreal<Any>,
    findings: &[CheckRunFinding],
) -> Result<()> {
    if findings.is_empty() {
        return Ok(());
    }
    for chunk in findings.chunks(FINDINGS_INSERT_CHUNK_SIZE) {
        let batch: Vec<CheckRunFinding> = chunk.to_vec();
        db.query("INSERT INTO rule_check_findings $rows;")
            .bind(("rows", batch))
            .await
            .context("insert rule_check_findings chunk")?
            .check()
            .context("check insert rule_check_findings chunk")?;
    }
    Ok(())
}

pub async fn query_findings(run_id: &str, filter: &FindingFilter) -> Result<FindingPage> {
    ensure_rule_check_schema().await?;
    query_findings_on(&SUL_DB, run_id, filter).await
}

pub async fn get_finding_by_seq(run_id: &str, seq: i64) -> Result<Option<CheckRunFinding>> {
    ensure_rule_check_schema().await?;
    get_finding_by_seq_on(&SUL_DB, run_id, seq).await
}

pub async fn get_finding_by_seq_on(
    db: &Surreal<Any>,
    run_id: &str,
    seq: i64,
) -> Result<Option<CheckRunFinding>> {
    let sql = format!(
        "SELECT {FINDING_PROJECTION} FROM rule_check_findings \
         WHERE run_id = $run_id AND seq = $seq LIMIT 1;"
    );
    let mut resp = db
        .query(sql)
        .bind(("run_id", run_id.to_string()))
        .bind(("seq", seq))
        .await
        .context("select single rule_check_finding")?
        .check()
        .context("check select single rule_check_finding")?;
    let rows: Vec<CheckRunFinding> = resp.take(0).context("decode CheckRunFinding")?;
    Ok(rows.into_iter().next())
}

/// 读取最近一次已结束（`completed` 或 `degraded`）的 CheckRun（供校审域 `aux-data` 回填规则违规）。
pub async fn latest_finished_run_on(db: &Surreal<Any>) -> Result<Option<CheckRunRecord>> {
    let sql = format!(
        "SELECT * FROM (\
            SELECT id, {RUN_PROJECTION} FROM rule_check_runs \
            WHERE status IN ['completed', 'degraded']\
         ) ORDER BY created_at DESC, id DESC LIMIT 1;"
    );
    let mut resp = db
        .query(sql)
        .await
        .context("select latest finished rule_check_runs")?
        .check()
        .context("check select latest finished rule_check_runs")?;
    let rows: Vec<CheckRunRecord> = resp.take(0).context("decode latest CheckRunRecord")?;
    Ok(rows.into_iter().next())
}

/// 读取指定 `(project, mdb, namespace)` 最近一次 `completed` 的 CheckRun（供增量重算解析默认基线，防跨 MDB/namespace 串库）。
pub async fn latest_completed_run_for_identity(
    project: &str,
    mdb: &str,
    namespace: &str,
) -> Result<Option<CheckRunRecord>> {
    ensure_rule_check_schema().await?;
    latest_completed_run_for_identity_on(&SUL_DB, project, mdb, namespace).await
}

pub async fn latest_completed_run_for_identity_on(
    db: &Surreal<Any>,
    project: &str,
    mdb: &str,
    namespace: &str,
) -> Result<Option<CheckRunRecord>> {
    let sql = format!(
        "SELECT * FROM (\
            SELECT id, {RUN_PROJECTION} FROM rule_check_runs \
            WHERE project = $project AND mdb = $mdb AND namespace = $namespace AND status = 'completed'\
         ) ORDER BY created_at DESC, id DESC LIMIT 1;"
    );
    let mut resp = db
        .query(sql)
        .bind(("project", project.trim().to_string()))
        .bind(("mdb", mdb.trim().to_string()))
        .bind(("namespace", namespace.trim().to_string()))
        .await
        .context("select latest completed rule_check_runs for identity")?
        .check()
        .context("check select latest completed rule_check_runs for identity")?;
    let rows: Vec<CheckRunRecord> = resp.take(0).context("decode latest CheckRunRecord")?;
    Ok(rows.into_iter().next())
}

/// 分页拉取某次 CheckRun 的全部违规项（按 `seq` 升序，不做 5,000 硬截断）。
pub async fn list_all_findings_for_run(run_id: &str) -> Result<Vec<CheckRunFinding>> {
    ensure_rule_check_schema().await?;
    list_all_findings_for_run_on(&SUL_DB, run_id).await
}

/// 分页拉取某次 CheckRun 的全部违规项（按 `seq` 升序，不做 5,000 硬截断，供 `aux-data` 与增量合并全量读取）。
pub async fn list_all_findings_for_run_on(
    db: &Surreal<Any>,
    run_id: &str,
) -> Result<Vec<CheckRunFinding>> {
    const CHUNK: usize = 2_000;
    let sql = format!(
        "SELECT * FROM (\
            SELECT id, {FINDING_PROJECTION} FROM rule_check_findings WHERE run_id = $run_id\
         ) ORDER BY seq ASC, id ASC LIMIT $limit START $offset;"
    );
    let mut all = Vec::new();
    let mut offset: usize = 0;
    loop {
        let mut resp = db
            .query(&sql)
            .bind(("run_id", run_id.to_string()))
            .bind(("limit", CHUNK as i64))
            .bind(("offset", offset as i64))
            .await
            .context("list all findings chunk for run")?
            .check()
            .context("check list all findings chunk for run")?;
        let batch: Vec<CheckRunFinding> = resp.take(0).context("decode CheckRunFinding chunk")?;
        let count = batch.len();
        all.extend(batch);
        if count < CHUNK {
            break;
        }
        offset += count;
    }
    Ok(all)
}

pub async fn query_findings_on(
    db: &Surreal<Any>,
    run_id: &str,
    filter: &FindingFilter,
) -> Result<FindingPage> {
    let limit = filter.normalized_limit();
    let mut clauses = vec!["run_id = $run_id"];
    if filter.engine.is_some() {
        clauses.push("engine = $engine");
    }
    if filter.rule_id.is_some() {
        clauses.push("rule_id = $rule_id");
    }
    if filter.discipline.is_some() {
        clauses.push("discipline = $discipline");
    }
    if filter.severity.is_some() {
        clauses.push("severity = $severity");
    }
    let where_clause = clauses.join(" AND ");
    let count_sql = format!(
        "RETURN array::len((SELECT VALUE id FROM rule_check_findings WHERE {where_clause}));"
    );
    let Ok(offset_i64) = i64::try_from(filter.offset) else {
        let mut q = db
            .query(count_sql)
            .bind(("run_id", run_id.to_string()));
        if let Some(engine) = &filter.engine {
            q = q.bind(("engine", engine.clone()));
        }
        if let Some(rule_id) = &filter.rule_id {
            q = q.bind(("rule_id", rule_id.clone()));
        }
        if let Some(discipline) = &filter.discipline {
            q = q.bind(("discipline", discipline.clone()));
        }
        if let Some(severity) = &filter.severity {
            q = q.bind(("severity", severity.clone()));
        }
        let mut resp = q
            .await
            .context("count rule_check_findings")?
            .check()
            .context("check count rule_check_findings")?;
        let total: usize = resp
            .take::<Option<usize>>(0)
            .context("decode findings total")?
            .unwrap_or(0);
        return Ok(FindingPage {
            run_id: run_id.to_string(),
            total,
            limit,
            offset: filter.offset,
            items: Vec::new(),
        });
    };
    let page_sql = format!(
        "SELECT * FROM (\
            SELECT id, {FINDING_PROJECTION} FROM rule_check_findings WHERE {where_clause}\
         ) ORDER BY seq ASC, id ASC LIMIT $limit START $offset;"
    );

    let mut q = db
        .query(format!("{count_sql}\n{page_sql}"))
        .bind(("run_id", run_id.to_string()))
        .bind(("limit", limit as i64))
        .bind(("offset", offset_i64));
    if let Some(engine) = &filter.engine {
        q = q.bind(("engine", engine.clone()));
    }
    if let Some(rule_id) = &filter.rule_id {
        q = q.bind(("rule_id", rule_id.clone()));
    }
    if let Some(discipline) = &filter.discipline {
        q = q.bind(("discipline", discipline.clone()));
    }
    if let Some(severity) = &filter.severity {
        q = q.bind(("severity", severity.clone()));
    }

    let mut response = q
        .await
        .context("query rule_check_findings")?
        .check()
        .context("check query rule_check_findings")?;
    let total: usize = response
        .take::<Option<usize>>(0)
        .context("decode findings total")?
        .unwrap_or(0);
    let items: Vec<CheckRunFinding> = response.take(1).context("decode findings page")?;
    Ok(FindingPage {
        run_id: run_id.to_string(),
        total,
        limit,
        offset: filter.offset,
        items,
    })
}

/// 尝试将处于 `queued` 或 `running` 态的任务原子地标记为 `cancelled`。
/// 返回更新后的记录与是否本次调用完成了状态跃迁（基于 `RETURN VALUE run_id` 原子判定）。
pub async fn mark_cancelled_if_active_on(
    db: &Surreal<Any>,
    run_id: &str,
    finished_at: &str,
    reason: &str,
) -> Result<Option<(CheckRunRecord, bool)>> {
    let Some(existing) = get_run_on(db, run_id).await? else {
        return Ok(None);
    };
    if existing.status.is_terminal() {
        return Ok(Some((existing, false)));
    }
    let mut response = db
        .query(
            "UPDATE rule_check_runs SET status = $status, finished_at = $finished_at, error = $error \
             WHERE run_id = $run_id AND status IN ['queued', 'running'] \
             RETURN VALUE run_id;",
        )
        .bind(("run_id", run_id.to_string()))
        .bind(("status", CheckRunStatus::Cancelled))
        .bind(("finished_at", finished_at.to_string()))
        .bind(("error", reason.to_string()))
        .await
        .context("cancel active rule_check_runs")?
        .check()
        .context("check cancel active rule_check_runs")?;
    let updated_ids: Vec<String> = response
        .take(0)
        .context("decode cancel active rule_check_runs result")?;
    let transitioned = !updated_ids.is_empty();
    let refreshed = get_run_on(db, run_id)
        .await?
        .ok_or_else(|| anyhow!("rule_check_runs record vanished for {run_id}"))?;
    Ok(Some((refreshed, transitioned)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;
    use surrealdb::engine::any::connect;

    async fn fresh_mem_db(label: &str) -> Surreal<Any> {
        let db = connect("mem://").await.expect("mem surrealdb");
        db.use_ns("rule_check_test").use_db(label).await.unwrap();
        apply_rule_check_schema_on(&db)
            .await
            .expect("apply schema on mem://");
        db
    }

    fn sample_run(run_id: &str, created_at: &str, status: CheckRunStatus) -> CheckRunRecord {
        CheckRunRecord {
            run_id: run_id.to_string(),
            project: "AMS".to_string(),
            mdb: "/ALL".to_string(),
            namespace: "1516".to_string(),
            status,
            durable: true,
            engines: vec!["spatial".to_string(), "bran".to_string()],
            rules: None,
            scope: None,
            precise: true,
            respect_scope: false,
            readiness_status: ReadinessStatus::Passed,
            watermarks: vec![DbnumWatermarkSnapshot {
                dbnum: 7997,
                owner_project: "AMS".to_string(),
                db_type: "DESI".to_string(),
                initialized: true,
                applied_sesno: 12,
                model_sesno: 12,
                file_latest_sesno: 12,
                write_status: Some("finished".to_string()),
            }],
            summary: CheckRunSummary::default(),
            warnings: Vec::new(),
            error: None,
            rule_pack_revision: 0,
            rule_pack_checksum: None,
            parent_run_id: None,
            delta_stats: None,
            created_at: created_at.to_string(),
            started_at: None,
            finished_at: None,
            elapsed_ms: 0,
        }
    }

    #[tokio::test]
    async fn schema_applies_idempotently_and_enforces_unique_run_id() {
        let db = fresh_mem_db("schema_unique").await;
        // 二次执行 DDL 幂等通过
        apply_rule_check_schema_on(&db)
            .await
            .expect("idempotent schema re-apply");

        let run = sample_run("rc-1", "2026-12-04T08:00:00Z", CheckRunStatus::Queued);
        create_run_on(&db, &run).await.expect("first insert");

        let dup = create_run_on(&db, &run).await;
        assert!(
            dup.is_err(),
            "UNIQUE index idx_rule_check_runs_run_id must reject duplicate run_id"
        );
    }

    #[tokio::test]
    async fn findings_batch_insert_filtered_pagination_and_total_count_work_on_surreal_2_1_4() {
        let db = fresh_mem_db("findings_page").await;
        let run = sample_run("rc-page", "2026-12-04T08:01:00Z", CheckRunStatus::Running);
        create_run_on(&db, &run).await.unwrap();

        let findings: Vec<CheckRunFinding> = (0..7)
            .map(|i| CheckRunFinding {
                run_id: "rc-page".to_string(),
                seq: i,
                engine: if i % 2 == 0 { "spatial" } else { "bran" }.to_string(),
                rule_id: if i % 2 == 0 { "layout-001" } else { "hyd-007" }.to_string(),
                issue: if i % 2 == 0 { 178 } else { 320 },
                discipline: if i % 2 == 0 { "布置" } else { "水工" }.to_string(),
                severity: if i == 5 { "reminder" } else { "error" }.to_string(),
                fingerprint: format!("v1:{i:024x}"),
                source_refno: format!("7997/{i}"),
                target_refno: Some(format!("7997/{}", i + 100)),
                room_num: None,
                branch_refno: if i % 2 == 1 {
                    Some("7997/999".to_string())
                } else {
                    None
                },
                highlight_refnos: vec![format!("7997/{i}")],
                measured_mm: Some(25.0 + i as f64),
                threshold_mm: Some(100.0),
                accuracy: if i % 2 == 0 { "exact_surface" } else { "topology" }.to_string(),
                detail: format!("finding #{i}"),
                witness: if i == 0 {
                    Some(StoredWitnessJson {
                        source_point: [1.0, 2.0, 3.0],
                        target_point: [4.0, 5.0, 6.0],
                        intersects: false,
                        method: "mesh_surface".to_string(),
                    })
                } else {
                    None
                },
            })
            .collect();
        insert_findings_batch_on(&db, &findings).await.unwrap();

        // 1. 全量分页按 seq 升序
        let p1 = query_findings_on(
            &db,
            "rc-page",
            &FindingFilter {
                limit: 3,
                offset: 0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p1.total, 7);
        assert_eq!(p1.items.len(), 3);
        assert_eq!(
            p1.items.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(p1.items[0].witness.is_some());

        let p2 = query_findings_on(
            &db,
            "rc-page",
            &FindingFilter {
                limit: 3,
                offset: 3,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(p2.total, 7);
        assert_eq!(
            p2.items.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );

        // 2. 复合过滤（engine + rule_id + severity）精确返回 total 和 items
        let filtered = query_findings_on(
            &db,
            "rc-page",
            &FindingFilter {
                engine: Some("bran".to_string()),
                rule_id: Some("hyd-007".to_string()),
                severity: Some("reminder".to_string()),
                limit: 10,
                offset: 0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].seq, 5);
    }

    #[tokio::test]
    async fn list_runs_orders_newest_first_and_cancel_respects_terminal_state() {
        let db = fresh_mem_db("list_cancel").await;
        create_run_on(
            &db,
            &sample_run("rc-old", "2026-12-04T08:00:00Z", CheckRunStatus::Completed),
        )
        .await
        .unwrap();
        create_run_on(
            &db,
            &sample_run("rc-new", "2026-12-04T08:05:00Z", CheckRunStatus::Running),
        )
        .await
        .unwrap();

        let page = list_runs_on(&db, 10, 0).await.unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.items[0].run_id, "rc-new");
        assert_eq!(page.items[1].run_id, "rc-old");

        // 终态不可取消
        let (done_rec, transitioned) = mark_cancelled_if_active_on(
            &db,
            "rc-old",
            "2026-12-04T08:06:00Z",
            "cancelled by user",
        )
        .await
        .unwrap()
        .unwrap();
        assert!(!transitioned);
        assert_eq!(done_rec.status, CheckRunStatus::Completed);

        // 运行中成功转为 cancelled
        let (cancelled_rec, transitioned) = mark_cancelled_if_active_on(
            &db,
            "rc-new",
            "2026-12-04T08:06:00Z",
            "cancelled by user",
        )
        .await
        .unwrap()
        .unwrap();
        assert!(transitioned);
        assert_eq!(cancelled_rec.status, CheckRunStatus::Cancelled);

        // 并发完成写不能把已取消的记录覆盖回 completed
        let mut stale_complete = cancelled_rec.clone();
        stale_complete.status = CheckRunStatus::Completed;
        let overwritten = update_run_if_active_on(&db, &stale_complete).await.unwrap();
        assert!(!overwritten);
        let reloaded = get_run_on(&db, "rc-new").await.unwrap().unwrap();
        assert_eq!(reloaded.status, CheckRunStatus::Cancelled);
    }

    #[test]
    fn spatial_fingerprint_is_v1_24hex_symmetric_and_salts_collisions() {
        use crate::{ItemJson, RuleResultJson, ViolationJson};

        let v1 = ViolationJson {
            source: ItemJson {
                refno: RefU64::from_two_nums(7997, 10),
                noun: "TUBI".to_string(),
            },
            target: ItemJson {
                refno: RefU64::from_two_nums(7997, 20),
                noun: "WALL".to_string(),
            },
            measured_mm: 12.0,
            threshold_mm: 100.0,
            margin_mm: -88.0,
            highlight_refnos: vec!["7997_10".to_string(), "7997_20".to_string()],
            accuracy: "aabb",
            exact_surface_mm: None,
            witness: None,
            copy_named: false,
        };
        let v2_swapped = ViolationJson {
            source: ItemJson {
                refno: RefU64::from_two_nums(7997, 20),
                noun: "WALL".to_string(),
            },
            target: ItemJson {
                refno: RefU64::from_two_nums(7997, 10),
                noun: "TUBI".to_string(),
            },
            measured_mm: 15.0,
            threshold_mm: 100.0,
            margin_mm: -85.0,
            highlight_refnos: vec!["7997_20".to_string(), "7997_10".to_string()],
            accuracy: "exact-surface",
            exact_surface_mm: Some(15.0),
            witness: None,
            copy_named: false,
        };
        // 单条对称性：仅对调 source/target 时基底哈希一致
        assert_eq!(
            spatial_base_digest("layout-001", &v1),
            spatial_base_digest("layout-001", &v2_swapped)
        );
        // 同规则内两条碰撞时自动加盐区分，且全部符合 v1:<24-hex>
        let rr = RuleResultJson {
            id: "layout-001",
            issue: 178,
            discipline: "布置",
            title: "t",
            requirement: "r",
            unit: "mm",
            source_items: 2,
            target_items: 2,
            violation_total: 2,
            violations: vec![v1, v2_swapped],
            truncated: false,
            relation: None,
            precise: None,
        };
        let mut seq = 0;
        let normalized = normalize_spatial_results("rc-fp", &[rr], &mut seq);
        assert_eq!(normalized.len(), 2);
        for f in &normalized {
            assert!(f.fingerprint.starts_with("v1:"));
            assert_eq!(f.fingerprint.len(), 3 + 24);
        }
        assert_ne!(normalized[0].fingerprint, normalized[1].fingerprint);
    }

    #[test]
    fn room_and_attr_fingerprint_tie_breakers_are_invariant_to_detail_drift() {
        let r1 = RoomRuleResultJson {
            id: "elec-b22",
            issue: 250,
            discipline: "电气",
            title: "t",
            requirement: "r",
            unit: "mm",
            rooms_checked: 1,
            violation_total: 2,
            truncated: false,
            violations: vec![
                RoomViolationJson {
                    room_num: "r512".to_string(),
                    source_refnos: vec!["7997/1".to_string()],
                    target_refnos: vec!["7997/2".to_string()],
                    measured_mm: 800.0,
                    threshold_mm: 1000.0,
                    margin_mm: -200.0,
                    has_column: false,
                    highlight_refnos: vec!["7997/1".to_string()],
                    detail: "measured 800.0 mm".to_string(),
                },
                RoomViolationJson {
                    room_num: "R512".to_string(),
                    source_refnos: vec!["7997_1".to_string()],
                    target_refnos: vec!["7997_2".to_string()],
                    measured_mm: 805.0,
                    threshold_mm: 1200.0,
                    margin_mm: -395.0,
                    has_column: true,
                    highlight_refnos: vec!["7997/1".to_string()],
                    detail: "measured 805.0 mm".to_string(),
                },
            ],
        };
        let r1_drifted = RoomRuleResultJson {
            id: "elec-b22",
            issue: 250,
            discipline: "电气",
            title: "t",
            requirement: "r",
            unit: "mm",
            rooms_checked: 1,
            violation_total: 2,
            truncated: false,
            violations: vec![
                RoomViolationJson {
                    room_num: "r512".to_string(),
                    source_refnos: vec!["7997/1".to_string()],
                    target_refnos: vec!["7997/2".to_string()],
                    measured_mm: 801.2,
                    threshold_mm: 1000.0,
                    margin_mm: -198.8,
                    has_column: false,
                    highlight_refnos: vec!["7997/1".to_string()],
                    detail: "completely different detail text 999.9 mm".to_string(),
                },
                RoomViolationJson {
                    room_num: "R512".to_string(),
                    source_refnos: vec!["7997_1".to_string()],
                    target_refnos: vec!["7997_2".to_string()],
                    measured_mm: 806.4,
                    threshold_mm: 1200.0,
                    margin_mm: -393.6,
                    has_column: true,
                    highlight_refnos: vec!["7997/1".to_string()],
                    detail: "another drifted text 000.1 mm".to_string(),
                },
            ],
        };
        let mut seq_a = 0;
        let mut seq_b = 0;
        let out_a = normalize_room_results("rc-a", &[r1], &mut seq_a);
        let out_b = normalize_room_results("rc-b", &[r1_drifted], &mut seq_b);
        assert_eq!(out_a[0].fingerprint, out_b[0].fingerprint);
        assert_eq!(out_a[1].fingerprint, out_b[1].fingerprint);
        assert_ne!(out_a[0].fingerprint, out_a[1].fingerprint);

        // Attr elec-013 ignores target_refno and detail drift
        let attr_a = AttrRuleResultJson {
            id: "elec-013",
            issue: 241,
            discipline: "电气",
            title: "t",
            requirement: "r",
            checked_items: 1,
            violation_total: 1,
            truncated: false,
            violations: vec![AttrViolationJson {
                source_refno: "7997/50".to_string(),
                source_noun: "CTRAY".to_string(),
                target_refno: Some("7997/60".to_string()),
                room_num: None,
                measured_mm: Some(500.0),
                threshold_mm: Some(300.0),
                highlight_color: None,
                highlight_refnos: vec!["7997/50".to_string()],
                detail: "free end 500 mm".to_string(),
            }],
        };
        let attr_b = AttrRuleResultJson {
            id: "elec-013",
            issue: 241,
            discipline: "电气",
            title: "t",
            requirement: "r",
            checked_items: 1,
            violation_total: 1,
            truncated: false,
            violations: vec![AttrViolationJson {
                source_refno: "7997_50".to_string(),
                source_noun: "CTRAY".to_string(),
                target_refno: Some("7997/99".to_string()),
                room_num: None,
                measured_mm: Some(510.0),
                threshold_mm: Some(300.0),
                highlight_color: None,
                highlight_refnos: vec!["7997_50".to_string()],
                detail: "drifted free end 510 mm".to_string(),
            }],
        };
        let mut sa = 0;
        let mut sb = 0;
        let fa = normalize_attr_results("rc-a", &[attr_a], &mut sa);
        let fb = normalize_attr_results("rc-b", &[attr_b], &mut sb);
        assert_eq!(fa[0].fingerprint, fb[0].fingerprint);
    }
}
