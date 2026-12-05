//! 项目级规范校验规则包治理（GitHub #513 M2-3）。
//!
//! 能力：
//! - 按项目持久化版本化规则包（`rule_check_packs` 表）：单条规则的 `enabled` 开关、
//!   空间净距规则的 `threshold_mm` 覆盖与 `severity` 严重度覆盖；
//! - 每次保存必须携带 `expected_revision` 乐观锁（CAS），并按规范 JSON 计算 `sha256:<64-hex>`
//!   校验和，防止多运维并发覆盖；
//! - 回滚采用 append-only 新修订号（`revision = current + 1`，带 `rollback_from_revision`），
//!   完整保留可审计的历史修订链。

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use aios_core::SUL_DB;
use anyhow::{Context, Result};
use chrono::Utc;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use tokio::sync::Mutex;

use super::store::{DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT, ensure_rule_check_schema};
use super::{RULES, attr_rules, bran_rules, room_rules, rule_supports_threshold_override};

pub const MAX_THRESHOLD_MM: f64 = 1_000_000.0;

/// 规则严重度覆盖枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSeverity {
    Error,
    Warning,
    Reminder,
    SemiAuto,
}

impl RuleSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Reminder => "reminder",
            Self::SemiAuto => "semi_auto",
        }
    }
}

/// 单条规则的项目级覆盖项。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleOverride {
    /// `Some(false)` 禁用该规则；`None` 或 `Some(true)` 保持启用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// 仅空间净距引擎（`spatial`）规则允许覆盖数值阈值（mm）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_mm: Option<f64>,
    /// 覆盖统一 CheckRun 违规记录的严重度标签。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<RuleSeverity>,
    /// 运维/设计主管填写的覆盖说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl RuleOverride {
    pub fn is_noop(&self) -> bool {
        self.enabled.is_none()
            && self.threshold_mm.is_none()
            && self.severity.is_none()
            && self
                .note
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
    }

    pub fn is_disabled(&self) -> bool {
        self.enabled == Some(false)
    }
}

/// 版本化规则包记录（`rule_check_packs` 表）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RulePackRecord {
    pub project: String,
    pub revision: u64,
    pub checksum: String,
    pub active: bool,
    #[serde(default)]
    pub overrides: BTreeMap<String, RuleOverride>,
    pub actor: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_from_revision: Option<u64>,
    pub created_at: String,
}

aios_core::impl_surreal_value_via_serde!(RulePackRecord);

impl RulePackRecord {
    /// 项目尚未保存过任何自定义规则包时的虚拟基线（revision = 0，空覆盖）。
    pub fn builtin_default(project: &str) -> Self {
        let overrides = BTreeMap::new();
        Self {
            project: project.to_string(),
            revision: 0,
            checksum: compute_rule_pack_checksum(&overrides),
            active: true,
            overrides,
            actor: "builtin".to_string(),
            comment: "builtin defaults".to_string(),
            rollback_from_revision: None,
            created_at: String::new(),
        }
    }

    pub fn disabled_rule_ids(&self) -> HashSet<String> {
        self.overrides
            .iter()
            .filter(|(_, ov)| ov.is_disabled())
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn spatial_threshold_overrides(&self) -> BTreeMap<String, f64> {
        self.overrides
            .iter()
            .filter_map(|(id, ov)| ov.threshold_mm.map(|v| (id.clone(), v)))
            .collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveRulePackInput {
    pub project: String,
    pub expected_revision: u64,
    #[serde(default)]
    pub overrides: BTreeMap<String, RuleOverride>,
    pub actor: String,
    #[serde(default)]
    pub comment: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RollbackRulePackInput {
    pub project: String,
    pub expected_revision: u64,
    pub target_revision: u64,
    pub actor: String,
    #[serde(default)]
    pub comment: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RulePackRevisionPage {
    pub project: String,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub items: Vec<RulePackRecord>,
}

/// 规则包治理领域错误（边界映射到 400 / 404 / 409 / 500）。
#[derive(Debug)]
pub enum GovernanceError {
    BadRequest(String),
    NotFound(String),
    RevisionConflict { expected: u64, actual: u64 },
    Internal(anyhow::Error),
}

impl std::fmt::Display for GovernanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(msg) | Self::NotFound(msg) => f.write_str(msg),
            Self::RevisionConflict { expected, actual } => write!(
                f,
                "规则包版本冲突：期望 revision={expected}，当前生效 revision={actual}"
            ),
            Self::Internal(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for GovernanceError {}

impl From<anyhow::Error> for GovernanceError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal(err)
    }
}

// ============================================================================
// 确定性校验和与边界校验
// ============================================================================

fn update_len_str(h: &mut Sha256, s: &str) {
    h.update((s.len() as u64).to_le_bytes());
    h.update(s.as_bytes());
}

/// 计算规则包覆盖表的确定性 `sha256:<64-hex>` 校验和（基于有序 BTreeMap）。
pub fn compute_rule_pack_checksum(overrides: &BTreeMap<String, RuleOverride>) -> String {
    let mut h = Sha256::new();
    update_len_str(&mut h, "rule-pack-v1");
    h.update((overrides.len() as u64).to_le_bytes());
    for (id, ov) in overrides {
        update_len_str(&mut h, id);
        match ov.enabled {
            Some(true) => h.update([2u8]),
            Some(false) => h.update([1u8]),
            None => h.update([0u8]),
        }
        match ov.threshold_mm {
            Some(v) => {
                h.update([1u8]);
                // 归一化 -0.0 -> +0.0
                let clean = if v == 0.0 { 0.0 } else { v };
                h.update(clean.to_bits().to_le_bytes());
            }
            None => h.update([0u8]),
        }
        match ov.severity {
            Some(sev) => {
                h.update([1u8]);
                update_len_str(&mut h, sev.as_str());
            }
            None => h.update([0u8]),
        }
        let note = ov.note.as_deref().map(str::trim).unwrap_or("");
        update_len_str(&mut h, note);
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 校验并清理覆盖表：
/// 1. 每条 rule_id 必须存在于内置四大引擎目录之一；
/// 2. `threshold_mm` 仅允许用于 `spatial` 引擎规则，且必须为 `[0, 1_000_000]` 有限数；
/// 3. 自动剔除空无副作用的覆盖条目，并修剪 `note` 空白。
pub fn validate_and_normalize_overrides(
    raw: &BTreeMap<String, RuleOverride>,
) -> Result<BTreeMap<String, RuleOverride>, String> {
    let spatial_overridable: HashSet<&str> = RULES
        .iter()
        .filter(|r| rule_supports_threshold_override(r))
        .map(|r| r.id)
        .collect();
    let mut all_ids: HashSet<&str> = RULES.iter().map(|r| r.id).collect();
    all_ids.extend(bran_rules::bran_rules_catalog().into_iter().map(|r| r.id));
    all_ids.extend(room_rules::room_rules_catalog().into_iter().map(|r| r.id));
    all_ids.extend(attr_rules::attr_rules_catalog().into_iter().map(|r| r.id));

    let mut clean = BTreeMap::new();
    for (raw_id, ov) in raw {
        let id = raw_id.trim();
        if id.is_empty() {
            return Err("规则覆盖项的 rule_id 不能为空".to_string());
        }
        if !all_ids.contains(id) {
            return Err(format!("未知规则 id '{id}'，不在当前内置规范目录中"));
        }
        if let Some(th) = ov.threshold_mm {
            if !spatial_overridable.contains(id) {
                return Err(format!(
                    "规则 '{id}' 不支持单阈值 threshold_mm 覆盖（仅单阈值空间净距规则可覆盖）"
                ));
            }
            if !th.is_finite() || !(0.0..=MAX_THRESHOLD_MM).contains(&th) {
                return Err(format!(
                    "规则 '{id}' 的 threshold_mm={th} 非法，必须为 0..={MAX_THRESHOLD_MM} 的有限数值"
                ));
            }
        }
        let note = ov
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // 与前端口径一致：`enabled: Some(true)` 规范化为 `None`（默认启用），避免语义空项落库
        let normalized_enabled = match ov.enabled {
            Some(false) => Some(false),
            _ => None,
        };
        let normalized = RuleOverride {
            enabled: normalized_enabled,
            threshold_mm: ov.threshold_mm.map(|v| if v == 0.0 { 0.0 } else { v }),
            severity: ov.severity,
            note,
        };
        if !normalized.is_noop() {
            clean.insert(id.to_string(), normalized);
        }
    }
    Ok(clean)
}

// ============================================================================
// SurrealDB CRUD（均提供 `*_on` 供 `mem://` 单测实跑）
// ============================================================================

const PACK_PROJECTION: &str = "project, revision, checksum, active, overrides, actor, comment, \
    rollback_from_revision, created_at";

pub async fn get_active_rule_pack(project: &str) -> Result<RulePackRecord> {
    ensure_rule_check_schema().await?;
    get_active_rule_pack_on(&SUL_DB, project).await
}

pub async fn get_active_rule_pack_on(
    db: &Surreal<Any>,
    project: &str,
) -> Result<RulePackRecord> {
    let proj = project.trim();
    let sql = format!(
        "SELECT * FROM (\
            SELECT id, {PACK_PROJECTION} FROM rule_check_packs \
            WHERE project = $project AND active = true\
         ) ORDER BY revision DESC, id DESC LIMIT 1;"
    );
    let mut resp = db
        .query(sql)
        .bind(("project", proj.to_string()))
        .await
        .context("select active rule_check_packs")?
        .check()
        .context("check select active rule_check_packs")?;
    let rows: Vec<RulePackRecord> = resp.take(0).context("decode active RulePackRecord")?;
    Ok(rows
        .into_iter()
        .next()
        .unwrap_or_else(|| RulePackRecord::builtin_default(proj)))
}

async fn get_revision_on(
    db: &Surreal<Any>,
    project: &str,
    revision: u64,
) -> Result<Option<RulePackRecord>> {
    let sql = format!(
        "SELECT {PACK_PROJECTION} FROM rule_check_packs \
         WHERE project = $project AND revision = $revision LIMIT 1;"
    );
    let mut resp = db
        .query(sql)
        .bind(("project", project.to_string()))
        .bind(("revision", revision))
        .await
        .context("select rule_check_packs revision")?
        .check()
        .context("check select rule_check_packs revision")?;
    let rows: Vec<RulePackRecord> = resp.take(0).context("decode RulePackRecord")?;
    Ok(rows.into_iter().next())
}

async fn latest_revision_number_on(db: &Surreal<Any>, project: &str) -> Result<u64> {
    let sql = "SELECT * FROM (\
            SELECT id, revision FROM rule_check_packs WHERE project = $project\
         ) ORDER BY revision DESC, id DESC LIMIT 1;";
    let mut resp = db
        .query(sql)
        .bind(("project", project.to_string()))
        .await
        .context("select latest rule_check_packs revision")?
        .check()
        .context("check select latest rule_check_packs revision")?;
    #[derive(Deserialize)]
    struct RevRow {
        revision: u64,
    }
    let rows: Vec<RevRow> = aios_core::rs_surreal::IndexedResultsSerdeExt::take_serde(&mut resp, 0)
        .context("decode RevRow")?;
    Ok(rows.into_iter().next().map(|r| r.revision).unwrap_or(0))
}

pub async fn list_rule_pack_revisions(
    project: &str,
    limit: usize,
    offset: usize,
) -> Result<RulePackRevisionPage> {
    ensure_rule_check_schema().await?;
    list_rule_pack_revisions_on(&SUL_DB, project, limit, offset).await
}

pub async fn list_rule_pack_revisions_on(
    db: &Surreal<Any>,
    project: &str,
    limit: usize,
    offset: usize,
) -> Result<RulePackRevisionPage> {
    let proj = project.trim().to_string();
    let lim = if limit == 0 {
        DEFAULT_PAGE_LIMIT
    } else {
        limit.min(MAX_PAGE_LIMIT)
    };
    let count_sql =
        "RETURN array::len((SELECT VALUE id FROM rule_check_packs WHERE project = $project));";
    let Ok(offset_i64) = i64::try_from(offset) else {
        let mut resp = db
            .query(count_sql)
            .bind(("project", proj.clone()))
            .await
            .context("count rule_check_packs")?
            .check()?;
        let total: usize = resp.take::<Option<usize>>(0)?.unwrap_or(0);
        return Ok(RulePackRevisionPage {
            project: proj,
            total,
            limit: lim,
            offset,
            items: Vec::new(),
        });
    };
    let page_sql = format!(
        "SELECT * FROM (\
            SELECT id, {PACK_PROJECTION} FROM rule_check_packs WHERE project = $project\
         ) ORDER BY revision DESC, id DESC LIMIT $limit START $offset;"
    );
    let mut resp = db
        .query(format!("{count_sql}\n{page_sql}"))
        .bind(("project", proj.clone()))
        .bind(("limit", lim as i64))
        .bind(("offset", offset_i64))
        .await
        .context("list rule_check_packs revisions")?
        .check()
        .context("check list rule_check_packs revisions")?;
    let total: usize = resp
        .take::<Option<usize>>(0)
        .context("decode rule_check_packs total")?
        .unwrap_or(0);
    let items: Vec<RulePackRecord> = resp.take(1).context("decode rule_check_packs page")?;
    Ok(RulePackRevisionPage {
        project: proj,
        total,
        limit: lim,
        offset,
        items,
    })
}

fn project_write_lock(project: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<DashMap<String, Arc<Mutex<()>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(DashMap::new);
    map.entry(project.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

async fn append_revision_cas_on(
    db: &Surreal<Any>,
    project: &str,
    expected_revision: u64,
    overrides: BTreeMap<String, RuleOverride>,
    actor: String,
    comment: String,
    rollback_from_revision: Option<u64>,
) -> Result<RulePackRecord, GovernanceError> {
    // 进程内按 project 串行化写入（兜底 SurrealDB 2.1.4 mem:// 无提交期写写冲突检测的局限），
    // 跨进程场景仍由确定性主键 `rule_check_packs:[$project, $next_rev]` 与 UNIQUE 索引在库侧强兜底。
    let lock = project_write_lock(project);
    let _guard = lock.lock().await;

    let current_rev = latest_revision_number_on(db, project).await?;
    if expected_revision != current_rev {
        return Err(GovernanceError::RevisionConflict {
            expected: expected_revision,
            actual: current_rev,
        });
    }
    let next_rev = current_rev.saturating_add(1);
    let record = RulePackRecord {
        project: project.to_string(),
        revision: next_rev,
        checksum: compute_rule_pack_checksum(&overrides),
        active: true,
        overrides,
        actor,
        comment,
        rollback_from_revision,
        created_at: Utc::now().to_rfc3339(),
    };

    // 使用确定性主键 `rule_check_packs:[$project, $next_rev]` 并把 CREATE 放在 UPDATE 之前：
    // 1. 同一 `next_rev` 的并发双写竞争同一主记录键，失败方直接中止事务，不会误把胜出方刚写入的 active 翻成 false；
    // 2. `idx_rule_check_packs_project_rev` UNIQUE 索引作二级兜底。
    let sql = "BEGIN TRANSACTION;\
               CREATE type::record('rule_check_packs', [$project, $next_rev]) CONTENT $record;\
               UPDATE rule_check_packs SET active = false \
                   WHERE project = $project AND active = true AND revision != $next_rev;\
               COMMIT TRANSACTION;";
    let write_res = db
        .query(sql)
        .bind(("project", project.to_string()))
        .bind(("next_rev", next_rev))
        .bind(("record", record.clone()))
        .await
        .context("commit new rule_check_packs revision")
        .and_then(|r| r.check().context("check commit rule_check_packs revision"));

    if let Err(err) = write_res {
        let observed = latest_revision_number_on(db, project)
            .await
            .unwrap_or(current_rev);
        let msg = format!("{err:#}").to_ascii_lowercase();
        let is_tx_conflict = observed != expected_revision
            || msg.contains("conflict")
            || msg.contains("unique")
            || msg.contains("already exists")
            || msg.contains("already contains")
            || msg.contains("transaction")
            || msg.contains("retry");
        if is_tx_conflict {
            return Err(GovernanceError::RevisionConflict {
                expected: expected_revision,
                actual: observed,
            });
        }
        return Err(GovernanceError::Internal(err));
    }
    Ok(record)
}

pub async fn save_rule_pack(input: SaveRulePackInput) -> Result<RulePackRecord, GovernanceError> {
    ensure_rule_check_schema().await?;
    save_rule_pack_on(&SUL_DB, input).await
}

pub async fn save_rule_pack_on(
    db: &Surreal<Any>,
    input: SaveRulePackInput,
) -> Result<RulePackRecord, GovernanceError> {
    let project = input.project.trim().to_string();
    let actor = input.actor.trim().to_string();
    if project.is_empty() || actor.is_empty() {
        return Err(GovernanceError::BadRequest(
            "project 与 actor 不能为空".to_string(),
        ));
    }
    let normalized =
        validate_and_normalize_overrides(&input.overrides).map_err(GovernanceError::BadRequest)?;
    append_revision_cas_on(
        db,
        &project,
        input.expected_revision,
        normalized,
        actor,
        input.comment.trim().to_string(),
        None,
    )
    .await
}

pub async fn rollback_rule_pack(
    input: RollbackRulePackInput,
) -> Result<RulePackRecord, GovernanceError> {
    ensure_rule_check_schema().await?;
    rollback_rule_pack_on(&SUL_DB, input).await
}

pub async fn rollback_rule_pack_on(
    db: &Surreal<Any>,
    input: RollbackRulePackInput,
) -> Result<RulePackRecord, GovernanceError> {
    let project = input.project.trim().to_string();
    let actor = input.actor.trim().to_string();
    if project.is_empty() || actor.is_empty() {
        return Err(GovernanceError::BadRequest(
            "project 与 actor 不能为空".to_string(),
        ));
    }
    let target_overrides = if input.target_revision == 0 {
        BTreeMap::new()
    } else {
        let Some(target) = get_revision_on(db, &project, input.target_revision).await? else {
            return Err(GovernanceError::NotFound(format!(
                "项目 {project} 不存在规则包修订 revision={}",
                input.target_revision
            )));
        };
        target.overrides
    };
    let comment = if input.comment.trim().is_empty() {
        format!("rollback to revision {}", input.target_revision)
    } else {
        input.comment.trim().to_string()
    };
    append_revision_cas_on(
        db,
        &project,
        input.expected_revision,
        target_overrides,
        actor,
        comment,
        Some(input.target_revision),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::apply_rule_check_schema_on;
    use surrealdb::engine::any::connect;

    async fn fresh_mem_db(label: &str) -> Surreal<Any> {
        let db = connect("mem://").await.expect("mem surreal");
        db.use_ns("rule_check_governance_test")
            .use_db(label)
            .await
            .unwrap();
        apply_rule_check_schema_on(&db).await.unwrap();
        db
    }

    #[test]
    fn validation_rejects_unknown_rule_invalid_threshold_and_non_spatial_threshold() {
        let mut unknown = BTreeMap::new();
        unknown.insert(
            "no-such-rule".to_string(),
            RuleOverride {
                enabled: Some(false),
                ..Default::default()
            },
        );
        assert!(validate_and_normalize_overrides(&unknown).is_err());

        let mut neg = BTreeMap::new();
        neg.insert(
            "layout-001".to_string(),
            RuleOverride {
                threshold_mm: Some(-10.0),
                ..Default::default()
            },
        );
        assert!(validate_and_normalize_overrides(&neg).is_err());

        // BRAN 规则不支持单阈值覆盖
        let mut non_spatial = BTreeMap::new();
        non_spatial.insert(
            "hyd-007".to_string(),
            RuleOverride {
                threshold_mm: Some(50.0),
                ..Default::default()
            },
        );
        assert!(validate_and_normalize_overrides(&non_spatial).is_err());

        // 非单阈值 spatial 规则（Range / OneOf / OutsideForbiddenRange）也拒绝 threshold_mm 覆盖
        for non_scalar_spatial in ["hyd-004-2", "hvac-007", "elec-b35"] {
            let mut m = BTreeMap::new();
            m.insert(
                non_scalar_spatial.to_string(),
                RuleOverride {
                    threshold_mm: Some(120.0),
                    ..Default::default()
                },
            );
            assert!(
                validate_and_normalize_overrides(&m).is_err(),
                "{non_scalar_spatial} must reject scalar threshold_mm override"
            );
        }

        // enabled: Some(true) 规范化为 noop
        let mut noop_enabled = BTreeMap::new();
        noop_enabled.insert(
            "layout-001".to_string(),
            RuleOverride {
                enabled: Some(true),
                ..Default::default()
            },
        );
        assert!(
            validate_and_normalize_overrides(&noop_enabled)
                .unwrap()
                .is_empty()
        );

        // BRAN 规则允许 enabled 与 severity 覆盖
        let mut valid_bran = BTreeMap::new();
        valid_bran.insert(
            "hyd-007".to_string(),
            RuleOverride {
                enabled: Some(false),
                severity: Some(RuleSeverity::Reminder),
                ..Default::default()
            },
        );
        assert_eq!(validate_and_normalize_overrides(&valid_bran).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rule_pack_cas_save_history_and_rollback_work_on_mem_surreal() {
        let db = fresh_mem_db("cas_rollback").await;

        // 0. 初始基线为 revision 0
        let initial = get_active_rule_pack_on(&db, "AMS").await.unwrap();
        assert_eq!(initial.revision, 0);
        assert!(initial.overrides.is_empty());

        // 1. 保存 rev 1（覆盖 layout-001 阈值 150 mm + 禁用 hyd-007）
        let mut ov1 = BTreeMap::new();
        ov1.insert(
            "layout-001".to_string(),
            RuleOverride {
                threshold_mm: Some(150.0),
                severity: Some(RuleSeverity::Warning),
                note: Some("project spec".to_string()),
                ..Default::default()
            },
        );
        ov1.insert(
            "hyd-007".to_string(),
            RuleOverride {
                enabled: Some(false),
                ..Default::default()
            },
        );
        let rev1 = save_rule_pack_on(
            &db,
            SaveRulePackInput {
                project: "AMS".to_string(),
                expected_revision: 0,
                overrides: ov1,
                actor: "ops-1".to_string(),
                comment: "initial pack".to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(rev1.revision, 1);
        assert!(rev1.checksum.starts_with("sha256:"));

        // 2. 用过期 expected_revision=0 再次写入必须报 RevisionConflict
        let stale = save_rule_pack_on(
            &db,
            SaveRulePackInput {
                project: "AMS".to_string(),
                expected_revision: 0,
                overrides: BTreeMap::new(),
                actor: "ops-2".to_string(),
                comment: "stale write".to_string(),
            },
        )
        .await;
        assert!(matches!(
            stale,
            Err(GovernanceError::RevisionConflict {
                expected: 0,
                actual: 1
            })
        ));

        // 3. 保存 rev 2（改为 200 mm）
        let mut ov2 = BTreeMap::new();
        ov2.insert(
            "layout-001".to_string(),
            RuleOverride {
                threshold_mm: Some(200.0),
                ..Default::default()
            },
        );
        let rev2 = save_rule_pack_on(
            &db,
            SaveRulePackInput {
                project: "AMS".to_string(),
                expected_revision: 1,
                overrides: ov2,
                actor: "ops-1".to_string(),
                comment: "tighten".to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(rev2.revision, 2);
        assert_ne!(rev2.checksum, rev1.checksum);

        // 4. 回滚到 rev 1：生成新修订 rev 3，校验和与 rev 1 字节级一致
        let rev3 = rollback_rule_pack_on(
            &db,
            RollbackRulePackInput {
                project: "AMS".to_string(),
                expected_revision: 2,
                target_revision: 1,
                actor: "ops-lead".to_string(),
                comment: "revert to rev 1".to_string(),
            },
        )
        .await
        .unwrap();
        assert_eq!(rev3.revision, 3);
        assert_eq!(rev3.rollback_from_revision, Some(1));
        assert_eq!(rev3.checksum, rev1.checksum);
        assert_eq!(
            get_active_rule_pack_on(&db, "AMS").await.unwrap().revision,
            3
        );

        let history = list_rule_pack_revisions_on(&db, "AMS", 10, 0).await.unwrap();
        assert_eq!(history.total, 3);
        assert_eq!(
            history.items.iter().map(|r| r.revision).collect::<Vec<_>>(),
            vec![3, 2, 1]
        );

        // 5. 并发保存同一 expected_revision=3：恰好一个成功、另一个返回 RevisionConflict，且仍保持单活
        let (r_a, r_b) = tokio::join!(
            save_rule_pack_on(
                &db,
                SaveRulePackInput {
                    project: "AMS".to_string(),
                    expected_revision: 3,
                    overrides: BTreeMap::new(),
                    actor: "ops-a".to_string(),
                    comment: "race-a".to_string(),
                }
            ),
            save_rule_pack_on(
                &db,
                SaveRulePackInput {
                    project: "AMS".to_string(),
                    expected_revision: 3,
                    overrides: BTreeMap::new(),
                    actor: "ops-b".to_string(),
                    comment: "race-b".to_string(),
                }
            ),
        );
        let ok_count = usize::from(r_a.is_ok()) + usize::from(r_b.is_ok());
        let conflict_count = usize::from(matches!(r_a, Err(GovernanceError::RevisionConflict { .. })))
            + usize::from(matches!(r_b, Err(GovernanceError::RevisionConflict { .. })));
        assert_eq!(ok_count, 1);
        assert_eq!(conflict_count, 1);
        assert_eq!(
            get_active_rule_pack_on(&db, "AMS").await.unwrap().revision,
            4
        );
        let mut active_resp = db
            .query("SELECT VALUE revision FROM rule_check_packs WHERE project = 'AMS' AND active = true;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let active_revs: Vec<u64> = active_resp.take(0).unwrap();
        assert_eq!(active_revs, vec![4]);
        let after_race = list_rule_pack_revisions_on(&db, "AMS", 10, 0).await.unwrap();
        assert_eq!(after_race.total, 4);

        // 6. 库侧确定性主键兜底：绕过应用层直接重插同 (project, revision) 必须被 SurrealDB 拒绝
        let dup_res = db
            .query("CREATE type::record('rule_check_packs', ['AMS', 4]) CONTENT { project: 'AMS', revision: 4, active: false };")
            .await
            .unwrap()
            .check();
        assert!(dup_res.is_err(), "duplicate deterministic PK must be rejected by SurrealDB");
    }
}
