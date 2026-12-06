//! 校审域 · 批注确认记录（`/api/review/records*`）。
//!
//! 旧端 `src/web_api/review_api.rs`「确认记录 CRUD」段逐字搬入：按 (form_id, current_node, operator_id)
//! 槽位幂等落盘的确认快照（含尺寸标注文档版本 CAS）、按任务查询、单条删除、按任务清空。
//! 写入确认记录时同步刷新独立批注状态表（[`super::annotation_state`]）。
//! 鉴权：`review_auth_middleware` 压在本模块全部路由之上。
//! 文件归 T2（`docs/plans/2026-09-12-review-backend-port-plan.md` §5）。

use axum::{
    Json, Router,
    extract::{Extension, Path},
    http::StatusCode,
    middleware,
    response::IntoResponse,
    routing::{delete, get, post},
};
use log::{info, warn};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::annotation_state::sync_annotation_states_from_snapshot;
use super::auth::{REVIEW_AUTH_CONFIG, TokenClaims, review_auth_middleware};
use super::common::*;

// ============================================================================
// Routes
// ============================================================================

/// 确认记录路由（旧端 `create_review_api_routes` 的「确认记录 CRUD（修复路由冲突）」段）。
pub fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/review/records", post(create_record))
        .route(
            "/api/review/records/by-task/{task_id}",
            get(get_records_by_task),
        )
        .route(
            "/api/review/records/item/{record_id}",
            delete(delete_record),
        )
        .route(
            "/api/review/records/clear-task/{task_id}",
            delete(clear_records_by_task),
        )
        .layer(middleware::from_fn_with_state(
            REVIEW_AUTH_CONFIG.clone(),
            review_auth_middleware,
        ))
}

// ============================================================================
// 快照归一化 / 槽位 id / 尺寸标注文档版本
// ============================================================================

pub(super) fn json_scalar_to_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

pub(super) fn json_value_sort_key(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let id = map.get("id").and_then(Value::as_str).unwrap_or_default();
            let created_at = map
                .get("createdAt")
                .or_else(|| map.get("created_at"))
                .map(json_scalar_to_string)
                .unwrap_or_default();
            let kind = map.get("kind").and_then(Value::as_str).unwrap_or_default();
            format!("{}|{}|{}|{}", id, created_at, kind, value)
        }
        _ => value.to_string(),
    }
}

pub(super) fn normalize_snapshot_json(value: Value) -> Value {
    match value {
        Value::Array(values) => {
            let mut normalized = values
                .into_iter()
                .map(normalize_snapshot_json)
                .collect::<Vec<_>>();
            if normalized.iter().all(Value::is_string) {
                normalized.sort_by(|a, b| {
                    a.as_str()
                        .unwrap_or_default()
                        .cmp(b.as_str().unwrap_or_default())
                });
            } else if normalized.iter().all(Value::is_object) {
                normalized.sort_by(|a, b| json_value_sort_key(a).cmp(&json_value_sort_key(b)));
            }
            Value::Array(normalized)
        }
        Value::Object(map) => {
            let mut entries = map.into_iter().collect::<Vec<_>>();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut normalized = serde_json::Map::new();
            for (key, child) in entries {
                normalized.insert(key, normalize_snapshot_json(child));
            }
            Value::Object(normalized)
        }
        other => other,
    }
}

pub(super) fn build_confirmed_record_slot_key(
    form_id: &str,
    current_node: &str,
    operator_id: &str,
) -> String {
    format!(
        "{}::{}::{}",
        form_id.trim(),
        current_node.trim(),
        operator_id.trim()
    )
}

pub(super) fn build_confirmed_record_stable_id(slot_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(slot_key.as_bytes());
    format!("slot-{}", hex::encode(hasher.finalize()))
}

pub(super) fn build_confirmed_record_snapshot_hash(
    record_type: &str,
    annotations: &[serde_json::Value],
    cloud_annotations: &[serde_json::Value],
    rect_annotations: &[serde_json::Value],
    obb_annotations: &[serde_json::Value],
    measurements: &[serde_json::Value],
    dimension_document: Option<&serde_json::Value>,
    note: &str,
) -> String {
    let normalized = normalize_snapshot_json(serde_json::json!({
        "type": record_type,
        "annotations": annotations,
        "cloudAnnotations": cloud_annotations,
        "rectAnnotations": rect_annotations,
        "obbAnnotations": obb_annotations,
        "measurements": measurements,
        "dimensionDocument": dimension_document,
        "note": note,
    }));
    let serialized = serde_json::to_string(&normalized).unwrap_or_else(|_| normalized.to_string());
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    hex::encode(hasher.finalize())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DimensionDocumentVersionPlan {
    Preserve {
        version: u64,
    },
    Create {
        next_version: u64,
    },
    Update {
        base_version: u64,
        next_version: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DimensionDocumentVersionConflict {
    latest_version: u64,
}

/// 尺寸文档是单据级的：前端按单据号生成 documentId，取按任务读回的记录里版本最高的一份作基线。
/// 所以基线和单据上最新的版本（`form_latest_version`）比，而不是只和本节点本人槽位里的那份（`existing_version`）比。
/// Update 的 `base_version` 仍是本槽位的版本，供写语句核对这一行在预检查之后没有被改。
pub(super) fn plan_dimension_document_version(
    record_exists: bool,
    existing_version: Option<u64>,
    form_latest_version: u64,
    has_dimension_document: bool,
    base_version: u64,
) -> Result<DimensionDocumentVersionPlan, DimensionDocumentVersionConflict> {
    let slot_version = existing_version.unwrap_or(0);
    if !has_dimension_document {
        return Ok(DimensionDocumentVersionPlan::Preserve {
            version: slot_version,
        });
    }
    let latest_version = form_latest_version.max(slot_version);
    if base_version != latest_version {
        return Err(DimensionDocumentVersionConflict { latest_version });
    }
    if !record_exists {
        return Ok(DimensionDocumentVersionPlan::Create {
            next_version: latest_version + 1,
        });
    }
    Ok(DimensionDocumentVersionPlan::Update {
        base_version: slot_version,
        next_version: latest_version + 1,
    })
}

// ============================================================================
// Handlers - 确认记录 CRUD
// ============================================================================

/// 确认记录数据
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedRecordData {
    #[serde(default)]
    pub record_base_revision: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub form_id: Option<String>,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub annotations: Vec<serde_json::Value>,
    #[serde(default)]
    pub cloud_annotations: Vec<serde_json::Value>,
    #[serde(default)]
    pub rect_annotations: Vec<serde_json::Value>,
    #[serde(default)]
    pub obb_annotations: Vec<serde_json::Value>,
    #[serde(default)]
    pub measurements: Vec<serde_json::Value>,
    #[serde(default)]
    pub dimension_document: Option<serde_json::Value>,
    #[serde(default)]
    pub dimension_document_base_version: u64,
    #[serde(default)]
    pub note: String,
    /// 校审模型版本上下文（前端按它防串版本确认）。后端原样落盘并在响应里回显——
    /// 前端把「写了但没回显」当保存失败，所以不能只收不返。
    /// 注意：SurrealDB 存对象会抹掉值为 NONE 的键（如 `dbnum:null`），透传保真只能存字符串。
    #[serde(default)]
    pub model_context: Option<serde_json::Value>,
    /// 三类净距结果快照，同 model_context：原样存、原样回。
    #[serde(default)]
    pub clearance_snapshot: Option<serde_json::Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedRecordResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record: Option<ConfirmedRecordWithMeta>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub records: Option<Vec<ConfirmedRecordWithMeta>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmedRecordWithMeta {
    /// 每次成功写入都换一个新值。前端用它判断「这次确认真的落上了」；空着会被拒绝。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_revision: Option<String>,
    #[serde(default)]
    pub current_node: String,
    #[serde(default)]
    pub operator_id: String,
    /// 写入时随记录落盘的模型版本上下文 / 净距快照，读时原样回显（前端回执比对依赖）。
    /// 库里存的是 JSON 字符串（见 model_context 透传注释），读出时解回对象。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clearance_snapshot: Option<serde_json::Value>,
    pub id: String,
    pub task_id: String,
    pub form_id: String,
    pub r#type: String,
    pub annotations: Vec<serde_json::Value>,
    pub cloud_annotations: Vec<serde_json::Value>,
    pub rect_annotations: Vec<serde_json::Value>,
    pub obb_annotations: Vec<serde_json::Value>,
    pub measurements: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimension_document: Option<serde_json::Value>,
    pub dimension_document_version: u64,
    pub note: String,
    pub confirmed_at: i64,
}

#[derive(Debug, Deserialize)]
pub(super) struct ReviewRecordRow {
    #[serde(default)]
    pub(super) record_revision: Option<String>,
    pub(super) id: surrealdb::types::RecordId,
    pub(super) task_id: Option<String>,
    pub(super) form_id: Option<String>,
    r#type: Option<String>,
    pub(super) annotations: Option<Vec<serde_json::Value>>,
    pub(super) cloud_annotations: Option<Vec<serde_json::Value>>,
    pub(super) rect_annotations: Option<Vec<serde_json::Value>>,
    pub(super) obb_annotations: Option<Vec<serde_json::Value>>,
    pub(super) measurements: Option<Vec<serde_json::Value>>,
    pub(super) dimension_document: Option<serde_json::Value>,
    pub(super) dimension_document_version: Option<u64>,
    pub(super) note: Option<String>,
    pub(super) confirmed_at: Option<surrealdb::types::Datetime>,
    pub(super) current_node: Option<String>,
    pub(super) operator_id: Option<String>,
    pub(super) operator_name: Option<String>,
    pub(super) slot_key: Option<String>,
    pub(super) snapshot_hash: Option<String>,
    /// 透传字段在库里存 JSON 字符串：SurrealDB 会抹掉对象里值为 NONE 的键
    /// （`{dbnum:null}` → `{}`），前端 key 比对会判丢字段，只能整段存字符串保真。
    /// 兼容旧行：曾按对象落盘的行读出的是 Object，照常回显。
    #[serde(default)]
    pub(super) model_context: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) clearance_snapshot: Option<serde_json::Value>,
}

/// 透传字段两种库内形态归一成回显对象：新行是 JSON 字符串（保 null 键），旧行是对象。
fn decode_review_passthrough_field(raw: Option<serde_json::Value>) -> Option<serde_json::Value> {
    match raw? {
        serde_json::Value::String(text) => serde_json::from_str(&text).ok(),
        other => Some(other),
    }
}

/// 透传字段写库时一律序列化成 JSON 字符串（SurrealDB 会丢对象里的 NONE 键）。
fn encode_review_passthrough_field(raw: &Option<serde_json::Value>) -> Option<String> {
    raw.as_ref().map(|v| v.to_string())
}

pub(super) fn confirmed_record_with_meta_from_row(row: ReviewRecordRow) -> ConfirmedRecordWithMeta {
    let record_revision = row
        .record_revision
        .as_deref()
        .map(str::trim)
        .filter(|revision| !revision.is_empty())
        .map(str::to_string);
    ConfirmedRecordWithMeta {
        record_revision,
        current_node: row.current_node.unwrap_or_default(),
        operator_id: row.operator_id.unwrap_or_default(),
        model_context: decode_review_passthrough_field(row.model_context),
        clearance_snapshot: decode_review_passthrough_field(row.clearance_snapshot),
        id: record_id_to_string(row.id),
        task_id: row.task_id.unwrap_or_default(),
        form_id: row.form_id.unwrap_or_default(),
        r#type: row.r#type.unwrap_or_else(|| "batch".to_string()),
        annotations: row.annotations.unwrap_or_default(),
        cloud_annotations: row.cloud_annotations.unwrap_or_default(),
        rect_annotations: row.rect_annotations.unwrap_or_default(),
        obb_annotations: row.obb_annotations.unwrap_or_default(),
        measurements: row.measurements.unwrap_or_default(),
        dimension_document: row.dimension_document,
        dimension_document_version: row.dimension_document_version.unwrap_or(0),
        note: row.note.unwrap_or_default(),
        confirmed_at: parse_datetime_value(&row.confirmed_at),
    }
}

/// 所有确认记录变更均服从终态只读与当前节点负责人规则。
fn authorize_record_mutation(
    context: &TaskRecordContext,
    actor: &str,
) -> Result<(), (StatusCode, String)> {
    if matches!(
        context.status.trim().to_lowercase().as_str(),
        "approved" | "cancelled"
    ) {
        return Err((
            StatusCode::CONFLICT,
            "当前校审任务已结束，确认记录只读".into(),
        ));
    }
    let (owner, _) = current_node_owner_for_task_context(context, &context.current_node);
    if actor.trim().is_empty() || owner.is_empty() || owner != actor.trim() {
        return Err((
            StatusCode::FORBIDDEN,
            "仅当前节点负责人可变更本节点确认记录".into(),
        ));
    }
    Ok(())
}

/// 与流程变更写同一任务行，避免预检查后节点/负责人/修订号变化仍落盘。
/// guard 与记录变更在同一事务内执行；失败时连 record_write_revision 一并回滚。
/// SurrealDB 3.3.5 中 BEGIN TRANSACTION 占用结果索引 0，索引 4 是记录语句结果。
/// 带尺寸文档的写入（`$check_dimension_version`）在同一事务里再核对单据最新版本仍等于基线，
/// 两个节点同时保存时不会拿到同一个新版本号。
const GUARDED_BODY_RESULT_INDEX: usize = 4;

fn guarded_record_mutation_sql(body: &str) -> String {
    format!(
        r#"
        BEGIN TRANSACTION;
        LET $editable_task = UPDATE review_tasks SET
            record_write_revision = (record_write_revision ?? 0) + 1
        WHERE record::id(id) = $task_id
            AND (form_id ?? '') = $form_id
            AND (deleted IS NONE OR deleted = false)
            AND (status ?? 'draft') = $expected_status
            AND string::lowercase(string::trim(status ?? 'draft')) NOT IN ['approved', 'cancelled']
            AND (current_node ?? 'sj') = $current_node
            AND (
                ($current_node = 'sj' AND string::trim(requester_id ?? '') = $operator_id)
                OR ($current_node = 'jd' AND (
                    (string::trim(checker_id ?? '') != '' AND string::trim(checker_id) = $operator_id)
                    OR (string::trim(checker_id ?? '') = '' AND string::trim(reviewer_id ?? '') = $operator_id)
                ))
                OR ($current_node IN ['sh', 'pz'] AND string::trim(approver_id ?? '') = $operator_id)
            );
        IF array::len($editable_task) != 1 {{ THROW 'REVIEW_RECORD_STATE_CHANGED'; }};
        IF $check_record_revision = true AND
            string::trim((SELECT VALUE record_revision FROM type::record('review_records', $id))[0] ?? '')
                != string::trim($record_base_revision ?? '')
        {{ THROW 'REVIEW_RECORD_REVISION_CONFLICT'; }}
        ELSE IF $check_dimension_version = true AND
            ((SELECT VALUE dimension_document_version FROM review_records
                WHERE task_id = $task_id AND dimension_document_version != NONE
                ORDER BY dimension_document_version DESC LIMIT 1)[0] ?? 0)
                != $dimension_document_base_version
        {{ THROW 'REVIEW_DIMENSION_VERSION_CONFLICT'; }};
        {};
        COMMIT TRANSACTION;
    "#,
        body.trim().trim_end_matches(';')
    )
}

/// 回滚时多条语句都有错误；优先保留实际业务错误，不能被通用 TransactionFailed 遮掉。
fn check_record_response(
    mut response: surrealdb::IndexedResults,
) -> Result<surrealdb::IndexedResults, surrealdb::Error> {
    let mut errors = response.take_errors().into_values().collect::<Vec<_>>();
    if errors.is_empty() {
        return Ok(response);
    }
    let meaningful = errors
        .iter()
        .position(|error| {
            let text = error.to_string();
            text.contains("REVIEW_RECORD_STATE_CHANGED")
                || text.contains("REVIEW_RECORD_REVISION_CONFLICT")
                || text.contains("REVIEW_DIMENSION_VERSION_CONFLICT")
        })
        .or_else(|| {
            errors.iter().position(|error| {
                !error
                    .to_string()
                    .contains("not executed due to a failed transaction")
            })
        })
        .unwrap_or(0);
    Err(errors.swap_remove(meaningful))
}

/// 按任务读回的记录里尺寸文档版本最高的一条，版本相同时取确认时间较晚的（与前端 `newestRecordWithDocument` 同一取法）。
async fn load_latest_dimension_record(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    task_id: &str,
) -> Result<Option<ReviewRecordRow>, String> {
    let mut response = await_review_query(
        "review.records.latest_dimension",
        db.query(
            "SELECT * FROM review_records \
             WHERE task_id = $task_id AND dimension_document_version != NONE \
             ORDER BY dimension_document_version DESC, confirmed_at DESC LIMIT 1",
        )
        .bind(("task_id", task_id.to_string())),
    )
    .await
    .map_err(|e| e.to_string())?;
    let rows: Vec<ReviewRecordRow> = response.take_serde(0).map_err(|e| e.to_string())?;
    Ok(rows.into_iter().next())
}

/// POST /api/review/records - 保存确认记录
pub(super) async fn create_record(
    Extension(claims): Extension<TokenClaims>,
    Json(request): Json<ConfirmedRecordData>,
) -> impl IntoResponse {
    info!("Creating confirmed record for task: {}", request.task_id);

    let task_context = match lookup_task_record_context(&request.task_id).await {
        Ok(Some(context)) => context,
        Ok(None) => {
            warn!(
                "Failed to resolve task context for confirmed record: task_id={}",
                request.task_id
            );
            return (
                StatusCode::BAD_REQUEST,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(
                        "保存记录失败：未找到当前校审任务，无法解析 form_id 与流程节点".to_string(),
                    ),
                }),
            );
        }
        Err(error) => {
            warn!(
                "[REVIEW_API.records.create] task context failed: task_id={}, error={}",
                request.task_id, error
            );
            return (
                StatusCode::GATEWAY_TIMEOUT,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(format!(
                        "review.records.create.task_context: 连接校审数据库超时: {}",
                        error
                    )),
                }),
            );
        }
    };

    let operator_id = claims.user_id.trim().to_string();
    if operator_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(ConfirmedRecordResponse {
                success: false,
                record: None,
                records: None,
                error_message: Some("保存记录失败：当前用户身份无效".to_string()),
            }),
        );
    }

    let current_node = task_context.current_node.clone();
    if let Err((status, message)) = authorize_record_mutation(&task_context, &operator_id) {
        return (
            status,
            Json(ConfirmedRecordResponse {
                success: false,
                record: None,
                records: None,
                error_message: Some(message),
            }),
        );
    }
    let expected_status = task_context.status.clone();
    let form_id = task_context.form_id;
    let operator_name = preferred_name(Some(claims.user_name.as_str()), claims.user_id.as_str());
    let record_type = if request.r#type.trim().is_empty() {
        "batch".to_string()
    } else {
        request.r#type.trim().to_string()
    };
    let note = request.note.trim().to_string();
    let slot_scope = if form_id.trim().is_empty() {
        request.task_id.trim()
    } else {
        form_id.trim()
    };
    let slot_key = build_confirmed_record_slot_key(slot_scope, &current_node, &operator_id);
    let record_id = build_confirmed_record_stable_id(&slot_key);
    let db = match fresh_review_db().await {
        Ok(db) => db,
        Err(e) => {
            return (
                StatusCode::GATEWAY_TIMEOUT,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(format!("连接校审数据库超时: {}", e)),
                }),
            );
        }
    };

    let existing_row = match await_review_query(
        "review.records.existing",
        db.query("SELECT * FROM review_records WHERE record::id(id) = $id LIMIT 1")
            .bind(("id", record_id.clone())),
    )
    .await
    {
        Ok(mut response) => {
            let rows: Vec<ReviewRecordRow> = response.take_serde(0).unwrap_or_default();
            rows.into_iter().next()
        }
        Err(e) => {
            warn!("Failed to query existing confirmed record: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(format!("查询已确认记录失败: {}", e)),
                }),
            );
        }
    };

    let record_existed = existing_row.is_some();
    if request
        .record_base_revision
        .as_ref()
        .is_some_and(|revision| revision.trim().is_empty())
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(ConfirmedRecordResponse {
                success: false,
                record: None,
                records: None,
                error_message: Some("确认记录修订标识无效".into()),
            }),
        );
    }
    let requested_base_revision = request
        .record_base_revision
        .as_deref()
        .map(str::trim)
        .map(str::to_string);
    let existing_revision = existing_row
        .as_ref()
        .and_then(|row| row.record_revision.as_deref())
        .map(str::trim)
        .filter(|revision| !revision.is_empty())
        .map(str::to_string);
    if existing_revision != requested_base_revision {
        return (
            StatusCode::CONFLICT,
            Json(ConfirmedRecordResponse {
                success: false,
                record: existing_row.map(confirmed_record_with_meta_from_row),
                records: None,
                error_message: Some("确认记录已更新或删除，请刷新后核对本地修改再保存".into()),
            }),
        );
    }
    // 每次写入换一个修订号。前端收到空的 recordRevision 会把 HTTP 200 当成确认失败。
    let record_revision = uuid::Uuid::new_v4().to_string();
    let latest_dimension_row = if request.dimension_document.is_some() {
        match load_latest_dimension_record(&db, &request.task_id).await {
            Ok(row) => row,
            Err(e) => {
                warn!("Failed to query latest dimension document record: {}", e);
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ConfirmedRecordResponse {
                        success: false,
                        record: None,
                        records: None,
                        error_message: Some(format!("查询尺寸文档最新版本失败: {}", e)),
                    }),
                );
            }
        }
    } else {
        None
    };
    let dimension_version_plan = match plan_dimension_document_version(
        record_existed,
        existing_row
            .as_ref()
            .and_then(|row| row.dimension_document_version),
        latest_dimension_row
            .as_ref()
            .and_then(|row| row.dimension_document_version)
            .unwrap_or(0),
        request.dimension_document.is_some(),
        request.dimension_document_base_version,
    ) {
        Ok(plan) => plan,
        Err(conflict) => {
            return (
                StatusCode::CONFLICT,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: latest_dimension_row
                        .or(existing_row)
                        .map(confirmed_record_with_meta_from_row),
                    records: None,
                    error_message: Some(format!(
                        "尺寸文档版本冲突：当前版本为 {}，请刷新后确认是否重放本地修改",
                        conflict.latest_version
                    )),
                }),
            );
        }
    };

    let effective_dimension_document = request.dimension_document.as_ref().or_else(|| {
        existing_row
            .as_ref()
            .and_then(|row| row.dimension_document.as_ref())
    });
    let snapshot_hash = build_confirmed_record_snapshot_hash(
        &record_type,
        &request.annotations,
        &request.cloud_annotations,
        &request.rect_annotations,
        &request.obb_annotations,
        &request.measurements,
        effective_dimension_document,
        &note,
    );

    if let Some(existing_row) = existing_row {
        if existing_row.snapshot_hash.as_deref() == Some(snapshot_hash.as_str()) {
            info!(
                "Confirmed record no-op: task_id={}, slot_key={}",
                request.task_id, slot_key
            );
            match await_review_query(
                "review.records.refresh_noop",
                db.query(guarded_record_mutation_sql(
                    r#"
                    UPDATE type::record('review_records', $id) MERGE {
                        task_id: $task_id,
                        form_id: $form_id,
                        type: $type,
                        annotations: $annotations,
                        cloud_annotations: $cloud_annotations,
                        rect_annotations: $rect_annotations,
                        obb_annotations: $obb_annotations,
                        measurements: $measurements,
                        note: $note,
                        current_node: $current_node,
                        operator_id: $operator_id,
                        operator_name: $operator_name,
                        slot_key: $slot_key,
                        snapshot_hash: $snapshot_hash,
                        record_revision: $record_revision,
                        model_context: $model_context,
                        clearance_snapshot: $clearance_snapshot
                    } WHERE string::trim(record_revision ?? '') = string::trim($record_base_revision ?? '') RETURN AFTER
                    "#,
                ))
                .bind(("expected_status", expected_status.clone()))
                .bind(("check_record_revision", true))
                .bind(("record_base_revision", requested_base_revision.clone()))
                .bind(("id", record_id.clone()))
                .bind(("task_id", request.task_id.clone()))
                .bind(("form_id", form_id.clone()))
                .bind(("type", record_type.clone()))
                .bind(("annotations", request.annotations.clone()))
                .bind(("cloud_annotations", request.cloud_annotations.clone()))
                .bind(("rect_annotations", request.rect_annotations.clone()))
                .bind(("obb_annotations", request.obb_annotations.clone()))
                .bind(("measurements", request.measurements.clone()))
                .bind(("note", note.clone()))
                .bind(("current_node", current_node.clone()))
                .bind(("operator_id", operator_id.clone()))
                .bind(("operator_name", operator_name.clone()))
                .bind(("slot_key", slot_key.clone()))
                .bind(("snapshot_hash", snapshot_hash.clone()))
                .bind(("record_revision", record_revision.clone()))
                .bind((
                    "model_context",
                    encode_review_passthrough_field(&request.model_context),
                ))
                .bind((
                    "clearance_snapshot",
                    encode_review_passthrough_field(&request.clearance_snapshot),
                )),
            )
            .await
            {
                Ok(response) => {
                    let rows = check_record_response(response)
                        .and_then(|mut response| response.take_serde::<Vec<ReviewRecordRow>>(GUARDED_BODY_RESULT_INDEX));
                    let rows = match rows {
                        Ok(rows) => rows,
                        Err(error) => {
                            let err_text = error.to_string();
                            let state_changed = err_text.contains("REVIEW_RECORD_STATE_CHANGED");
                            let record_conflict = err_text.contains("REVIEW_RECORD_REVISION_CONFLICT")
                                || crate::host::is_retryable_surreal_write_error(&err_text);
                            return (
                                if state_changed || record_conflict {
                                    StatusCode::CONFLICT
                                } else {
                                    StatusCode::INTERNAL_SERVER_ERROR
                                },
                                Json(ConfirmedRecordResponse {
                                    success: false,
                                    record: None,
                                    records: None,
                                    error_message: Some(if record_conflict {
                                        "确认记录已更新或删除，请刷新后核对本地修改再保存".into()
                                    } else if state_changed {
                                        "流程状态或负责人已变化，请重新打开任务后保存".into()
                                    } else {
                                        format!("更新已确认记录上下文失败: {}", error)
                                    }),
                                }),
                            );
                        }
                    };
                    let Some(row) = rows.into_iter().next() else {
                        return (
                            StatusCode::CONFLICT,
                            Json(ConfirmedRecordResponse {
                                success: false,
                                record: None,
                                records: None,
                                error_message: Some(
                                    "确认记录已更新或删除，请刷新后核对本地修改再保存".into(),
                                ),
                            }),
                        );
                    };
                    return (
                        StatusCode::OK,
                        Json(ConfirmedRecordResponse {
                            success: true,
                            record: Some(confirmed_record_with_meta_from_row(row)),
                            records: None,
                            error_message: None,
                        }),
                    );
                }
                Err(e) => {
                    warn!("Failed to refresh no-op confirmed record context: {}", e);
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(ConfirmedRecordResponse {
                            success: false,
                            record: None,
                            records: None,
                            error_message: Some(format!("更新已确认记录上下文失败: {}", e)),
                        }),
                    );
                }
            }
        }
    }

    let write_sql = match dimension_version_plan {
        DimensionDocumentVersionPlan::Update { .. } => {
            r#"
            UPDATE type::record('review_records', $id) MERGE {
                task_id: $task_id,
                form_id: $form_id,
                type: $type,
                annotations: $annotations,
                cloud_annotations: $cloud_annotations,
                rect_annotations: $rect_annotations,
                obb_annotations: $obb_annotations,
                measurements: $measurements,
                dimension_document: $dimension_document,
                dimension_document_version: $next_dimension_document_version,
                note: $note,
                current_node: $current_node,
                operator_id: $operator_id,
                operator_name: $operator_name,
                slot_key: $slot_key,
                snapshot_hash: $snapshot_hash,
                record_revision: $record_revision,
                model_context: $model_context,
                clearance_snapshot: $clearance_snapshot,
                confirmed_at: time::now()
            }
            WHERE string::trim(record_revision ?? '') = string::trim($record_base_revision ?? '') AND (
                dimension_document_version = $base_dimension_document_version
                OR (
                    dimension_document_version = NONE
                    AND $base_dimension_document_version = 0
                )
            )
            RETURN AFTER
            "#
        }
        DimensionDocumentVersionPlan::Preserve { .. } if record_existed => {
            r#"
            UPDATE type::record('review_records', $id) MERGE {
                task_id: $task_id,
                form_id: $form_id,
                type: $type,
                annotations: $annotations,
                cloud_annotations: $cloud_annotations,
                rect_annotations: $rect_annotations,
                obb_annotations: $obb_annotations,
                measurements: $measurements,
                note: $note,
                current_node: $current_node,
                operator_id: $operator_id,
                operator_name: $operator_name,
                slot_key: $slot_key,
                snapshot_hash: $snapshot_hash,
                record_revision: $record_revision,
                model_context: $model_context,
                clearance_snapshot: $clearance_snapshot,
                confirmed_at: time::now()
            } WHERE string::trim(record_revision ?? '') = string::trim($record_base_revision ?? '') RETURN AFTER
            "#
        }
        DimensionDocumentVersionPlan::Create { .. }
        | DimensionDocumentVersionPlan::Preserve { .. } => {
            r#"
            CREATE ONLY type::record('review_records', $id) CONTENT {
                task_id: $task_id,
                form_id: $form_id,
                type: $type,
                annotations: $annotations,
                cloud_annotations: $cloud_annotations,
                rect_annotations: $rect_annotations,
                obb_annotations: $obb_annotations,
                measurements: $measurements,
                dimension_document: $dimension_document,
                dimension_document_version: $next_dimension_document_version,
                note: $note,
                current_node: $current_node,
                operator_id: $operator_id,
                operator_name: $operator_name,
                slot_key: $slot_key,
                snapshot_hash: $snapshot_hash,
                record_revision: $record_revision,
                model_context: $model_context,
                clearance_snapshot: $clearance_snapshot,
                confirmed_at: time::now()
            } RETURN AFTER
            "#
        }
    };
    let write_sql = guarded_record_mutation_sql(write_sql);
    let check_dimension_version = !matches!(
        dimension_version_plan,
        DimensionDocumentVersionPlan::Preserve { .. }
    );
    let (base_dimension_document_version, next_dimension_document_version) =
        match dimension_version_plan {
            DimensionDocumentVersionPlan::Preserve { version } => (version, version),
            DimensionDocumentVersionPlan::Create { next_version } => (0, next_version),
            DimensionDocumentVersionPlan::Update {
                base_version,
                next_version,
            } => (base_version, next_version),
        };

    let sync_form_id = form_id.clone();
    let sync_node = current_node.clone();
    let sync_operator_id = operator_id.clone();
    let sync_operator_name = operator_name.clone();
    let sync_role = claims.role.clone().unwrap_or_default();

    // 语句级失败不再被吞：`await_review_query` 回 Ok 只说明这条查询发出去了，语句自己
    // 的错误要 `take(0)` 才交出来——旧写法 `unwrap_or_default()` 把它压成空结果，于是
    // 写冲突一律显示成「数据库未返回确认记录」，真因看不见（RUS-244 驳回前保存就是这么
    // 丢的）。顺带按 SurrealDB 乐观事务的口径重试冲突：失败的写没有落库，重跑是安全的。
    let write_outcome =
        crate::host::retry_surreal_write_operation("review.records.write", || {
            let db = &db;
            let request = &request;
            let record_id = record_id.clone();
            let form_id = form_id.clone();
            let record_type = record_type.clone();
            let note = note.clone();
            let current_node = current_node.clone();
            let operator_id = operator_id.clone();
            let operator_name = operator_name.clone();
            let slot_key = slot_key.clone();
            let snapshot_hash = snapshot_hash.clone();
            let record_revision = record_revision.clone();
            let write_sql = write_sql.clone();
            let expected_status = expected_status.clone();
            let requested_base_revision = requested_base_revision.clone();
            let model_context = encode_review_passthrough_field(&request.model_context);
            let clearance_snapshot = encode_review_passthrough_field(&request.clearance_snapshot);
            async move {
                await_review_query(
                    "review.records.write",
                    db.query(write_sql)
                        .bind(("expected_status", expected_status))
                        .bind(("check_record_revision", true))
                        .bind(("check_dimension_version", check_dimension_version))
                        .bind((
                            "dimension_document_base_version",
                            request.dimension_document_base_version,
                        ))
                        .bind(("record_base_revision", requested_base_revision))
                        .bind(("id", record_id))
                        .bind(("task_id", request.task_id.clone()))
                        .bind(("form_id", form_id))
                        .bind(("type", record_type))
                        .bind(("annotations", request.annotations.clone()))
                        .bind(("cloud_annotations", request.cloud_annotations.clone()))
                        .bind(("rect_annotations", request.rect_annotations.clone()))
                        .bind(("obb_annotations", request.obb_annotations.clone()))
                        .bind(("measurements", request.measurements.clone()))
                        .bind(("dimension_document", request.dimension_document.clone()))
                        .bind((
                            "base_dimension_document_version",
                            base_dimension_document_version,
                        ))
                        .bind((
                            "next_dimension_document_version",
                            next_dimension_document_version,
                        ))
                        .bind(("note", note))
                        .bind(("current_node", current_node))
                        .bind(("operator_id", operator_id))
                        .bind(("operator_name", operator_name))
                        .bind(("slot_key", slot_key))
                        .bind(("snapshot_hash", snapshot_hash))
                        .bind(("record_revision", record_revision))
                        .bind(("model_context", model_context))
                        .bind(("clearance_snapshot", clearance_snapshot)),
                )
                .await
                .and_then(|response| {
                    let mut response = check_record_response(response)?;
                    response
                        .take_serde::<Vec<ReviewRecordRow>>(GUARDED_BODY_RESULT_INDEX)
                        .map_err(anyhow::Error::from)
                })
            }
        })
        .await;

    match write_outcome {
        Ok(rows) => {
            if let Some(row) = rows.into_iter().next() {
                sync_annotation_states_from_snapshot(
                    &sync_form_id,
                    &request.task_id,
                    &sync_node,
                    &sync_operator_id,
                    &sync_operator_name,
                    &sync_role,
                    &request.annotations,
                    &request.cloud_annotations,
                    &request.rect_annotations,
                    &request.obb_annotations,
                )
                .await;

                (
                    StatusCode::OK,
                    Json(ConfirmedRecordResponse {
                        success: true,
                        record: Some(confirmed_record_with_meta_from_row(row)),
                        records: None,
                        error_message: None,
                    }),
                )
            } else {
                warn!(
                    "Confirmed record write returned empty result: task_id={}, record_id={}",
                    request.task_id, record_id
                );
                if record_existed {
                    let latest = await_review_query(
                        "review.records.reload_revision_conflict",
                        db.query("SELECT * FROM review_records WHERE record::id(id) = $id LIMIT 1")
                            .bind(("id", record_id.clone())),
                    )
                    .await
                    .ok()
                    .and_then(|mut response| {
                        response
                            .take_serde::<Vec<ReviewRecordRow>>(0)
                            .ok()
                            .and_then(|rows| rows.into_iter().next())
                    });
                    return (
                        StatusCode::CONFLICT,
                        Json(ConfirmedRecordResponse {
                            success: false,
                            record: latest.map(confirmed_record_with_meta_from_row),
                            records: None,
                            error_message: Some(
                                "确认记录已更新或删除，请刷新后核对本地修改再保存".into(),
                            ),
                        }),
                    );
                }
                if matches!(
                    dimension_version_plan,
                    DimensionDocumentVersionPlan::Update { .. }
                ) {
                    let latest = await_review_query(
                        "review.records.reload_conflict",
                        db.query("SELECT * FROM review_records WHERE record::id(id) = $id LIMIT 1")
                            .bind(("id", record_id.clone())),
                    )
                    .await
                    .ok()
                    .and_then(|mut response| {
                        response
                            .take_serde::<Vec<ReviewRecordRow>>(0)
                            .ok()
                            .and_then(|rows| rows.into_iter().next())
                    });
                    (
                        StatusCode::CONFLICT,
                        Json(ConfirmedRecordResponse {
                            success: false,
                            record: latest.map(confirmed_record_with_meta_from_row),
                            records: None,
                            error_message: Some(
                                "尺寸文档版本冲突，请刷新后确认是否重放本地修改".to_string(),
                            ),
                        }),
                    )
                } else {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(ConfirmedRecordResponse {
                            success: false,
                            record: None,
                            records: None,
                            error_message: Some("保存记录失败：数据库未返回确认记录".to_string()),
                        }),
                    )
                }
            }
        }
        Err(e) => {
            warn!("Failed to write record: {}", e);
            if e.to_string().contains("REVIEW_RECORD_REVISION_CONFLICT") {
                let latest = await_review_query(
                    "review.records.revision_conflict",
                    db.query("SELECT * FROM review_records WHERE record::id(id) = $id LIMIT 1")
                        .bind(("id", record_id.clone())),
                )
                .await
                .ok()
                .and_then(|mut response| {
                    response
                        .take_serde::<Vec<ReviewRecordRow>>(0)
                        .ok()
                        .and_then(|rows| rows.into_iter().next())
                });
                return (
                    StatusCode::CONFLICT,
                    Json(ConfirmedRecordResponse {
                        success: false,
                        record: latest.map(confirmed_record_with_meta_from_row),
                        records: None,
                        error_message: Some(
                            "确认记录已更新或删除，请刷新后核对本地修改再保存".into(),
                        ),
                    }),
                );
            }
            if e.to_string().contains("REVIEW_DIMENSION_VERSION_CONFLICT") {
                let latest = load_latest_dimension_record(&db, &request.task_id)
                    .await
                    .ok()
                    .flatten();
                return (
                    StatusCode::CONFLICT,
                    Json(ConfirmedRecordResponse {
                        success: false,
                        record: latest.map(confirmed_record_with_meta_from_row),
                        records: None,
                        error_message: Some(
                            "尺寸文档版本冲突，请刷新后确认是否重放本地修改".to_string(),
                        ),
                    }),
                );
            }
            if e.to_string().contains("REVIEW_RECORD_STATE_CHANGED") {
                return (
                    StatusCode::CONFLICT,
                    Json(ConfirmedRecordResponse {
                        success: false,
                        record: None,
                        records: None,
                        error_message: Some("流程状态或负责人已变化，请重新打开任务后保存".into()),
                    }),
                );
            }
            if matches!(
                dimension_version_plan,
                DimensionDocumentVersionPlan::Create { .. }
            ) {
                let latest = await_review_query(
                    "review.records.reload_create_conflict",
                    db.query("SELECT * FROM review_records WHERE record::id(id) = $id LIMIT 1")
                        .bind(("id", record_id)),
                )
                .await
                .ok()
                .and_then(|mut response| {
                    response
                        .take_serde::<Vec<ReviewRecordRow>>(0)
                        .ok()
                        .and_then(|rows| rows.into_iter().next())
                });
                if latest.is_some() {
                    return (
                        StatusCode::CONFLICT,
                        Json(ConfirmedRecordResponse {
                            success: false,
                            record: latest.map(confirmed_record_with_meta_from_row),
                            records: None,
                            error_message: Some(
                                "尺寸文档版本冲突，请刷新后确认是否重放本地修改".to_string(),
                            ),
                        }),
                    );
                }
            }
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(format!("保存记录失败: {}", e)),
                }),
            )
        }
    }
}

/// GET /api/review/records/:task_id - 获取任务的确认记录
pub(super) async fn get_records_by_task(Path(task_id): Path<String>) -> impl IntoResponse {
    info!("Getting records for task: {}", task_id);

    let sql = "SELECT * FROM review_records WHERE task_id = $task_id ORDER BY confirmed_at DESC";

    let db = match fresh_review_db().await {
        Ok(db) => db,
        Err(e) => {
            warn!("Failed to connect fresh review db for records: {}", e);
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(format!("获取记录失败: {}", e)),
                }),
            );
        }
    };

    match await_review_query(
        "review.records.by_task",
        db.query(sql).bind(("task_id", task_id)),
    )
    .await
    {
        Ok(mut response) => {
            let rows: Vec<ReviewRecordRow> = response.take_serde(0).unwrap_or_default();
            let records: Vec<ConfirmedRecordWithMeta> = rows
                .into_iter()
                .map(confirmed_record_with_meta_from_row)
                .collect();

            (
                StatusCode::OK,
                Json(ConfirmedRecordResponse {
                    success: true,
                    record: None,
                    records: Some(records),
                    error_message: None,
                }),
            )
        }
        Err(e) => {
            warn!("Failed to get records: {}", e);
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ConfirmedRecordResponse {
                    success: false,
                    record: None,
                    records: None,
                    error_message: Some(format!("获取记录失败: {}", e)),
                }),
            )
        }
    }
}

/// `delete_record` 的语句。旧端原文 `DELETE [type::record('review_records', $id)]`（数组目标）
/// 只有旧端 3.x fork 的解析器认；本仓 2.1.4 fork 报 ``Unexpected token `[` ``，整条 500——
/// 改为单记录目标，语义相同（2026-09-13 R5 复核，护栏 `tests::delete_record_sql_removes_exactly_that_row`）。
///
/// 构造子也换了：本仓 2.1.4 fork 的 `type::record` 是**值在前、表在后**，写成
/// `type::record('review_records', $id)` 会把表名当值、把 id 当表，运行时报
/// ``ConvertTo { from: Strand("review_records"), into: "record<`rec-a`>" }``。
/// 用 `type::thing(表, id)` 才是这一档的正解。见本域的 `type_thing_is_the_only_record_constructor` 护栏。
const DELETE_RECORD_SQL: &str = r#"
    DELETE type::record('review_records', $id)
    WHERE task_id = $task_id AND (form_id ?? '') = $form_id
      AND current_node = $current_node AND operator_id = $operator_id
    RETURN BEFORE
"#;

/// 只清当前节点本人槽位，其他节点确认历史必须保留（#446）。
const CLEAR_TASK_RECORDS_SQL: &str = r#"
    DELETE review_records WHERE task_id = $task_id AND (form_id ?? '') = $form_id
      AND current_node = $current_node AND operator_id = $operator_id
    RETURN BEFORE
"#;

fn record_action_response(
    status: StatusCode,
    message: String,
) -> (StatusCode, Json<ActionResponse>) {
    (
        status,
        Json(ActionResponse {
            success: status == StatusCode::OK,
            message: (status == StatusCode::OK).then(|| message.clone()),
            error_message: (status != StatusCode::OK).then_some(message),
        }),
    )
}

/// 删除仅限自己的当前节点槽位；清空保留其他节点的确认历史，终态任务一律 409 只读。
async fn remove_records_for_actor(
    claims: TokenClaims,
    task_id: Option<String>,
    record_id: Option<String>,
) -> (StatusCode, Json<ActionResponse>) {
    let db = match fresh_review_db().await {
        Ok(db) => db,
        Err(error) => {
            return record_action_response(
                StatusCode::GATEWAY_TIMEOUT,
                format!("连接校审数据库失败: {}", error),
            );
        }
    };
    let task_id = if let Some(task_id) = task_id {
        task_id
    } else {
        let result = await_review_query(
            "review.records.delete_context",
            db.query("SELECT * FROM type::record('review_records', $id)")
                .bind(("id", record_id.clone().unwrap_or_default())),
        )
        .await
        .and_then(|mut response| {
            response
                .take_serde::<Vec<ReviewRecordRow>>(0)
                .map_err(anyhow::Error::from)
        });
        match result {
            Ok(rows) => match rows.into_iter().next().and_then(|row| row.task_id) {
                Some(id) => id,
                None => {
                    return record_action_response(StatusCode::NOT_FOUND, "确认记录不存在".into());
                }
            },
            Err(error) => {
                return record_action_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("读取确认记录失败: {}", error),
                );
            }
        }
    };
    let context = match lookup_task_record_context(&task_id).await {
        Ok(Some(context)) => context,
        Ok(None) => {
            return record_action_response(StatusCode::NOT_FOUND, "校审任务不存在或已删除".into());
        }
        Err(error) => {
            return record_action_response(
                StatusCode::GATEWAY_TIMEOUT,
                format!("读取校审任务失败: {}", error),
            );
        }
    };
    if let Err((status, message)) = authorize_record_mutation(&context, &claims.user_id) {
        return record_action_response(status, message);
    }
    let single = record_id.is_some();
    let sql = guarded_record_mutation_sql(if single {
        DELETE_RECORD_SQL
    } else {
        CLEAR_TASK_RECORDS_SQL
    });
    let outcome =
        crate::host::retry_surreal_write_operation("review.records.remove", || {
            let db = &db;
            let sql = sql.clone();
            let task_id = task_id.clone();
            let context = context.clone();
            let operator_id = claims.user_id.trim().to_string();
            let record_id = record_id.clone();
            async move {
                await_review_query(
                    "review.records.remove",
                    db.query(sql)
                        .bind(("task_id", task_id))
                        .bind(("id", record_id.unwrap_or_default()))
                        .bind(("form_id", context.form_id))
                        .bind(("expected_status", context.status))
                        .bind(("current_node", context.current_node))
                        .bind(("operator_id", operator_id))
                        .bind(("check_record_revision", false))
                        .bind(("record_base_revision", Option::<String>::None)),
                )
                .await
                .and_then(|response| {
                    let mut response = check_record_response(response)?;
                    response
                        .take_serde::<Vec<ReviewRecordRow>>(GUARDED_BODY_RESULT_INDEX)
                        .map_err(anyhow::Error::from)
                })
            }
        })
        .await;
    match outcome {
        Ok(rows) if single && rows.is_empty() => record_action_response(
            StatusCode::FORBIDDEN,
            "仅可删除自己在当前节点的确认记录；其他节点历史保留".into(),
        ),
        Ok(_) => record_action_response(
            StatusCode::OK,
            if single {
                "记录已删除"
            } else {
                "当前节点本人的确认记录已清空，其他节点历史保留"
            }
            .into(),
        ),
        Err(error) if error.to_string().contains("REVIEW_RECORD_STATE_CHANGED") => {
            record_action_response(
                StatusCode::CONFLICT,
                "流程状态或负责人已变化，请重新打开任务".into(),
            )
        }
        Err(error) => record_action_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("删除确认记录失败: {}", error),
        ),
    }
}

/// DELETE /api/review/records/item/:record_id - 删除记录
pub(super) async fn delete_record(
    Extension(claims): Extension<TokenClaims>,
    Path(record_id): Path<String>,
) -> impl IntoResponse {
    info!("Deleting record: {}", record_id);
    remove_records_for_actor(claims, None, Some(record_id)).await
}

/// DELETE /api/review/records/clear-task/:task_id - 清空当前节点本人的确认记录
pub(super) async fn clear_records_by_task(
    Extension(claims): Extension<TokenClaims>,
    Path(task_id): Path<String>,
) -> impl IntoResponse {
    info!("Clearing records for task: {}", task_id);
    remove_records_for_actor(claims, Some(task_id), None).await
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::{self, Body},
        http::{Request, StatusCode},
        routing::get,
    };
    use serde_json::json;
    use tower::ServiceExt;

    use crate::auth::TokenClaims;

    async fn probe_db(db_name: &str) -> surrealdb::Surreal<surrealdb::engine::any::Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem 引擎应能启动（kv-mem feature）");
        db.use_ns("review_probe")
            .use_db(db_name)
            .await
            .expect("use ns/db");
        db
    }

    async fn record_ids(db: &surrealdb::Surreal<surrealdb::engine::any::Any>) -> Vec<String> {
        let mut response = db
            .query("SELECT record::id(id) AS id FROM review_records ORDER BY id ASC")
            .await
            .expect("SELECT 应执行");
        let rows: Vec<serde_json::Value> = response.take_serde(0).expect("JSON rows");
        rows.into_iter()
            .map(|row| row["id"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// 本域任何 SurrealQL 都不许再写 `type::record('表', $id)`。
    ///
    /// 为什么值得一道文本护栏：这一族语句**解析得过、编译得过、单测也测不到**，只有真打到库上
    /// 才会炸——本仓 2.1.4 fork 的 `type::record` 是「值在前、表在后」，写成表在前会把表名当值、
    /// 把 id 当表，运行时报 ``ConvertTo { from: Strand("review_records"), into: "record<`rec-a`>" }``，
    /// 前端看到的是 500。2026-09-13 R5 复核时本域一共 12 处这么写：records 5、comments 5、
    /// annotation_states 2，覆盖「确认记录写入 / 评论删改 / 批注严重度 / 批注处理状态」四条前端主链路。
    /// 全部改成 `type::thing(表, id)`（与本文件 seed 语句同款，实跑验证过）。
    ///
    /// 护栏只钉「表名字面量在前」那一种写法；`type::record($value)` 单参强转不在此列。
    #[test]
    fn type_thing_is_the_only_record_constructor_in_this_domain() {
        const SOURCES: &[(&str, &str)] = &[
            ("records.rs", include_str!("records.rs")),
            ("comments.rs", include_str!("comments.rs")),
            ("annotation_state.rs", include_str!("annotation_state.rs")),
            ("tasks.rs", include_str!("tasks.rs")),
            ("attachments.rs", include_str!("attachments.rs")),
            ("sync.rs", include_str!("sync.rs")),
            ("users.rs", include_str!("users.rs")),
            ("auth.rs", include_str!("auth.rs")),
        ];

        // 针拆成两半拼出来：整串写在源码里，本护栏自己这一行就会被自己扫中。
        let needle = concat!("type::", "thing('");

        let mut offenders = Vec::new();
        for (name, source) in SOURCES {
            for (lineno, line) in source.lines().enumerate() {
                // 文档注释里引用旧端原文是允许的——那是史料，不是本仓要执行的语句。
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if line.contains(needle) {
                    offenders.push(format!("{name}:{}: {}", lineno + 1, line.trim()));
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "SurrealDB 3.3.5 不支持 type::thing，统一改用 type::record(表, id)。命中：\n{}",
            offenders.join("\n")
        );
    }

    async fn guarded_probe(
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        body: &str,
        id: &str,
        task: &str,
        node: &str,
        actor: &str,
        status: &str,
    ) -> Result<Vec<ReviewRecordRow>, surrealdb::Error> {
        let response = db
            .query(guarded_record_mutation_sql(body))
            .bind(("id", id.to_string()))
            .bind(("task_id", task.to_string()))
            .bind(("form_id", "F-1"))
            .bind(("current_node", node.to_string()))
            .bind(("operator_id", actor.to_string()))
            .bind(("expected_status", status.to_string()))
            .bind(("check_record_revision", false))
            .bind(("record_base_revision", Option::<String>::None))
            .await?;
        let mut response = check_record_response(response)?;
        response.take_serde(GUARDED_BODY_RESULT_INDEX)
    }

    async fn seed_guarded_records(db: &surrealdb::Surreal<surrealdb::engine::any::Any>) {
        db.query(r#"
            CREATE review_tasks:t1 SET form_id='F-1', status='submitted', current_node='jd',
                requester_id='SJ', checker_id='JH', reviewer_id='SH', approver_id='PZ';
            CREATE review_records:rec_a SET task_id='t1', form_id='F-1', current_node='jd', operator_id='JH';
            CREATE review_records:rec_b SET task_id='t1', form_id='F-1', current_node='sj', operator_id='SJ';
            CREATE review_records:rec_c SET task_id='t2', form_id='F-1', current_node='jd', operator_id='JH';
        "#).await.expect("seed").check().expect("seed ok");
    }

    #[tokio::test]
    async fn delete_record_sql_removes_exactly_that_row() {
        let db = probe_db("records_delete").await;
        seed_guarded_records(&db).await;
        // 当前负责人也不能删上个节点历史，或另一个任务的记录。
        for id in ["rec_b", "rec_c", "missing"] {
            assert!(
                guarded_probe(&db, DELETE_RECORD_SQL, id, "t1", "jd", "JH", "submitted")
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(record_ids(&db).await.len(), 3);
        let removed = guarded_probe(
            &db,
            DELETE_RECORD_SQL,
            "rec_a",
            "t1",
            "jd",
            "JH",
            "submitted",
        )
        .await
        .unwrap();
        assert_eq!(removed.len(), 1);
        assert_eq!(record_ids(&db).await, vec!["rec_b", "rec_c"]);
    }

    /// 真正执行事务：预检查后终态/节点/负责人变化均拒绝，且 guard 的任务写也回滚。
    #[tokio::test]
    async fn record_mutation_guard_rejects_terminal_changed_node_and_owner() {
        let db = probe_db("records_guard").await;
        seed_guarded_records(&db).await;

        // 负责人不匹配：拒绝且记录不动。
        let err = guarded_probe(
            &db,
            DELETE_RECORD_SQL,
            "rec_a",
            "t1",
            "jd",
            "SJ",
            "submitted",
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("REVIEW_RECORD_STATE_CHANGED"), "{err}");

        // 流程节点已切走：拒绝且记录不动。
        let err = guarded_probe(
            &db,
            DELETE_RECORD_SQL,
            "rec_a",
            "t1",
            "sh",
            "PZ",
            "submitted",
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("REVIEW_RECORD_STATE_CHANGED"), "{err}");

        // 终态任务 approved / cancelled：即使预期 status 相同也必须拒绝。
        for terminal in ["approved", "cancelled"] {
            db.query("UPDATE review_tasks:t1 SET status = $status, current_node = 'pz'")
                .bind(("status", terminal))
                .await
                .unwrap()
                .check()
                .unwrap();
            let err = guarded_probe(
                &db,
                DELETE_RECORD_SQL,
                "rec_a",
                "t1",
                "pz",
                "PZ",
                terminal,
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("REVIEW_RECORD_STATE_CHANGED"), "{terminal}: {err}");
        }
        assert_eq!(record_ids(&db).await, vec!["rec_a", "rec_b", "rec_c"]);
    }

    /// #454：预检查之后别的节点先存了一版尺寸文档，事务里的版本核对要拒绝，记录和任务写一并回滚。
    #[tokio::test]
    async fn record_mutation_guard_rejects_stale_form_dimension_version() {
        let db = probe_db("records_dimension_guard").await;
        db.query(
            r#"
            CREATE review_tasks:t1 SET form_id='F-1', status='submitted', current_node='sh',
                requester_id='SJ', checker_id='JH', reviewer_id='JH', approver_id='SH';
            CREATE review_records:rec_jd SET task_id='t1', form_id='F-1', current_node='jd',
                operator_id='JH', dimension_document_version=1;
            CREATE review_records:rec_pz SET task_id='t1', form_id='F-1', current_node='pz',
                operator_id='SH', dimension_document_version=2;
        "#,
        )
        .await
        .expect("seed")
        .check()
        .expect("seed ok");
        let create = r#"
            CREATE ONLY type::record('review_records', $id) CONTENT {
                task_id: $task_id, form_id: $form_id, current_node: $current_node,
                operator_id: $operator_id, dimension_document_version: $dimension_document_base_version + 1
            } RETURN AFTER
        "#;
        let attempt = |base: u64| {
            let db = db.clone();
            async move {
                let response = db
                    .query(guarded_record_mutation_sql(create))
                    .bind(("id", "rec_sh"))
                    .bind(("task_id", "t1"))
                    .bind(("form_id", "F-1"))
                    .bind(("current_node", "sh"))
                    .bind(("operator_id", "SH"))
                    .bind(("expected_status", "submitted"))
                    .bind(("check_record_revision", true))
                    .bind(("record_base_revision", Option::<String>::None))
                    .bind(("check_dimension_version", true))
                    .bind(("dimension_document_base_version", base))
                    .await?;
                let mut response = check_record_response(response)?;
                response.take_serde::<Vec<ReviewRecordRow>>(GUARDED_BODY_RESULT_INDEX)
            }
        };

        let err = attempt(1).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("REVIEW_DIMENSION_VERSION_CONFLICT"),
            "{err}"
        );
        assert_eq!(record_ids(&db).await, vec!["rec_jd", "rec_pz"]);
        let mut response = db
            .query("SELECT VALUE record_write_revision FROM review_tasks:t1")
            .await
            .unwrap();
        let write_revision: Vec<Option<u64>> = response.take_serde(0).unwrap();
        assert_eq!(write_revision, vec![None], "任务的写入计数也要回滚");

        let rows = attempt(2).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].dimension_document_version, Some(3));
    }

    /// #446：整条快照修订 CAS 与持久化 RocksDB 并发保存验证。
    /// 并发验收设置 `AIOS_REVIEW_CAS_ENDPOINT=ws://127.0.0.1:18249` 连向独立 RocksDB SurrealDB 实例。
    #[tokio::test]
    async fn record_revision_cas_protects_stale_clients_and_delete_recreate() {
        let external = std::env::var("AIOS_REVIEW_CAS_ENDPOINT").ok();
        let test_db_name = format!("probe_{}", uuid::Uuid::new_v4().simple());
        let db = if let Some(endpoint) = external.as_ref() {
            assert_eq!(
                endpoint, "ws://127.0.0.1:18249",
                "只允许隔离验证端点，禁止使用业务库"
            );
            let db = surrealdb::engine::any::connect(endpoint).await.unwrap();
            db.use_ns("review_revision_probe")
                .use_db(test_db_name.clone())
                .await
                .unwrap();
            db
        } else {
            probe_db("record_revision_cas").await
        };
        let second_client = if let Some(endpoint) = external.as_ref() {
            let client = surrealdb::engine::any::connect(endpoint).await.unwrap();
            client
                .use_ns("review_revision_probe")
                .use_db(test_db_name)
                .await
                .unwrap();
            Some(client)
        } else {
            None
        };
        seed_guarded_records(&db).await;
        async fn save(
            db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
            baseline: Option<&str>,
            revision: &str,
            create: bool,
        ) -> Result<Vec<ReviewRecordRow>, surrealdb::Error> {
            let body = if create {
                "CREATE ONLY review_records:rec_a CONTENT {task_id:'t1', form_id:'F-1', current_node:'jd', operator_id:'JH', record_revision:$record_revision} RETURN AFTER"
            } else {
                "UPDATE review_records:rec_a MERGE {record_revision:$record_revision, note:$record_revision} WHERE string::trim(record_revision ?? '') = string::trim($record_base_revision ?? '') RETURN AFTER"
            };
            let response = db
                .query(guarded_record_mutation_sql(body))
                .bind(("id", "rec_a"))
                .bind(("task_id", "t1"))
                .bind(("form_id", "F-1"))
                .bind(("current_node", "jd"))
                .bind(("operator_id", "JH"))
                .bind(("expected_status", "submitted"))
                .bind(("check_record_revision", true))
                .bind(("record_base_revision", baseline.map(str::to_string)))
                .bind(("record_revision", revision.to_string()))
                .await?;
            check_record_response(response)?.take_serde(GUARDED_BODY_RESULT_INDEX)
        }
        // 旧记录无修订标识时允许一次迁移；随后省略基线的旧客户端也不能覆盖它。
        let saved = save(&db, None, "revision-1", false).await.unwrap();
        let wire = serde_json::to_value(confirmed_record_with_meta_from_row(
            saved.into_iter().next().unwrap(),
        ))
        .unwrap();
        assert_eq!(wire["recordRevision"], "revision-1");
        assert_eq!(wire["currentNode"], "jd");
        assert_eq!(wire["operatorId"], "JH");
        assert!(
            save(&db, None, "stale-client", false)
                .await
                .unwrap_err()
                .to_string()
                .contains("REVIEW_RECORD_REVISION_CONFLICT")
        );
        save(&db, Some("revision-1"), "revision-2", false)
            .await
            .unwrap();
        assert!(
            save(&db, Some("revision-1"), "old-tab", false)
                .await
                .is_err()
        );
        guarded_probe(
            &db,
            DELETE_RECORD_SQL,
            "rec_a",
            "t1",
            "jd",
            "JH",
            "submitted",
        )
        .await
        .unwrap();
        assert!(
            save(&db, Some("revision-2"), "resurrect", true)
                .await
                .is_err()
        );
        save(&db, None, "revision-3", true).await.unwrap();
        assert!(
            save(&db, Some("revision-2"), "aba-overwrite", false)
                .await
                .is_err()
        );
        // 两客户端读取相同基线同时保存：最多一笔提交。
        let (a, b) = if external.is_some() {
            tokio::join!(
                save(&db, Some("revision-3"), "winner-a", false),
                save(
                    second_client.as_ref().unwrap(),
                    Some("revision-3"),
                    "winner-b",
                    false
                )
            )
        } else {
            (
                save(&db, Some("revision-3"), "winner-a", false).await,
                save(&db, Some("revision-3"), "winner-b", false).await,
            )
        };
        assert_eq!(
            usize::from(a.as_ref().is_ok_and(|rows| rows.len() == 1))
                + usize::from(b.as_ref().is_ok_and(|rows| rows.len() == 1)),
            1,
            "a={a:?} b={b:?}"
        );
        let mut response = db
            .query("SELECT * FROM review_records:rec_a")
            .await
            .unwrap();
        let rows: Vec<ReviewRecordRow> = response.take_serde(0).unwrap();
        let committed_revision = a
            .as_ref()
            .ok()
            .and_then(|rows| rows.first())
            .and_then(|row| row.record_revision.as_ref())
            .or_else(|| {
                b.as_ref()
                    .ok()
                    .and_then(|rows| rows.first())
                    .and_then(|row| row.record_revision.as_ref())
            });
        assert_eq!(rows[0].record_revision.as_ref(), committed_revision);
        assert!([Some("winner-a"), Some("winner-b")].contains(&rows[0].record_revision.as_deref()));
        assert_eq!(record_ids(&db).await.len(), 3);
        if external.is_some() {
            let mut baseline = rows[0].record_revision.clone().unwrap();
            for round in 0..20 {
                let next_a = format!("round-{round}-a");
                let next_b = format!("round-{round}-b");
                let (a, b) = tokio::join!(
                    save(&db, Some(&baseline), &next_a, false),
                    save(
                        second_client.as_ref().unwrap(),
                        Some(&baseline),
                        &next_b,
                        false
                    )
                );
                assert_eq!(
                    usize::from(a.as_ref().is_ok_and(|rows| rows.len() == 1))
                        + usize::from(b.as_ref().is_ok_and(|rows| rows.len() == 1)),
                    1,
                    "round={round} a={a:?} b={b:?}"
                );
                let mut result = db
                    .query("SELECT * FROM review_records:rec_a")
                    .await
                    .unwrap();
                let latest: Vec<ReviewRecordRow> = result.take_serde(0).unwrap();
                baseline = latest[0].record_revision.clone().unwrap();
                let committed_revision = a
                    .as_ref()
                    .ok()
                    .and_then(|rows| rows.first())
                    .and_then(|row| row.record_revision.as_ref())
                    .or_else(|| {
                        b.as_ref()
                            .ok()
                            .and_then(|rows| rows.first())
                            .and_then(|row| row.record_revision.as_ref())
                    })
                    .unwrap();
                assert_eq!(&baseline, committed_revision);
                assert!([next_a, next_b].contains(&baseline));
            }
        }
    }

    /// 保存确认记录走 `CREATE ONLY … RETURN AFTER`，handler 用
    /// `take::<Vec<ReviewRecordRow>>(0)` 读回写入的那一行。`CREATE ONLY` 回的是**单对象**
    /// 而不是数组，两者在本仓 2.1.4 fork 下能否对上，决定了「写进去了却报
    /// 保存失败」这条路存不存在——RUS-244 的 pre_action 保存就挂在这儿。
    #[tokio::test]
    async fn create_only_return_after_reads_back_as_rows() {
        let db = probe_db("records_create_only").await;
        let mut response = db
            .query(
                "CREATE ONLY type::record('review_records', $id) CONTENT { \
                 task_id: $task_id, form_id: 'F-1', type: 'batch', annotations: [], \
                 dimension_document: { documentId: 'doc-1', records: [], schemaVersion: 2 }, \
                 dimension_document_version: 1, note: 'probe', current_node: 'jd', \
                 operator_id: 'JH', operator_name: 'JH', slot_key: 'F-1::jd::JH', \
                 snapshot_hash: 'h', confirmed_at: time::now() } RETURN AFTER",
            )
            .bind(("id", "slot-probe"))
            .bind(("task_id", "task-1"))
            .await
            .expect("CREATE ONLY 必须能被本仓解析器接受");

        let rows: Vec<ReviewRecordRow> = response
            .take_serde(0)
            .expect("CREATE ONLY 写进去的那一行必须能被 take::<Vec<_>> 读回来");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].dimension_document_version, Some(1));
    }

    /// `DELETE /api/review/records/clear-task/{task_id}`：只清当前节点本人的记录，保留其他节点和其他任务历史。
    #[tokio::test]
    async fn clear_task_records_sql_only_touches_that_task() {
        let db = probe_db("records_clear").await;
        seed_guarded_records(&db).await;

        let removed = guarded_probe(
            &db,
            CLEAR_TASK_RECORDS_SQL,
            "",
            "t1",
            "jd",
            "JH",
            "submitted",
        )
        .await
        .expect("清空语句必须能执行成功");
        assert_eq!(removed.len(), 1);
        assert_eq!(record_ids(&db).await, vec!["rec_b".to_string(), "rec_c".to_string()]);
    }

    #[test]
    fn test_confirmed_record_dimension_contract_is_camel_case_and_legacy_safe() {
        let legacy: ConfirmedRecordData = serde_json::from_value(json!({
            "taskId": "task-legacy",
            "type": "batch",
            "annotations": [],
            "cloudAnnotations": [],
            "rectAnnotations": [],
            "obbAnnotations": [],
            "measurements": [],
            "note": ""
        }))
        .expect("legacy confirmed record request");
        assert_eq!(legacy.dimension_document, None);
        assert_eq!(legacy.dimension_document_base_version, 0);

        let document = json!({
            "schemaVersion": 1,
            "documentId": "dimension-doc-1",
            "records": []
        });
        let request: ConfirmedRecordData = serde_json::from_value(json!({
            "taskId": "task-dimension",
            "type": "batch",
            "annotations": [],
            "cloudAnnotations": [],
            "rectAnnotations": [],
            "obbAnnotations": [],
            "measurements": [],
            "dimensionDocument": document,
            "dimensionDocumentBaseVersion": 4,
            "note": ""
        }))
        .expect("dimension confirmed record request");
        assert_eq!(request.dimension_document.as_ref(), Some(&document));
        assert_eq!(request.dimension_document_base_version, 4);

        let serialized = serde_json::to_value(request).expect("serialize confirmed record request");
        assert_eq!(serialized.get("dimensionDocument"), Some(&document));
        assert_eq!(
            serialized
                .get("dimensionDocumentBaseVersion")
                .and_then(Value::as_u64),
            Some(4)
        );
        assert!(serialized.get("dimension_document").is_none());
    }

    #[test]
    fn test_dimension_document_version_plan_covers_create_update_stale_and_legacy_preserve() {
        assert_eq!(
            plan_dimension_document_version(false, None, 0, true, 0),
            Ok(DimensionDocumentVersionPlan::Create { next_version: 1 })
        );
        assert_eq!(
            plan_dimension_document_version(true, Some(1), 1, true, 1),
            Ok(DimensionDocumentVersionPlan::Update {
                base_version: 1,
                next_version: 2,
            })
        );
        assert_eq!(
            plan_dimension_document_version(true, Some(2), 2, true, 1),
            Err(DimensionDocumentVersionConflict { latest_version: 2 })
        );
        assert_eq!(
            plan_dimension_document_version(true, None, 0, true, 0),
            Ok(DimensionDocumentVersionPlan::Update {
                base_version: 0,
                next_version: 1,
            })
        );
        assert_eq!(
            plan_dimension_document_version(true, Some(7), 9, false, 0),
            Ok(DimensionDocumentVersionPlan::Preserve { version: 7 })
        );
    }

    /// #454：下一节点槽位还没有记录时，基线等于单据最新版本就新建；槽位落后于单据时按单据版本判。
    #[test]
    fn test_dimension_document_version_plan_follows_form_latest_version() {
        assert_eq!(
            plan_dimension_document_version(false, None, 1, true, 1),
            Ok(DimensionDocumentVersionPlan::Create { next_version: 2 })
        );
        assert_eq!(
            plan_dimension_document_version(false, None, 2, true, 1),
            Err(DimensionDocumentVersionConflict { latest_version: 2 })
        );
        assert_eq!(
            plan_dimension_document_version(true, Some(1), 3, true, 3),
            Ok(DimensionDocumentVersionPlan::Update {
                base_version: 1,
                next_version: 4,
            })
        );
        assert_eq!(
            plan_dimension_document_version(true, Some(1), 3, true, 1),
            Err(DimensionDocumentVersionConflict { latest_version: 3 })
        );
    }

    #[test]
    fn test_dimension_document_changes_confirmed_record_snapshot_hash() {
        let document_a = json!({
            "schemaVersion": 1,
            "documentId": "dimension-doc",
            "records": [{ "id": "dimension-a" }]
        });
        let document_b = json!({
            "schemaVersion": 1,
            "documentId": "dimension-doc",
            "records": [{ "id": "dimension-b" }]
        });

        let hash_a = build_confirmed_record_snapshot_hash(
            "batch",
            &[],
            &[],
            &[],
            &[],
            &[],
            Some(&document_a),
            "",
        );
        let hash_b = build_confirmed_record_snapshot_hash(
            "batch",
            &[],
            &[],
            &[],
            &[],
            &[],
            Some(&document_b),
            "",
        );

        assert_ne!(hash_a, hash_b);
    }
}
