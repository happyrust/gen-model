//! 规则校验豁免库（Waiver DB，GitHub #513 M2-2）与 BCF 风格 3D 视点构造（M2-4）。
//!
//! 设计不变量：
//! - 豁免记录以 M2-1 确定性指纹 `v1:<24-hex>` 为唯一主键（`idx_rule_check_waivers_fingerprint UNIQUE`）；
//! - 每次豁免绑定当前几何/测量签名 `geom_hash`（`gh1:<16-hex>`，按 0.1 mm 量化以免疫浮点微抖）；
//! - 模型重算后若 `geom_hash` 变化或超过 `expires_at`，已批准（`accepted`）豁免自动失效转为 `stale`
//!   并追加不可变审计行（`rule_check_waiver_audit`）；
//! - 所有 SurrealDB 读写均提供 `*_on(db, ...)` 入口并在 `mem://` 上实跑验证。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use aios_core::SUL_DB;
use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use super::store::{
    CheckRunFinding, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT, StoredWitnessJson,
    ensure_rule_check_schema, normalize_refno_key,
};

/// 豁免四态生命周期状态机。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaiverStatus {
    /// 已提交豁免申请，等待审核。
    UnderReview,
    /// 已批准豁免；在 `geom_hash` 一致且未过期时抑制该违规项。
    Accepted,
    /// 审核驳回；违规项保持激活。
    Rejected,
    /// 几何/测量变化或有效期届满导致原豁免自动失效，需重新复核。
    Stale,
}

impl WaiverStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnderReview => "under_review",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Stale => "stale",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "under_review" => Ok(Self::UnderReview),
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "stale" => Ok(Self::Stale),
            other => Err(format!(
                "非法豁免状态 '{other}'，允许值: under_review, accepted, rejected, stale"
            )),
        }
    }
}

/// 豁免记录（`rule_check_waivers` 表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaiverRecord {
    pub fingerprint: String,
    pub rule_id: String,
    pub engine: String,
    pub status: WaiverStatus,
    pub geom_hash: String,
    pub reason: String,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_task_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 不可变豁免状态跃迁审计行（`rule_check_waiver_audit` 表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaiverAuditEntry {
    pub fingerprint: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_status: Option<WaiverStatus>,
    pub to_status: WaiverStatus,
    pub actor: String,
    pub note: String,
    pub geom_hash: String,
    pub at: String,
}

aios_core::impl_surreal_value_via_serde!(WaiverStatus, WaiverRecord, WaiverAuditEntry);

/// 创建/重新提交豁免请求参数。
#[derive(Debug, Clone, Deserialize)]
pub struct UpsertWaiverInput {
    pub fingerprint: String,
    pub rule_id: String,
    pub engine: String,
    pub geom_hash: String,
    pub reason: String,
    pub actor: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub review_task_id: Option<String>,
}

/// 审核状态跃迁动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaiverAction {
    Approve,
    Reject,
    Reopen,
}

/// 审核状态跃迁请求参数。
#[derive(Debug, Clone, Deserialize)]
pub struct TransitionWaiverInput {
    pub action: WaiverAction,
    pub actor: String,
    #[serde(default)]
    pub note: Option<String>,
    /// `Reopen` 时可刷新绑定到新的 `geom_hash`。
    #[serde(default)]
    pub new_geom_hash: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// 分页过滤条件。
#[derive(Debug, Clone, Default)]
pub struct WaiverFilter {
    pub status: Option<WaiverStatus>,
    pub rule_id: Option<String>,
    pub engine: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

impl WaiverFilter {
    pub fn normalized_limit(&self) -> usize {
        if self.limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            self.limit.min(MAX_PAGE_LIMIT)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaiverPage {
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub items: Vec<WaiverRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaiverDetailResponse {
    pub waiver: WaiverRecord,
    pub audit: Vec<WaiverAuditEntry>,
}

/// 违规项叠加豁免后的有效态判定结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveWaiverEval {
    pub status: WaiverStatus,
    pub suppressed: bool,
    pub auto_staled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_reason: Option<String>,
}

/// BCF 风格 3D 审阅视点（供三维校审面板一键飞往违规几何现场）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BcfViewpointJson {
    pub camera_position: [f32; 3],
    pub target_point: [f32; 3],
    pub up_vector: [f32; 3],
    pub field_of_view_deg: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness_line: Option<([f32; 3], [f32; 3])>,
    pub highlight_refnos: Vec<String>,
}

// ============================================================================
// 边界校验与纯领域计算（指纹校验、geom_hash、自动 Stale、BCF 视点）
// ============================================================================

/// 严格校验 M2-1 `v1:<24-hex>` 指纹格式。
pub fn validate_fingerprint_v1(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some(hex_part) = trimmed.strip_prefix("v1:") else {
        return Err(format!("fingerprint 必须以 'v1:' 开头: '{raw}'"));
    };
    if hex_part.len() != 24 || !hex_part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(format!(
            "fingerprint 必须为 v1:<24位小写十六进制>: '{raw}'"
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_optional_rfc3339(raw: Option<&str>) -> Result<Option<String>, String> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(ts) => {
            DateTime::parse_from_rfc3339(ts)
                .map_err(|e| format!("expires_at 不是合法 RFC3339 时间戳 '{ts}': {e}"))?;
            Ok(Some(ts.to_string()))
        }
    }
}

fn quantize_tenth_mm(v: f64) -> i64 {
    if v.is_finite() {
        (v * 10.0).round() as i64
    } else {
        0
    }
}

fn update_len_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

/// 为归一化违规项计算几何/测量签名 `gh1:<16-hex>`。
/// 按 0.1 mm 量化测量值与见证点，免疫浮点微抖同时在几何/净距发生实质变动时可靠触发 `Stale`；
/// 对 `spatial` 引擎规范化 `(source, target)` 顺序以保持与对称指纹口径一致。
pub fn compute_finding_geom_hash(finding: &CheckRunFinding) -> String {
    let mut h = Sha256::new();
    update_len_str(&mut h, "gh1");
    update_len_str(&mut h, &finding.rule_id);
    update_len_str(&mut h, &finding.accuracy);

    let norm_src = normalize_refno_key(&finding.source_refno);
    let norm_tgt = finding
        .target_refno
        .as_deref()
        .map(normalize_refno_key)
        .unwrap_or_default();
    let flipped_spatial = finding.engine == "spatial" && !norm_tgt.is_empty() && norm_src > norm_tgt;
    let (p1, p2) = if flipped_spatial {
        (norm_tgt.as_str(), norm_src.as_str())
    } else {
        (norm_src.as_str(), norm_tgt.as_str())
    };
    update_len_str(&mut h, p1);
    update_len_str(&mut h, p2);
    match finding.measured_mm {
        Some(v) => {
            h.update([1u8]);
            h.update(quantize_tenth_mm(v).to_le_bytes());
        }
        None => h.update([0u8]),
    }
    match finding.threshold_mm {
        Some(v) => {
            h.update([1u8]);
            h.update(quantize_tenth_mm(v).to_le_bytes());
        }
        None => h.update([0u8]),
    }
    if let Some(w) = &finding.witness {
        h.update([1u8]);
        let (pt_a, pt_b) = if flipped_spatial {
            (&w.target_point, &w.source_point)
        } else {
            (&w.source_point, &w.target_point)
        };
        for c in pt_a.iter().chain(pt_b.iter()) {
            h.update(quantize_tenth_mm(f64::from(*c)).to_le_bytes());
        }
        h.update([u8::from(w.intersects)]);
    } else {
        h.update([0u8]);
    }
    let mut highlights: Vec<String> = finding
        .highlight_refnos
        .iter()
        .map(|r| normalize_refno_key(r))
        .filter(|r| !r.is_empty())
        .collect();
    highlights.sort();
    highlights.dedup();
    h.update((highlights.len() as u64).to_le_bytes());
    for item in &highlights {
        update_len_str(&mut h, item);
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(4 + 16);
    out.push_str("gh1:");
    for b in &digest[..8] {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 纯函数：依据当前几何签名与时刻判定一条豁免的有效态。
pub fn evaluate_waiver_against_finding(
    waiver: &WaiverRecord,
    current_geom_hash: &str,
    now_utc: DateTime<Utc>,
) -> EffectiveWaiverEval {
    if waiver.status != WaiverStatus::Accepted {
        return EffectiveWaiverEval {
            status: waiver.status,
            suppressed: false,
            auto_staled: false,
            stale_reason: None,
        };
    }
    if waiver.geom_hash != current_geom_hash {
        return EffectiveWaiverEval {
            status: WaiverStatus::Stale,
            suppressed: false,
            auto_staled: true,
            stale_reason: Some(format!(
                "geom_hash changed ({} -> {})",
                waiver.geom_hash, current_geom_hash
            )),
        };
    }
    if let Some(exp_raw) = &waiver.expires_at {
        match DateTime::parse_from_rfc3339(exp_raw) {
            Ok(exp_dt) => {
                if exp_dt.with_timezone(&Utc) <= now_utc {
                    return EffectiveWaiverEval {
                        status: WaiverStatus::Stale,
                        suppressed: false,
                        auto_staled: true,
                        stale_reason: Some(format!("waiver expired at {exp_raw}")),
                    };
                }
            }
            Err(_) => {
                // 失真时间戳按 fail-closed 置为 Stale，不静默放行抑制
                return EffectiveWaiverEval {
                    status: WaiverStatus::Stale,
                    suppressed: false,
                    auto_staled: true,
                    stale_reason: Some(format!("invalid expires_at timestamp: {exp_raw}")),
                };
            }
        }
    }
    EffectiveWaiverEval {
        status: WaiverStatus::Accepted,
        suppressed: true,
        auto_staled: false,
        stale_reason: None,
    }
}

/// 纯函数：根据违规见证点构造 BCF 风格 3D 视点（拦截非有限浮点并清理空/重复 highlight_refnos）。
pub fn build_bcf_viewpoint(finding: &CheckRunFinding) -> BcfViewpointJson {
    let default_vp = ([0.0f32, 0.0, 0.0], [2000.0f32, -2000.0, 1500.0], None);
    let (target, camera, witness_line) = if let Some(StoredWitnessJson {
        source_point: a,
        target_point: b,
        ..
    }) = &finding.witness
        && a.iter().chain(b.iter()).all(|c| c.is_finite())
    {
        let mid_f64 = [
            0.5 * (f64::from(a[0]) + f64::from(b[0])),
            0.5 * (f64::from(a[1]) + f64::from(b[1])),
            0.5 * (f64::from(a[2]) + f64::from(b[2])),
        ];
        let dx = f64::from(b[0]) - f64::from(a[0]);
        let dy = f64::from(b[1]) - f64::from(a[1]);
        let dz = f64::from(b[2]) - f64::from(a[2]);
        let span = (dx * dx + dy * dy + dz * dz).sqrt();
        let dist = (span * 2.5).max(1500.0);
        let cam_f64 = [
            mid_f64[0] + dist * 0.65,
            mid_f64[1] - dist * 0.65,
            mid_f64[2] + dist * 0.45,
        ];
        let mid = [mid_f64[0] as f32, mid_f64[1] as f32, mid_f64[2] as f32];
        let cam = [cam_f64[0] as f32, cam_f64[1] as f32, cam_f64[2] as f32];
        if mid.iter().chain(cam.iter()).all(|c| c.is_finite()) {
            (mid, cam, Some((*a, *b)))
        } else {
            default_vp
        }
    } else {
        default_vp
    };
    let mut highlights: Vec<String> = Vec::new();
    for raw in &finding.highlight_refnos {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !highlights.iter().any(|x| x == trimmed) {
            highlights.push(trimmed.to_string());
        }
    }
    if highlights.is_empty() {
        let src = finding.source_refno.trim();
        if !src.is_empty() {
            highlights.push(src.to_string());
        }
        if let Some(tgt) = finding.target_refno.as_deref().map(str::trim)
            && !tgt.is_empty()
            && !highlights.iter().any(|x| x == tgt)
        {
            highlights.push(tgt.to_string());
        }
    }
    BcfViewpointJson {
        camera_position: camera,
        target_point: target,
        up_vector: [0.0, 0.0, 1.0],
        field_of_view_deg: 45.0,
        witness_line,
        highlight_refnos: highlights,
    }
}

/// 纯状态跃迁校验：防止非法跳过审核（例如已 `stale` 必须先 `reopen` 刷新 `geom_hash` 才能重新 `approve`）。
pub fn next_status_for_action(
    current: WaiverStatus,
    action: WaiverAction,
) -> Result<WaiverStatus, String> {
    match (current, action) {
        (WaiverStatus::UnderReview, WaiverAction::Approve) => Ok(WaiverStatus::Accepted),
        (WaiverStatus::UnderReview, WaiverAction::Reject) => Ok(WaiverStatus::Rejected),
        (WaiverStatus::Rejected | WaiverStatus::Stale | WaiverStatus::Accepted, WaiverAction::Reopen) => {
            Ok(WaiverStatus::UnderReview)
        }
        (WaiverStatus::UnderReview, WaiverAction::Reopen) => Ok(WaiverStatus::UnderReview),
        (other, WaiverAction::Approve) => Err(format!(
            "当前状态 {} 不可直接 approve，需先 reopen 进入 under_review",
            other.as_str()
        )),
        (other, WaiverAction::Reject) => Err(format!(
            "当前状态 {} 不可直接 reject，仅 under_review 状态允许 reject",
            other.as_str()
        )),
    }
}

// ============================================================================
// SurrealDB CRUD（提供 `*_on(db, ...)` 与 `SUL_DB` 包装）
// ============================================================================

const WAIVER_PROJECTION: &str = "fingerprint, rule_id, engine, status, geom_hash, reason, actor, \
    reviewer, review_note, expires_at, review_task_id, created_at, updated_at";

const AUDIT_PROJECTION: &str =
    "fingerprint, action, from_status, to_status, actor, note, geom_hash, at";

async fn append_audit_on(db: &Surreal<Any>, entry: &WaiverAuditEntry) -> Result<()> {
    db.query("CREATE rule_check_waiver_audit CONTENT $entry;")
        .bind(("entry", entry.clone()))
        .await
        .context("create rule_check_waiver_audit")?
        .check()
        .context("check create rule_check_waiver_audit")?;
    Ok(())
}

pub async fn get_waiver(fingerprint: &str) -> Result<Option<WaiverRecord>> {
    ensure_rule_check_schema().await?;
    get_waiver_on(&SUL_DB, fingerprint).await
}

pub async fn get_waiver_on(db: &Surreal<Any>, fingerprint: &str) -> Result<Option<WaiverRecord>> {
    let sql = format!(
        "SELECT {WAIVER_PROJECTION} FROM rule_check_waivers WHERE fingerprint = $fp LIMIT 1;"
    );
    let mut resp = db
        .query(sql)
        .bind(("fp", fingerprint.to_string()))
        .await
        .context("select rule_check_waivers")?
        .check()
        .context("check select rule_check_waivers")?;
    let rows: Vec<WaiverRecord> = resp.take(0).context("decode WaiverRecord")?;
    Ok(rows.into_iter().next())
}

pub async fn list_waiver_audit(fingerprint: &str) -> Result<Vec<WaiverAuditEntry>> {
    ensure_rule_check_schema().await?;
    list_waiver_audit_on(&SUL_DB, fingerprint).await
}

pub async fn list_waiver_audit_on(
    db: &Surreal<Any>,
    fingerprint: &str,
) -> Result<Vec<WaiverAuditEntry>> {
    let sql = format!(
        "SELECT * FROM (\
            SELECT id, {AUDIT_PROJECTION} FROM rule_check_waiver_audit WHERE fingerprint = $fp\
         ) ORDER BY at ASC, id ASC;"
    );
    let mut resp = db
        .query(sql)
        .bind(("fp", fingerprint.to_string()))
        .await
        .context("select rule_check_waiver_audit")?
        .check()
        .context("check select rule_check_waiver_audit")?;
    let rows: Vec<WaiverAuditEntry> = resp.take(0).context("decode WaiverAuditEntry")?;
    Ok(rows)
}

/// 豁免库显式领域错误（边界映射到 400 / 409 / 500）。
#[derive(Debug)]
pub enum WaiverError {
    BadRequest(String),
    Conflict(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for WaiverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(msg) | Self::Conflict(msg) => f.write_str(msg),
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for WaiverError {}

impl From<anyhow::Error> for WaiverError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

pub async fn upsert_waiver(input: UpsertWaiverInput) -> Result<WaiverRecord, WaiverError> {
    ensure_rule_check_schema().await?;
    upsert_waiver_on(&SUL_DB, input).await
}

pub async fn upsert_waiver_on(
    db: &Surreal<Any>,
    input: UpsertWaiverInput,
) -> Result<WaiverRecord, WaiverError> {
    let fp = validate_fingerprint_v1(&input.fingerprint).map_err(WaiverError::BadRequest)?;
    let rule_id = input.rule_id.trim().to_string();
    let engine = input.engine.trim().to_ascii_lowercase();
    let geom_hash = input.geom_hash.trim().to_string();
    let reason = input.reason.trim().to_string();
    let actor = input.actor.trim().to_string();
    if rule_id.is_empty() || engine.is_empty() || geom_hash.is_empty() || reason.is_empty() || actor.is_empty() {
        return Err(WaiverError::BadRequest(
            "rule_id / engine / geom_hash / reason / actor 均不能为空".to_string(),
        ));
    }
    let expires_at =
        validate_optional_rfc3339(input.expires_at.as_deref()).map_err(WaiverError::BadRequest)?;
    let incoming_task_id = input
        .review_task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let now = Utc::now().to_rfc3339();

    if let Some(existing) = get_waiver_on(db, &fp).await? {
        let from_status = existing.status;
        let expected_updated_at = existing.updated_at.clone();
        let updated = WaiverRecord {
            fingerprint: fp.clone(),
            rule_id,
            engine,
            status: WaiverStatus::UnderReview,
            geom_hash: geom_hash.clone(),
            reason: reason.clone(),
            actor: actor.clone(),
            reviewer: None,
            review_note: None,
            expires_at,
            review_task_id: incoming_task_id.or(existing.review_task_id),
            created_at: existing.created_at,
            updated_at: now.clone(),
        };
        let mut resp = db
            .query(
                "UPDATE rule_check_waivers SET \
                    rule_id = $rule_id, \
                    engine = $engine, \
                    status = $status, \
                    geom_hash = $geom_hash, \
                    reason = $reason, \
                    actor = $actor, \
                    reviewer = NONE, \
                    review_note = NONE, \
                    expires_at = $expires_at, \
                    review_task_id = $review_task_id, \
                    updated_at = $updated_at \
                 WHERE fingerprint = $fp AND status = $expected_status AND updated_at = $expected_updated_at \
                 RETURN VALUE fingerprint;",
            )
            .bind(("fp", fp.clone()))
            .bind(("expected_status", from_status))
            .bind(("expected_updated_at", expected_updated_at))
            .bind(("rule_id", updated.rule_id.clone()))
            .bind(("engine", updated.engine.clone()))
            .bind(("status", updated.status))
            .bind(("geom_hash", updated.geom_hash.clone()))
            .bind(("reason", updated.reason.clone()))
            .bind(("actor", updated.actor.clone()))
            .bind(("expires_at", updated.expires_at.clone()))
            .bind(("review_task_id", updated.review_task_id.clone()))
            .bind(("updated_at", updated.updated_at.clone()))
            .await
            .context("update rule_check_waivers")?
            .check()
            .context("check update rule_check_waivers")?;
        let updated_fps: Vec<String> = resp.take(0).context("decode update waiver result")?;
        if updated_fps.is_empty() {
            return Err(WaiverError::Conflict(format!(
                "豁免记录 {fp} 已被并发修改，请刷新后重试"
            )));
        }

        append_audit_on(
            db,
            &WaiverAuditEntry {
                fingerprint: fp,
                action: "resubmit".to_string(),
                from_status: Some(from_status),
                to_status: WaiverStatus::UnderReview,
                actor,
                note: reason,
                geom_hash,
                at: now,
            },
        )
        .await?;
        Ok(updated)
    } else {
        let record = WaiverRecord {
            fingerprint: fp.clone(),
            rule_id,
            engine,
            status: WaiverStatus::UnderReview,
            geom_hash: geom_hash.clone(),
            reason: reason.clone(),
            actor: actor.clone(),
            reviewer: None,
            review_note: None,
            expires_at,
            review_task_id: incoming_task_id,
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let create_res = db
            .query("CREATE rule_check_waivers CONTENT $record;")
            .bind(("record", record.clone()))
            .await
            .context("create rule_check_waivers")
            .and_then(|r| r.check().context("check create rule_check_waivers"));
        if let Err(err) = create_res {
            // 并发首次创建撞 UNIQUE 索引时显式返回 409 Conflict 而非 500
            if get_waiver_on(db, &fp).await?.is_some() {
                return Err(WaiverError::Conflict(format!(
                    "豁免记录 {fp} 已被并发创建，请刷新后重试"
                )));
            }
            return Err(WaiverError::Internal(err));
        }

        append_audit_on(
            db,
            &WaiverAuditEntry {
                fingerprint: fp,
                action: "create".to_string(),
                from_status: None,
                to_status: WaiverStatus::UnderReview,
                actor,
                note: reason,
                geom_hash,
                at: now,
            },
        )
        .await?;
        Ok(record)
    }
}

pub async fn transition_waiver(
    fingerprint: &str,
    input: TransitionWaiverInput,
) -> Result<Option<WaiverRecord>, WaiverError> {
    ensure_rule_check_schema().await?;
    transition_waiver_on(&SUL_DB, fingerprint, input).await
}

pub async fn transition_waiver_on(
    db: &Surreal<Any>,
    fingerprint: &str,
    input: TransitionWaiverInput,
) -> Result<Option<WaiverRecord>, WaiverError> {
    let fp = validate_fingerprint_v1(fingerprint).map_err(WaiverError::BadRequest)?;
    let actor = input.actor.trim().to_string();
    if actor.is_empty() {
        return Err(WaiverError::BadRequest("actor 不能为空".to_string()));
    }
    let Some(existing) = get_waiver_on(db, &fp).await? else {
        return Ok(None);
    };
    let next_status =
        next_status_for_action(existing.status, input.action).map_err(WaiverError::Conflict)?;
    let next_geom_hash = match input.action {
        WaiverAction::Reopen => input
            .new_geom_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| existing.geom_hash.clone()),
        _ => existing.geom_hash.clone(),
    };
    let next_expires_at = if input.expires_at.is_some() {
        validate_optional_rfc3339(input.expires_at.as_deref()).map_err(WaiverError::BadRequest)?
    } else {
        existing.expires_at.clone()
    };
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let now = Utc::now().to_rfc3339();
    let (reviewer, review_note) = match input.action {
        WaiverAction::Approve | WaiverAction::Reject => (Some(actor.clone()), note.clone()),
        WaiverAction::Reopen => (None, note.clone()),
    };

    let mut resp = db
        .query(
            "UPDATE rule_check_waivers SET \
                status = $status, \
                geom_hash = $geom_hash, \
                reviewer = $reviewer, \
                review_note = $review_note, \
                expires_at = $expires_at, \
                updated_at = $updated_at \
             WHERE fingerprint = $fp AND status = $expected_status AND updated_at = $expected_updated_at \
             RETURN VALUE fingerprint;",
        )
        .bind(("fp", fp.clone()))
        .bind(("expected_status", existing.status))
        .bind(("expected_updated_at", existing.updated_at.clone()))
        .bind(("status", next_status))
        .bind(("geom_hash", next_geom_hash.clone()))
        .bind(("reviewer", reviewer.clone()))
        .bind(("review_note", review_note.clone()))
        .bind(("expires_at", next_expires_at.clone()))
        .bind(("updated_at", now.clone()))
        .await
        .context("transition rule_check_waivers")?
        .check()
        .context("check transition rule_check_waivers")?;
    let updated_fps: Vec<String> = resp
        .take(0)
        .context("decode transition rule_check_waivers result")?;
    if updated_fps.is_empty() {
        return Err(WaiverError::Conflict(format!(
            "豁免记录 {fp} 状态已被并发变更，请刷新后重试"
        )));
    }

    let action_name = match input.action {
        WaiverAction::Approve => "approve",
        WaiverAction::Reject => "reject",
        WaiverAction::Reopen => "reopen",
    };
    append_audit_on(
        db,
        &WaiverAuditEntry {
            fingerprint: fp.clone(),
            action: action_name.to_string(),
            from_status: Some(existing.status),
            to_status: next_status,
            actor,
            note: note.unwrap_or_default(),
            geom_hash: next_geom_hash.clone(),
            at: now.clone(),
        },
    )
    .await?;

    Ok(Some(WaiverRecord {
        status: next_status,
        geom_hash: next_geom_hash,
        reviewer,
        review_note,
        expires_at: next_expires_at,
        updated_at: now,
        ..existing
    }))
}

pub async fn attach_review_task_on(
    db: &Surreal<Any>,
    fingerprint: &str,
    review_task_id: &str,
    actor: &str,
) -> Result<Option<WaiverRecord>, WaiverError> {
    let fp = validate_fingerprint_v1(fingerprint).map_err(WaiverError::BadRequest)?;
    let task_id = review_task_id.trim();
    if task_id.is_empty() {
        return Err(WaiverError::BadRequest("review_task_id 不能为空".to_string()));
    }
    let Some(existing) = get_waiver_on(db, &fp).await? else {
        return Ok(None);
    };
    let now = Utc::now().to_rfc3339();
    let mut resp = db
        .query(
            "UPDATE rule_check_waivers SET review_task_id = $task_id, updated_at = $updated_at \
             WHERE fingerprint = $fp AND updated_at = $expected_updated_at \
             RETURN VALUE fingerprint;",
        )
        .bind(("fp", fp.clone()))
        .bind(("expected_updated_at", existing.updated_at.clone()))
        .bind(("task_id", task_id.to_string()))
        .bind(("updated_at", now.clone()))
        .await
        .context("attach review_task_id to waiver")?
        .check()
        .context("check attach review_task_id to waiver")?;
    let updated_fps: Vec<String> = resp.take(0).context("decode attach review_task_id result")?;
    if updated_fps.is_empty() {
        return Err(WaiverError::Conflict(format!(
            "豁免记录 {fp} 已被并发修改，关联审阅单失败"
        )));
    }

    append_audit_on(
        db,
        &WaiverAuditEntry {
            fingerprint: fp,
            action: "link_review".to_string(),
            from_status: Some(existing.status),
            to_status: existing.status,
            actor: actor.to_string(),
            note: format!("linked review_task_id={task_id}"),
            geom_hash: existing.geom_hash.clone(),
            at: now.clone(),
        },
    )
    .await?;
    Ok(Some(WaiverRecord {
        review_task_id: Some(task_id.to_string()),
        updated_at: now,
        ..existing
    }))
}

pub async fn list_waivers(filter: &WaiverFilter) -> Result<WaiverPage> {
    ensure_rule_check_schema().await?;
    list_waivers_on(&SUL_DB, filter).await
}

pub async fn list_waivers_on(db: &Surreal<Any>, filter: &WaiverFilter) -> Result<WaiverPage> {
    let limit = filter.normalized_limit();
    let mut clauses: Vec<&str> = Vec::new();
    if filter.status.is_some() {
        clauses.push("status = $status");
    }
    if filter.rule_id.is_some() {
        clauses.push("rule_id = $rule_id");
    }
    if filter.engine.is_some() {
        clauses.push("engine = $engine");
    }
    let where_part = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let count_sql = format!(
        "RETURN array::len((SELECT VALUE id FROM rule_check_waivers{where_part}));"
    );
    let Ok(offset_i64) = i64::try_from(filter.offset) else {
        let mut q = db.query(count_sql);
        if let Some(status) = filter.status {
            q = q.bind(("status", status));
        }
        if let Some(rule_id) = &filter.rule_id {
            q = q.bind(("rule_id", rule_id.clone()));
        }
        if let Some(engine) = &filter.engine {
            q = q.bind(("engine", engine.clone()));
        }
        let mut resp = q.await.context("count waivers")?.check()?;
        let total: usize = resp.take::<Option<usize>>(0)?.unwrap_or(0);
        return Ok(WaiverPage {
            total,
            limit,
            offset: filter.offset,
            items: Vec::new(),
        });
    };
    let page_sql = format!(
        "SELECT * FROM (\
            SELECT id, {WAIVER_PROJECTION} FROM rule_check_waivers{where_part}\
         ) ORDER BY updated_at DESC, id DESC LIMIT $limit START $offset;"
    );
    let mut q = db
        .query(format!("{count_sql}\n{page_sql}"))
        .bind(("limit", limit as i64))
        .bind(("offset", offset_i64));
    if let Some(status) = filter.status {
        q = q.bind(("status", status));
    }
    if let Some(rule_id) = &filter.rule_id {
        q = q.bind(("rule_id", rule_id.clone()));
    }
    if let Some(engine) = &filter.engine {
        q = q.bind(("engine", engine.clone()));
    }
    let mut resp = q
        .await
        .context("list rule_check_waivers")?
        .check()
        .context("check list rule_check_waivers")?;
    let total: usize = resp
        .take::<Option<usize>>(0)
        .context("decode waivers total")?
        .unwrap_or(0);
    let items: Vec<WaiverRecord> = resp.take(1).context("decode waivers page")?;
    Ok(WaiverPage {
        total,
        limit,
        offset: filter.offset,
        items,
    })
}

/// 批量按指纹查表并评估豁免有效态；仅在 `persist_auto_stale == true`（正式 `Completed` 运行）
/// 且原 `status/geom_hash/updated_at` 未被并发修改时才原子落盘 `accepted -> stale` 与审计行。
pub async fn reconcile_waivers_for_findings_on(
    db: &Surreal<Any>,
    findings: &[CheckRunFinding],
    now_utc: DateTime<Utc>,
    persist_auto_stale: bool,
) -> Result<BTreeMap<String, EffectiveWaiverEval>> {
    if findings.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut fps: Vec<String> = findings.iter().map(|f| f.fingerprint.clone()).collect();
    fps.sort();
    fps.dedup();
    let sql = format!(
        "SELECT {WAIVER_PROJECTION} FROM rule_check_waivers WHERE fingerprint IN $fps;"
    );
    let mut resp = db
        .query(sql)
        .bind(("fps", fps))
        .await
        .context("lookup waivers for findings")?
        .check()
        .context("check lookup waivers for findings")?;
    let rows: Vec<WaiverRecord> = resp.take(0).context("decode waivers map")?;
    let by_fp: BTreeMap<String, WaiverRecord> = rows
        .into_iter()
        .map(|w| (w.fingerprint.clone(), w))
        .collect();

    let mut result = BTreeMap::new();
    let now_str = now_utc.to_rfc3339();
    for finding in findings {
        let Some(waiver) = by_fp.get(&finding.fingerprint) else {
            continue;
        };
        let current_gh = compute_finding_geom_hash(finding);
        let eval = evaluate_waiver_against_finding(waiver, &current_gh, now_utc);
        if eval.auto_staled && persist_auto_stale {
            let reason = eval
                .stale_reason
                .clone()
                .unwrap_or_else(|| "auto staled".to_string());
            let mut upd = db
                .query(
                    "UPDATE rule_check_waivers SET status = $status, updated_at = $now \
                     WHERE fingerprint = $fp AND status = 'accepted' \
                       AND geom_hash = $expected_geom_hash AND updated_at = $expected_updated_at \
                     RETURN VALUE fingerprint;",
                )
                .bind(("fp", waiver.fingerprint.clone()))
                .bind(("expected_geom_hash", waiver.geom_hash.clone()))
                .bind(("expected_updated_at", waiver.updated_at.clone()))
                .bind(("status", WaiverStatus::Stale))
                .bind(("now", now_str.clone()))
                .await
                .context("auto-stale waiver")?
                .check()
                .context("check auto-stale waiver")?;
            let transitioned: Vec<String> = upd.take(0).unwrap_or_default();
            if !transitioned.is_empty() {
                append_audit_on(
                    db,
                    &WaiverAuditEntry {
                        fingerprint: waiver.fingerprint.clone(),
                        action: "auto_stale".to_string(),
                        from_status: Some(WaiverStatus::Accepted),
                        to_status: WaiverStatus::Stale,
                        actor: "system".to_string(),
                        note: reason,
                        geom_hash: current_gh,
                        at: now_str.clone(),
                    },
                )
                .await?;
            }
        }
        result.insert(finding.fingerprint.clone(), eval);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::apply_rule_check_schema_on;
    use surrealdb::engine::any::connect;

    async fn fresh_mem_db(label: &str) -> Surreal<Any> {
        let db = connect("mem://").await.expect("mem surrealdb");
        db.use_ns("rule_check_waiver_test")
            .use_db(label)
            .await
            .unwrap();
        apply_rule_check_schema_on(&db).await.unwrap();
        db
    }

    fn sample_finding(measured_mm: f64, witness_x: f32) -> CheckRunFinding {
        CheckRunFinding {
            run_id: "rc-w1".to_string(),
            seq: 0,
            engine: "spatial".to_string(),
            rule_id: "layout-001".to_string(),
            issue: 178,
            discipline: "布置".to_string(),
            severity: "error".to_string(),
            fingerprint: "v1:0123456789abcdef01234567".to_string(),
            source_refno: "7997/10".to_string(),
            target_refno: Some("7997/20".to_string()),
            room_num: None,
            branch_refno: None,
            highlight_refnos: vec!["7997_10".to_string(), "7997_20".to_string()],
            measured_mm: Some(measured_mm),
            threshold_mm: Some(100.0),
            accuracy: "exact-surface".to_string(),
            detail: "pipe to wall".to_string(),
            witness: Some(StoredWitnessJson {
                source_point: [witness_x, 0.0, 1000.0],
                target_point: [witness_x + 40.0, 0.0, 1000.0],
                intersects: false,
                method: "mesh_surface".to_string(),
            }),
        }
    }

    #[test]
    fn geom_hash_absorbs_sub_tenth_mm_jitter_and_detects_real_move() {
        let f1 = sample_finding(40.01, 100.01);
        let f2 = sample_finding(40.04, 100.04);
        let f3 = sample_finding(45.0, 100.01);
        let gh1 = compute_finding_geom_hash(&f1);
        let gh2 = compute_finding_geom_hash(&f2);
        let gh3 = compute_finding_geom_hash(&f3);
        assert!(gh1.starts_with("gh1:"));
        assert_eq!(gh1.len(), 4 + 16);
        assert_eq!(gh1, gh2);
        assert_ne!(gh1, gh3);
    }

    #[test]
    fn bcf_viewpoint_frames_witness_midpoint_with_safe_distance() {
        let f = sample_finding(40.0, 1000.0);
        let vp = build_bcf_viewpoint(&f);
        assert_eq!(vp.target_point, [1020.0, 0.0, 1000.0]);
        assert!(vp.witness_line.is_some());
        assert_eq!(vp.up_vector, [0.0, 0.0, 1.0]);
        assert_eq!(vp.highlight_refnos, vec!["7997_10", "7997_20"]);
        let dx = vp.camera_position[0] - vp.target_point[0];
        let dy = vp.camera_position[1] - vp.target_point[1];
        let dz = vp.camera_position[2] - vp.target_point[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        assert!(dist >= 1400.0, "camera distance too close: {dist}");
    }

    #[tokio::test]
    async fn waiver_lifecycle_auto_stales_on_geom_drift_and_records_audit() {
        let db = fresh_mem_db("lifecycle").await;
        let f_orig = sample_finding(40.0, 1000.0);
        let gh_orig = compute_finding_geom_hash(&f_orig);

        // 1. 创建 UnderReview 豁免
        let created = upsert_waiver_on(
            &db,
            UpsertWaiverInput {
                fingerprint: f_orig.fingerprint.clone(),
                rule_id: f_orig.rule_id.clone(),
                engine: f_orig.engine.clone(),
                geom_hash: gh_orig.clone(),
                reason: "field concession #42".to_string(),
                actor: "designer-a".to_string(),
                expires_at: None,
                review_task_id: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(created.status, WaiverStatus::UnderReview);

        // 2. 审核批准
        let approved = transition_waiver_on(
            &db,
            &f_orig.fingerprint,
            TransitionWaiverInput {
                action: WaiverAction::Approve,
                actor: "lead-b".to_string(),
                note: Some("approved for rev A".to_string()),
                new_geom_hash: None,
                expires_at: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(approved.status, WaiverStatus::Accepted);

        // 3. 原几何未漂移时保持抑制
        let now = Utc::now();
        let eval_same = reconcile_waivers_for_findings_on(&db, &[f_orig.clone()], now, true)
            .await
            .unwrap();
        assert!(eval_same[&f_orig.fingerprint].suppressed);
        assert!(!eval_same[&f_orig.fingerprint].auto_staled);

        // 3b. 降级运行（persist_auto_stale=false）下不持久化自动失效，原豁免仍为 Accepted
        let f_moved = sample_finding(25.0, 1100.0);
        let eval_degraded = reconcile_waivers_for_findings_on(&db, &[f_moved.clone()], now, false)
            .await
            .unwrap();
        assert!(eval_degraded[&f_moved.fingerprint].auto_staled);
        assert_eq!(
            get_waiver_on(&db, &f_orig.fingerprint)
                .await
                .unwrap()
                .unwrap()
                .status,
            WaiverStatus::Accepted
        );

        // 4. 正式运行下几何移动自动置为 Stale 且持久化并落审计行
        let eval_moved = reconcile_waivers_for_findings_on(&db, &[f_moved.clone()], now, true)
            .await
            .unwrap();
        assert!(!eval_moved[&f_moved.fingerprint].suppressed);
        assert!(eval_moved[&f_moved.fingerprint].auto_staled);
        assert_eq!(eval_moved[&f_moved.fingerprint].status, WaiverStatus::Stale);

        let reloaded = get_waiver_on(&db, &f_orig.fingerprint).await.unwrap().unwrap();
        assert_eq!(reloaded.status, WaiverStatus::Stale);

        // Stale 状态不可直接 Approve，必须先 Reopen
        assert!(
            transition_waiver_on(
                &db,
                &f_orig.fingerprint,
                TransitionWaiverInput {
                    action: WaiverAction::Approve,
                    actor: "lead-b".to_string(),
                    note: None,
                    new_geom_hash: None,
                    expires_at: None,
                },
            )
            .await
            .is_err()
        );

        let audit = list_waiver_audit_on(&db, &f_orig.fingerprint).await.unwrap();
        assert_eq!(
            audit.iter().map(|a| a.action.as_str()).collect::<Vec<_>>(),
            vec!["create", "approve", "auto_stale"]
        );

        // 分页列表查询
        let page = list_waivers_on(
            &db,
            &WaiverFilter {
                status: Some(WaiverStatus::Stale),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].fingerprint, f_orig.fingerprint);
    }

    #[test]
    fn geom_hash_is_symmetric_for_spatial_pairs_and_viewpoint_guards_nan_and_expires_fails_closed() {
        let mut swapped = sample_finding(40.0, 1000.0);
        swapped.source_refno = "7997/20".to_string();
        swapped.target_refno = Some("7997/10".to_string());
        swapped.witness = Some(StoredWitnessJson {
            source_point: [1040.0, 0.0, 1000.0],
            target_point: [1000.0, 0.0, 1000.0],
            intersects: false,
            method: "mesh_surface".to_string(),
        });
        assert_eq!(
            compute_finding_geom_hash(&sample_finding(40.0, 1000.0)),
            compute_finding_geom_hash(&swapped)
        );

        let mut nan_finding = sample_finding(40.0, f32::NAN);
        nan_finding.highlight_refnos = vec!["  ".to_string(), "".to_string()];
        let vp = build_bcf_viewpoint(&nan_finding);
        assert!(vp.witness_line.is_none());
        assert!(vp.camera_position.iter().all(|c| c.is_finite()));
        assert_eq!(vp.highlight_refnos, vec!["7997/10", "7997/20"]);

        let bad_exp_waiver = WaiverRecord {
            fingerprint: "v1:0123456789abcdef01234567".to_string(),
            rule_id: "layout-001".to_string(),
            engine: "spatial".to_string(),
            status: WaiverStatus::Accepted,
            geom_hash: "gh1:0123456789abcdef".to_string(),
            reason: "r".to_string(),
            actor: "a".to_string(),
            reviewer: Some("b".to_string()),
            review_note: None,
            expires_at: Some("not-a-timestamp".to_string()),
            review_task_id: None,
            created_at: "2026-12-04T00:00:00Z".to_string(),
            updated_at: "2026-12-04T00:00:00Z".to_string(),
        };
        let eval =
            evaluate_waiver_against_finding(&bad_exp_waiver, "gh1:0123456789abcdef", Utc::now());
        assert_eq!(eval.status, WaiverStatus::Stale);
        assert!(!eval.suppressed);
        assert!(eval.auto_staled);
    }
}
