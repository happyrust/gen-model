//! 规则校验 CheckRun 与违规项 SurrealDB 持久化层（GitHub #513）。
//! 表与索引定义在 `rs_surreal/rule_check/rule_check_tables.surql`，经 `include_str!` 冻进二进制。
//! 遵循本仓锁定 SurrealDB 2.1.4 fork 的查询约束：
//! - 分页查询一律外包内层子查询 + `id` 平手键，避免复合索引上的 `ORDER BY ... LIMIT ... START` 缺陷；
//! - 计数走 `array::len((SELECT VALUE id ...))`，避免未索引 `AND` + `GROUP ALL` 陷阱；
//! - 所有时间戳以 RFC3339 字符串落库，规避 `type::string(NONE)` 报错；
//! - 所有读/写均经由 [`RuleCheckStore`] 执行，`new(db)` 供 `mem://` 测试直接注入。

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
pub const FINDINGS_INSERT_CHUNK_SIZE: usize = 500;
/// 分页上限保护。
pub const MAX_PAGE_LIMIT: usize = 500;
pub const DEFAULT_PAGE_LIMIT: usize = 100;

static RULE_CHECK_SCHEMA_READY: OnceCell<()> = OnceCell::const_new();

async fn apply_schema_on(db: &Surreal<Any>) -> Result<()> {
    db.query(RULE_CHECK_SCHEMA_SURQL)
        .await.context("apply rule_check_tables.surql")?.check().context("check rule_check_tables.surql")?;
    Ok(())
}

/// 规则校验 SurrealDB 存储句柄，统一封装全局 `SUL_DB`（首启自动应用 DDL）与测试注入 `mem://` 库。
#[derive(Clone)]
pub struct RuleCheckStore {
    db: Surreal<Any>,
    ensure_global_schema: bool,
}

impl RuleCheckStore {
    /// 基于指定 SurrealDB 句柄构造（调用方在需要时自行调用 `apply_schema`）。
    pub fn new(db: Surreal<Any>) -> Self {
        Self { db, ensure_global_schema: false }
    }

    /// 绑定进程全局 `SUL_DB`，首次访问时幂等初始化规则校验表与索引。
    pub fn global() -> Self {
        Self { db: SUL_DB.clone(), ensure_global_schema: true }
    }

    /// 幂等执行规则校验 DDL（供测试与显式建表调用）。
    pub async fn apply_schema(&self) -> Result<()> {
        apply_schema_on(&self.db).await
    }

    pub(crate) async fn conn(&self) -> Result<&Surreal<Any>> {
        if self.ensure_global_schema {
            RULE_CHECK_SCHEMA_READY
                .get_or_try_init(|| apply_schema_on(&self.db))
                .await?;
        }
        Ok(&self.db)
    }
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

pub const GEOMETRY_COVERAGE_VERSION: u32 = 1;

/// CheckRun 汇总统计（随主记录一起持久化，避免列表页扫 `rule_check_findings`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRunSummary {
    /// Missing on runs produced before panel and opening failures were tracked.
    #[serde(default)]
    pub geometry_coverage_version: u32,
    #[serde(default)]
    pub verdict: crate::coverage::Verdict,
    #[serde(default)]
    pub rule_results: Vec<crate::coverage::RuleReport>,
    #[serde(default)]
    pub details_complete: bool,
    /// 批次明细按 (run_id, seq) 可直接读取。老批次保留原分页查询。
    #[serde(default)]
    pub indexed_findings: bool,
    #[serde(default)]
    pub persistence_ms: u64,
    #[serde(default)]
    pub pending_count: usize,
    #[serde(default)]
    pub automatic_scope: bool,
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
    #[serde(default)]
    pub comparable: bool,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bran_refno: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attr_refnos: Option<Vec<String>>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Vec<crate::attr_rules::FireZoneEvidence>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_surface_mm: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight_color: Option<String>,
    #[serde(default)]
    pub copy_named: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin_mm: Option<f64>,
    #[serde(default = "violation_kind")]
    pub kind: String,
    #[serde(default)]
    pub effective_requirement: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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

fn finding_key(run_id: &str, seq: i64) -> String {
    format!("{run_id}:{seq}")
}

fn violation_kind() -> String {
    "violation".into()
}

impl CheckRunSummary {
    pub fn current_geometry_coverage(&self) -> bool {
        self.geometry_coverage_version == GEOMETRY_COVERAGE_VERSION
    }

    pub fn coverage_complete(&self) -> bool {
        self.current_geometry_coverage()
            && self.rules_run == self.rule_results.len()
            && !self.rule_results.is_empty()
            && self.pending_count == 0
            && self.degraded_reasons.is_empty()
            && self.rule_results.iter().all(|row| {
                !row.truncated && !row.assessment.coverage.incomplete()
                    && !matches!(row.assessment.verdict,
                        crate::coverage::Verdict::Partial | crate::coverage::Verdict::Uncheckable)
            })
    }
}

impl DeltaRunStats {
    pub(crate) fn verify_comparison(&mut self, summary: &CheckRunSummary) {
        self.comparable = self.baseline_run_id.is_some() && summary.coverage_complete();
        if !self.comparable {
            self.added = 0;
            self.unchanged = 0;
            self.resolved = 0;
        }
    }
}

impl CheckRunRecord {
    pub fn reusable_coverage(&self) -> bool {
        self.durable && self.status == CheckRunStatus::Completed
            && self.summary.details_complete && self.summary.coverage_complete()
    }

    pub fn belongs_to(&self, project: &str, mdb: &str, namespace: &str) -> bool {
        self.project == project && self.mdb == mdb && self.namespace == namespace
    }

    pub fn matches_watermarks(&self, current: &[DbnumWatermarkSnapshot]) -> bool {
        if current.is_empty() || current.len() != self.watermarks.len() {
            return false;
        }
        let before: BTreeMap<_, _> = self.watermarks.iter().map(|w| (w.dbnum, w)).collect();
        before.len() == current.len()
            && current
                .iter()
                .map(|w| w.dbnum)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == current.len()
            && current.iter().all(|w| {
                !w.is_writing()
                    && !w.has_invalid_watermark()
                    && !w.has_model_debt()
                    && (!w.is_design_db() || w.initialized)
                    && before.get(&w.dbnum).copied() == Some(w)
            })
    }
}

/// 违规项分页查询过滤条件。
#[derive(Debug, Clone, Default)]
pub struct FindingFilter {
    pub kind: Option<String>,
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

// 确定性 v1:<24-hex> 指纹（与 #513 M2-1 / PR #514 字节级一致）

/// 将 E3D refno 统一规范化为 `a_b`（保留隐式管身前缀 `~`），去除首尾空白。
pub fn normalize_refno_key(raw: &str) -> String { raw.trim().replace('/', "_") }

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
pub fn normalize_spatial_results(run_id: &str, results: &[RuleResultJson], next_seq: &mut i64) -> Vec<CheckRunFinding> {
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
                rule.assessment.effective_requirement,
                v.accuracy
            );
            out.push(CheckRunFinding {
                evidence: None,
                exact_surface_mm: v.exact_surface_mm, highlight_color: None, copy_named: v.copy_named, margin_mm: Some(f64::from(v.margin_mm)),
                kind: violation_kind(),
                effective_requirement: rule.assessment.effective_requirement.clone(),
                reason: None,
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
        for item in &rule.pending_reviews {
            let mut h = Sha256::new();
            for value in ["pending_review", rule.id, &item.source_refno, &item.target_refno] {
                update_len_str(&mut h, value);
            }
            out.push(CheckRunFinding {
                evidence: None,
                exact_surface_mm: None, highlight_color: None, copy_named: false, margin_mm: None,
                kind: "pending_review".into(),
                effective_requirement: rule.assessment.effective_requirement.clone(),
                reason: Some(item.reason.into()),
                run_id: run_id.into(), seq: *next_seq, engine: "spatial".into(),
                rule_id: rule.id.into(), issue: rule.issue, discipline: rule.discipline.into(),
                severity: "pending_review".into(), fingerprint: format!("pending:{}", format_v1_digest(&h.finalize().into())),
                source_refno: item.source_refno.clone(), target_refno: Some(item.target_refno.clone()),
                room_num: None, branch_refno: None,
                highlight_refnos: vec![item.source_refno.clone(), item.target_refno.clone()],
                measured_mm: Some(f64::from(item.measured_mm)), threshold_mm: None,
                accuracy: "aabb".into(), detail: format!("同管接头包围盒距离 {:.1} mm，{}，待复核", item.measured_mm,
                    if item.reason == "precise_capped" { "超过精算上限" } else { "缺少可用网格" }), witness: None,
            });
            *next_seq += 1;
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
                evidence: None,
                exact_surface_mm: None, highlight_color: None, copy_named: false, margin_mm: Some(f64::from(v.margin_mm)),
                kind: violation_kind(),
                effective_requirement: rule.assessment.effective_requirement.clone(),
                reason: None,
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
                evidence: None,
                exact_surface_mm: None, highlight_color: None, copy_named: false, margin_mm: None,
                kind: violation_kind(),
                effective_requirement: rule.assessment.effective_requirement.clone(),
                reason: None,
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
                evidence: (!v.evidence.is_empty()).then(|| v.evidence.clone()),
                exact_surface_mm: None, highlight_color: v.highlight_color.map(str::to_owned), copy_named: false, margin_mm: None,
                kind: violation_kind(),
                effective_requirement: rule.assessment.effective_requirement.clone(),
                reason: None,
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
        total_findings: findings.iter().filter(|f| f.kind == "violation").count(),
        pending_count: findings.iter().filter(|f| f.kind == "pending_review").count(),
        rules_run,
        degraded_reasons,
        ..Default::default()
    };
    for f in findings.iter().filter(|f| f.kind == "violation") {
        *summary.by_engine.entry(f.engine.clone()).or_default() += 1;
        *summary.by_discipline.entry(f.discipline.clone()).or_default() += 1;
        *summary.by_severity.entry(f.severity.clone()).or_default() += 1;
        *summary.by_rule.entry(f.rule_id.clone()).or_default() += 1;
    }
    summary
}

// SurrealDB CRUD（均提供 `*_on` 供 `mem://` 单测实跑）

const RUN_PROJECTION: &str = "run_id, project, mdb, namespace, status, durable, engines, rules, \
    scope, bran_refno, attr_refnos, precise, respect_scope, readiness_status, watermarks, summary, warnings, error, \
    rule_pack_revision, rule_pack_checksum, parent_run_id, delta_stats, created_at, started_at, \
    finished_at, elapsed_ms";

const FINDING_PROJECTION: &str = "run_id, seq, engine, rule_id, issue, discipline, severity, \
    fingerprint, source_refno, target_refno, room_num, branch_refno, highlight_refnos, \
    measured_mm, threshold_mm, accuracy, detail, witness, evidence, kind, effective_requirement, reason, exact_surface_mm, highlight_color, copy_named, margin_mm";

fn bind_finding_filter<'a>(
    mut q: surrealdb::method::Query<'a, Any>,
    run_id: &str,
    filter: &FindingFilter,
) -> surrealdb::method::Query<'a, Any> {
    q = q.bind(("run_id", run_id.to_string()));
    if let Some(kind) = &filter.kind {
        q = q.bind(("kind", kind.clone()));
    }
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
    q
}

impl RuleCheckStore {
    pub async fn create_run(&self, record: &CheckRunRecord) -> Result<()> {
        let db = self.conn().await?;
        db.query("CREATE rule_check_runs CONTENT $record;")
            .bind(("record", record.clone()))
            .await.context("create rule_check_runs record")?.check().context("check create rule_check_runs record")?;
        Ok(())
    }

    /// 仅当数据库中的记录仍处于 `queued` / `running` 态时才更新（防止异步任务覆盖并发 `cancel` 落下的终态）。
    pub async fn update_run_if_active(&self, record: &CheckRunRecord) -> Result<bool> {
        let db = self.conn().await?;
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
            .check().context("check update active rule_check_runs record")?;
        let updated: Vec<String> = response.take(0).context("decode update active rule_check_runs result")?;
        Ok(!updated.is_empty())
    }

    pub async fn delete_findings_for_run(&self, run_id: &str) -> Result<()> {
        let db = self.conn().await?;
        db.query("DELETE rule_check_findings WHERE run_id = $run_id;")
            .bind(("run_id", run_id.to_string()))
            .await
            .context("delete rule_check_findings for run")?.check().context("check delete rule_check_findings for run")?;
        Ok(())
    }

    pub async fn get_run(&self, run_id: &str) -> Result<Option<CheckRunRecord>> {
        let db = self.conn().await?;
        let sql = format!("SELECT {RUN_PROJECTION} FROM rule_check_runs WHERE run_id = $run_id LIMIT 1;");
        let mut response = db
            .query(sql)
            .bind(("run_id", run_id.to_string()))
            .await
            .context("select rule_check_runs by run_id")?.check().context("check select rule_check_runs by run_id")?;
        let rows: Vec<CheckRunRecord> = response.take(0).context("decode CheckRunRecord")?;
        Ok(rows.into_iter().next())
    }

    pub async fn list_runs(&self, limit: usize, offset: usize) -> Result<RunPage> {
        self.list_scoped_runs(None, limit, offset).await
    }

    pub async fn list_scoped_runs(
        &self,
        identity: Option<(&str, &str, &str)>,
        limit: usize,
        offset: usize,
    ) -> Result<RunPage> {
        let db = self.conn().await?;
        let filter = if identity.is_some() {
            " WHERE project = $project AND mdb = $mdb AND namespace = $namespace"
        } else {
            ""
        };
        fn bind<'a>(
            q: surrealdb::method::Query<'a, Any>,
            identity: Option<(&str, &str, &str)>,
        ) -> surrealdb::method::Query<'a, Any> {
            match identity {
                Some((project, mdb, namespace)) => q
                    .bind(("project", project.to_owned()))
                    .bind(("mdb", mdb.to_owned()))
                    .bind(("namespace", namespace.to_owned())),
                None => q,
            }
        }
        let lim = if limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            limit.min(MAX_PAGE_LIMIT)
        };
        let count_sql = format!("RETURN array::len((SELECT VALUE id FROM rule_check_runs{filter}));");
        let Ok(offset_i64) = i64::try_from(offset) else {
            let mut resp = bind(db.query(count_sql), identity).await.context("count rule_check_runs")?.check().context("check count rule_check_runs")?;
            let total: usize = resp.take::<Option<usize>>(0).context("decode rule_check_runs total")?.unwrap_or(0);
            return Ok(RunPage { total, limit: lim, offset, items: Vec::new(), });
        };
        let page_sql = format!(
            "SELECT * FROM (\
                SELECT id, {RUN_PROJECTION} FROM rule_check_runs{filter}\
             ) ORDER BY created_at DESC, id DESC LIMIT $limit START $offset;"
        );
        let mut response = bind(db.query(format!("{count_sql}\n{page_sql}")), identity)
            .bind(("limit", lim as i64))
            .bind(("offset", offset_i64))
            .await.context("list rule_check_runs")?.check().context("check list rule_check_runs")?;
        let total: usize = response.take::<Option<usize>>(0).context("decode rule_check_runs total")?.unwrap_or(0);
        let items: Vec<CheckRunRecord> = response.take(1).context("decode rule_check_runs page")?;
        Ok(RunPage { total, limit: lim, offset, items, })
    }

    pub async fn insert_findings_batch(&self, findings: &[CheckRunFinding]) -> Result<()> {
        if findings.is_empty() {
            return Ok(());
        }
        let db = self.conn().await?;
        #[derive(Serialize)]
        struct StoredRow {
            id: String,
            #[serde(flatten)]
            finding: CheckRunFinding,
        }
        // 每个事务只写独立的主键。发生错误也等待在途写入结束，清理后不会再出现迟到的明细。
        for group in findings.chunks(FINDINGS_INSERT_CHUNK_SIZE * 4) {
            let mut writes = tokio::task::JoinSet::new();
            for chunk in group.chunks(FINDINGS_INSERT_CHUNK_SIZE) {
                let db = db.clone();
                let chunk = chunk.to_vec();
                writes.spawn(async move {
                    let mut expected = chunk.iter().map(|row| row.seq).collect::<Vec<_>>();
                    let rows = chunk
                        .into_iter()
                        .map(|finding| StoredRow {
                            id: finding_key(&finding.run_id, finding.seq),
                            finding,
                        })
                        .collect::<Vec<_>>();
                    let mut response = db
                        .query("INSERT INTO rule_check_findings $rows RETURN VALUE seq;")
                        .bind(("rows", rows))
                        .await
                        .context("insert rule_check_findings chunk")?
                        .check()?;
                    let mut saved: Vec<i64> = response.take(0).context("read finding receipts")?;
                    saved.sort_unstable();
                    expected.sort_unstable();
                    anyhow::ensure!(saved == expected, "明细写入回执与提交的序号不一致");
                    anyhow::Ok(())
                });
            }
            let mut result = Ok(());
            while let Some(receipt) = writes.join_next().await {
                result = result.and(receipt.map_err(anyhow::Error::from).and_then(|r| r));
            }
            result?;
        }
        Ok(())
    }

    pub async fn count_findings(&self, run_id: &str) -> Result<usize> {
        let mut res = self
            .conn()
            .await?
            .query("RETURN array::len((SELECT VALUE id FROM rule_check_findings WHERE run_id = $run_id));")
            .bind(("run_id", run_id.to_owned()))
            .await?
            .check()?;
        Ok(res.take::<Option<usize>>(0)?.unwrap_or(0))
    }

    /// 已发布的全量结果不可变。只读当前页的记录，避免在每页重新排序整个批次。
    pub async fn run_page(&self, run: &CheckRunRecord, filter: &FindingFilter) -> Result<FindingPage> {
        let summary = &run.summary;
        if !summary.indexed_findings
            || !summary.details_complete
            || filter.engine.is_some()
            || filter.rule_id.is_some()
            || filter.discipline.is_some()
            || filter.severity.is_some()
            || filter.kind.is_some()
        {
            return self.query_findings(&run.run_id, filter).await;
        }
        let total = summary.total_findings + summary.pending_count;
        let limit = filter.normalized_limit();
        let offset = filter.offset;
        let end = offset.saturating_add(limit).min(total);
        let mut items: Vec<CheckRunFinding> = Vec::new();
        if offset < end {
            let ids: Vec<surrealdb::sql::Thing> = (offset..end)
                .map(|seq| {
                    surrealdb::sql::Thing::from(("rule_check_findings", finding_key(&run.run_id, seq as i64).as_str()))
                })
                .collect();
            let mut response = self
                .conn()
                .await?
                .query("SELECT * OMIT id FROM $ids;")
                .bind(("ids", ids))
                .await
                .context("read findings by sequence")?
                .check()?;
            items = response.take(0)?;
            items.sort_unstable_by_key(|row| row.seq);
            anyhow::ensure!(
                items.len() == end - offset
                    && items
                        .iter()
                        .enumerate()
                        .all(|(i, row)| row.run_id == run.run_id && row.seq == (offset + i) as i64),
                "校验明细缺失或序号不连续"
            );
        }
        Ok(FindingPage {
            run_id: run.run_id.clone(),
            total,
            limit,
            offset,
            items,
        })
    }

    pub async fn get_finding_by_seq(&self, run_id: &str, seq: i64) -> Result<Option<CheckRunFinding>> {
        let db = self.conn().await?;
        let sql = format!(
            "SELECT {FINDING_PROJECTION} FROM rule_check_findings \
             WHERE run_id = $run_id AND seq = $seq LIMIT 2;"
        );
        let mut resp = db
            .query(sql)
            .bind(("run_id", run_id.to_string()))
            .bind(("seq", seq))
            .await
            .context("select single rule_check_finding")?.check().context("check select single rule_check_finding")?;
        let rows: Vec<CheckRunFinding> = resp.take(0).context("decode CheckRunFinding")?;
        anyhow::ensure!(rows.len() <= 1, "历史批次中存在重复的明细序号");
        Ok(rows.into_iter().next())
    }

    /// 读取最近一次已结束（`completed` 或 `degraded`）的 CheckRun（供校审域 `aux-data` 回填规则违规）。
    pub async fn latest_finished_run(&self) -> Result<Option<CheckRunRecord>> {
        let db = self.conn().await?;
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
            .check().context("check select latest finished rule_check_runs")?;
        let rows: Vec<CheckRunRecord> = resp.take(0).context("decode latest CheckRunRecord")?;
        Ok(rows.into_iter().next())
    }

    /// 读取指定 `(project, mdb, namespace)` 最近一次 `completed` 的 CheckRun（供增量重算解析默认基线，防跨 MDB/namespace 串库）。
    pub async fn latest_completed_run_for_identity(
        &self,
        project: &str,
        mdb: &str,
        namespace: &str,
    ) -> Result<Option<CheckRunRecord>> {
        let db = self.conn().await?;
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
            .check().context("check select latest completed rule_check_runs for identity")?;
        let rows: Vec<CheckRunRecord> = resp.take(0).context("decode latest CheckRunRecord")?;
        Ok(rows.into_iter().next())
    }

    /// 分页拉取某次 CheckRun 的全部违规项（按 `seq` 升序，不做 5,000 硬截断，供 `aux-data` 与增量合并全量读取）。
    pub async fn list_all_findings_for_run(&self, run_id: &str) -> Result<Vec<CheckRunFinding>> {
        const CHUNK: usize = 2_000;
        let db = self.conn().await?;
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
                .context("list all findings chunk for run")?.check().context("check list all findings chunk for run")?;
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

    pub async fn query_findings(&self, run_id: &str, filter: &FindingFilter) -> Result<FindingPage> {
        let db = self.conn().await?;
        let limit = filter.normalized_limit();
        let mut clauses = vec!["run_id = $run_id"];
        if let Some(kind) = &filter.kind {
            clauses.push(if kind == "violation" {
                "(kind = $kind OR kind = NONE)"
            } else {
                "kind = $kind"
            });
        }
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
        let count_sql = format!("RETURN array::len((SELECT VALUE id FROM rule_check_findings WHERE {where_clause}));");
        let Ok(offset_i64) = i64::try_from(filter.offset) else {
            let q = bind_finding_filter(db.query(count_sql), run_id, filter);
            let mut resp = q
                .await.context("count rule_check_findings")?.check().context("check count rule_check_findings")?;
            let total: usize = resp.take::<Option<usize>>(0).context("decode findings total")?.unwrap_or(0);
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

        let q = bind_finding_filter(db.query(format!("{count_sql}\n{page_sql}")), run_id, filter)
            .bind(("limit", limit as i64))
            .bind(("offset", offset_i64));

        let mut response = q
            .await.context("query rule_check_findings")?.check().context("check query rule_check_findings")?;
        let total: usize = response.take::<Option<usize>>(0).context("decode findings total")?.unwrap_or(0);
        let items: Vec<CheckRunFinding> = response.take(1).context("decode findings page")?;
        Ok(FindingPage { run_id: run_id.to_string(), total, limit, offset: filter.offset, items, })
    }

    /// 尝试将处于 `queued` 或 `running` 态的任务原子地标记为 `cancelled`。
    /// 返回更新后的记录与是否本次调用完成了状态跃迁（基于 `RETURN VALUE run_id` 原子判定）。
    pub async fn mark_cancelled_if_active(
        &self,
        run_id: &str,
        finished_at: &str,
        reason: &str,
    ) -> Result<Option<(CheckRunRecord, bool)>> {
        let db = self.conn().await?;
        let Some(existing) = self.get_run(run_id).await? else {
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
            .await.context("cancel active rule_check_runs")?.check().context("check cancel active rule_check_runs")?;
        let updated_ids: Vec<String> = response.take(0).context("decode cancel active rule_check_runs result")?;
        let transitioned = !updated_ids.is_empty();
        let refreshed = self.get_run(run_id)
            .await?
            .ok_or_else(|| anyhow!("rule_check_runs record vanished for {run_id}"))?;
        Ok(Some((refreshed, transitioned)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;
    use surrealdb::engine::any::connect;

    async fn fresh_mem_store(label: &str) -> RuleCheckStore {
        let db = connect("mem://").await.expect("mem surrealdb");
        db.use_ns("rule_check_test").use_db(label).await.unwrap();
        let store = RuleCheckStore::new(db);
        store.apply_schema().await.expect("apply schema on mem://");
        store
    }

    fn sample_run(run_id: &str, created_at: &str, status: CheckRunStatus) -> CheckRunRecord {
        CheckRunRecord {
            bran_refno: None, attr_refnos: None,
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
    async fn scoped_run_pages_roundtrip_coverage_and_isolate_other_projects() {
        let store = fresh_mem_store("coverage").await;
        let mut run = sample_run("rc-current", "2026-12-04T08:00:00Z", CheckRunStatus::Completed);
        run.summary.details_complete = true;
        run.summary.rule_results.push(crate::coverage::RuleReport {
            engine: "bran".into(),
            rule_id: "hyd-007".into(),
            assessment: crate::coverage::Assessment::new(crate::coverage::Coverage::checked("bran", 10), "test", 0, 0),
            ..Default::default()
        });
        store.create_run(&run).await.unwrap();
        store
            .create_run(&CheckRunRecord {
                project: "Other".into(),
                run_id: "rc-foreign".into(),
                ..run.clone()
            })
            .await
            .unwrap();
        let page = store
            .list_scoped_runs(Some(("AMS", "/ALL", "1516")), 10, 0)
            .await
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].run_id, run.run_id);
        assert_eq!(page.items[0].summary, run.summary);
        let mut legacy = serde_json::to_value(&run).unwrap();
        legacy["summary"] = serde_json::json!({"total_findings":0,"rules_run":1});
        let old: CheckRunRecord = serde_json::from_value(legacy).unwrap();
        assert!(!old.summary.details_complete);
        assert_ne!(old.summary.verdict, crate::coverage::Verdict::Passed);
    }

    #[tokio::test]
    async fn schema_applies_idempotently_and_enforces_unique_run_id() {
        let store = fresh_mem_store("schema_unique").await;
        store.apply_schema().await.expect("idempotent schema re-apply");
        let run = sample_run("rc-1", "2026-12-04T08:00:00Z", CheckRunStatus::Queued);
        store.create_run(&run).await.expect("first insert");
        let dup = store.create_run(&run).await;
        assert!(dup.is_err(), "UNIQUE index idx_rule_check_runs_run_id must reject duplicate run_id");
    }

    fn sample_findings(run_id: &str, n: i64) -> Vec<CheckRunFinding> {
        (0..n)
            .map(|i| CheckRunFinding {
                evidence: (i == 0).then(|| vec![crate::attr_rules::FireZoneEvidence {
                    condition: "叠放 4 层".into(), refnos: vec!["1/2".into()],
                }]),
                exact_surface_mm: None, highlight_color: None, copy_named: false, margin_mm: None,
                kind: "violation".into(), effective_requirement: String::new(), reason: None,
                run_id: run_id.to_string(),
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
            .collect()
    }

    // 本地验收使用独立命名空间和唯一数据库，不接触项目数据。
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires an isolated SurrealDB RocksDB instance"]
    async fn persistent_five_thousand_benchmark() {
        use surrealdb::opt::auth::Root;
        let endpoint = std::env::var("RULE_BENCH_ENDPOINT").unwrap();
        let username = std::env::var("RULE_BENCH_USER").unwrap();
        let password = std::env::var("RULE_BENCH_PASSWORD").unwrap();
        let db = connect(endpoint).await.unwrap();
        db.signin(Root {
            username: &username,
            password: &password,
        })
        .await
        .unwrap();
        let name = format!("bench_{}", chrono::Utc::now().timestamp_micros());
        db.use_ns("rule_check_benchmark").use_db(&name).await.unwrap();
        let store = RuleCheckStore::new(db);
        store.apply_schema().await.unwrap();
        let rows = sample_findings(&name, 5000);
        let mut run = sample_run(&name, "2026-12-04T08:00:00Z", CheckRunStatus::Running);
        store.create_run(&run).await.unwrap();
        let start = std::time::Instant::now();
        store.insert_findings_batch(&rows).await.unwrap();
        assert_eq!(store.count_findings(&name).await.unwrap(), rows.len());
        run.status = CheckRunStatus::Completed;
        run.summary.total_findings = rows.len();
        run.summary.details_complete = true;
        run.summary.indexed_findings = true;
        assert!(store.update_run_if_active(&run).await.unwrap());
        let saved = start.elapsed();
        let mut times = Vec::new();
        for offset in (0..5000).step_by(200) {
            let start = std::time::Instant::now();
            let current = store.get_run(&name).await.unwrap().unwrap();
            let page = store
                .run_page(
                    &current,
                    &FindingFilter {
                        limit: 200,
                        offset,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            times.push(start.elapsed());
            assert_eq!(page.items, rows[offset..offset + 200]);
        }
        times.sort_unstable();
        eprintln!(
            "5000 rows persisted and verified {saved:?}, 25 pages P95 {:?}",
            times[23]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn five_thousand_findings_survive_paging_and_detect_partial_writes() {
        let store = fresh_mem_store("bulk").await;
        let mut run = sample_run("bulk", "2026-12-04T08:00:00Z", CheckRunStatus::Completed);
        let rows = sample_findings(&run.run_id, 5000);
        let start = std::time::Instant::now();
        store.insert_findings_batch(&rows).await.unwrap();
        assert_eq!(store.count_findings(&run.run_id).await.unwrap(), rows.len());
        eprintln!("5000 stored and verified in {:?}", start.elapsed());
        run.summary.total_findings = rows.len();
        run.summary.details_complete = true;
        run.summary.indexed_findings = true;
        for offset in (0..rows.len()).step_by(200) {
            let page = store
                .run_page(
                    &run,
                    &FindingFilter {
                        offset,
                        limit: 200,
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert_eq!(page.items, rows[offset..offset + 200]);
            assert_eq!(page.total, rows.len());
        }
        store.delete_findings_for_run(&run.run_id).await.unwrap();
        assert!(store.run_page(&run, &FindingFilter::default()).await.is_err());
    }

    #[tokio::test]
    async fn write_error_is_not_reported_as_a_complete_batch() {
        let store = fresh_mem_store("aborted_batch").await;
        let run = sample_run("abort", "2026-12-04T08:00:00Z", CheckRunStatus::Running);
        store.create_run(&run).await.unwrap();
        let rows = sample_findings("abort", 510);
        store.insert_findings_batch(&rows[509..]).await.unwrap();
        assert!(store.insert_findings_batch(&rows).await.is_err());
        store.delete_findings_for_run("abort").await.unwrap();
        assert_eq!(store.count_findings("abort").await.unwrap(), 0);
        let (cancelled, changed) = store
            .mark_cancelled_if_active("abort", "2026-12-04T08:00:01Z", "test")
            .await
            .unwrap()
            .unwrap();
        assert!(changed);
        assert!(!cancelled.summary.details_complete);
        let mut late = run;
        late.status = CheckRunStatus::Completed;
        late.summary.details_complete = true;
        assert!(!store.update_run_if_active(&late).await.unwrap());
        assert_eq!(
            store.get_run("abort").await.unwrap().unwrap().status,
            CheckRunStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn findings_batch_insert_filtered_pagination_and_total_count_work_on_surreal_2_1_4() {
        let store = fresh_mem_store("findings_page").await;
        let run = sample_run("rc-page", "2026-12-04T08:01:00Z", CheckRunStatus::Running);
        store.create_run(&run).await.unwrap();
        let findings = sample_findings("rc-page", 7);
        store.insert_findings_batch(&findings).await.unwrap();
        let mut indexed = run.clone();
        indexed.summary.total_findings = 7;
        indexed.summary.details_complete = true;
        indexed.summary.indexed_findings = true;
        let page = store
            .run_page(
                &indexed,
                &FindingFilter {
                    limit: 4,
                    offset: 4,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(page.items, findings[4..]);
        assert_eq!(store.count_findings(&run.run_id).await.unwrap(), 7);
        assert!(store.insert_findings_batch(&findings[..1]).await.is_err());
        indexed.summary.total_findings = 8;
        assert!(store.run_page(&indexed, &FindingFilter::default()).await.is_err());
        let p1 = store
            .query_findings(
                "rc-page",
                &FindingFilter { limit: 3, offset: 0,..Default::default() },
            )
            .await.unwrap();
        assert_eq!(p1.total, 7);
        assert_eq!(p1.items.len(), 3);
        assert_eq!(
            p1.items.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(p1.items[0].witness.is_some());
        let p2 = store
            .query_findings(
                "rc-page",
                &FindingFilter { limit: 3, offset: 3,..Default::default() },
            )
            .await.unwrap();
        assert_eq!(p2.total, 7);
        assert_eq!(
            p2.items.iter().map(|f| f.seq).collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        let filtered = store
            .query_findings(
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
            .await.unwrap();
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].seq, 5);
    }

    #[tokio::test]
    async fn list_runs_orders_newest_first_and_cancel_respects_terminal_state() {
        let store = fresh_mem_store("list_cancel").await;
        store.create_run(&sample_run("rc-old", "2026-12-04T08:00:00Z", CheckRunStatus::Completed)).await.unwrap();
        store.create_run(&sample_run("rc-new", "2026-12-04T08:05:00Z", CheckRunStatus::Running)).await.unwrap();
        let page = store.list_runs(10, 0).await.unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.items[0].run_id, "rc-new");
        assert_eq!(page.items[1].run_id, "rc-old");
        let (done_rec, transitioned) = store
            .mark_cancelled_if_active("rc-old", "2026-12-04T08:06:00Z", "cancelled by user")
            .await.unwrap().unwrap();
        assert!(!transitioned);
        assert_eq!(done_rec.status, CheckRunStatus::Completed);

        // 运行中成功转为 cancelled
        let (cancelled_rec, transitioned) = store
            .mark_cancelled_if_active("rc-new", "2026-12-04T08:06:00Z", "cancelled by user")
            .await.unwrap().unwrap();
        assert!(transitioned);
        assert_eq!(cancelled_rec.status, CheckRunStatus::Cancelled);
        let mut stale_complete = cancelled_rec.clone();
        stale_complete.status = CheckRunStatus::Completed;
        let overwritten = store.update_run_if_active(&stale_complete).await.unwrap();
        assert!(!overwritten);
        let reloaded = store.get_run("rc-new").await.unwrap().unwrap();
        assert_eq!(reloaded.status, CheckRunStatus::Cancelled);
    }

    #[test]
    fn spatial_fingerprint_is_v1_24hex_symmetric_and_salts_collisions() {
        use crate::{ItemJson, RuleResultJson, ViolationJson};
        let v1 = ViolationJson {
            source: ItemJson { refno: RefU64::from_two_nums(7997, 10), noun: "TUBI".to_string(), },
            target: ItemJson { refno: RefU64::from_two_nums(7997, 20), noun: "WALL".to_string(), },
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
            source: ItemJson { refno: RefU64::from_two_nums(7997, 20), noun: "WALL".to_string(), },
            target: ItemJson { refno: RefU64::from_two_nums(7997, 10), noun: "TUBI".to_string(), },
            measured_mm: 15.0,
            threshold_mm: 100.0,
            margin_mm: -85.0,
            highlight_refnos: vec!["7997_20".to_string(), "7997_10".to_string()],
            accuracy: "exact-surface",
            exact_surface_mm: Some(15.0),
            witness: None,
            copy_named: false,
        };
        assert_eq!(spatial_base_digest("layout-001", &v1), spatial_base_digest("layout-001", &v2_swapped));
        // 同规则内两条碰撞时自动加盐区分，且全部符合 v1:<24-hex>
        let rr = RuleResultJson {
            assessment: Default::default(),
            pending_reviews: Vec::new(),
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
            assessment: Default::default(),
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
            assessment: Default::default(),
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
            assessment: Default::default(),
            id: "elec-013",
            issue: 241,
            discipline: "电气",
            title: "t",
            requirement: "r",
            checked_items: 1,
            violation_total: 1,
            truncated: false,
            violations: vec![AttrViolationJson {
                evidence: Vec::new(),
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
            assessment: Default::default(),
            id: "elec-013",
            issue: 241,
            discipline: "电气",
            title: "t",
            requirement: "r",
            checked_items: 1,
            violation_total: 1,
            truncated: false,
            violations: vec![AttrViolationJson {
                evidence: Vec::new(),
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
