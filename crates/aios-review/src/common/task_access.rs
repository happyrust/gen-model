use aios_surreal_compat::TakeSerde;
use anyhow::Result;
use axum::http::StatusCode;
use log::warn;
use serde::Deserialize;

use crate::auth::TokenClaims;
use crate::db::{await_review_query, await_review_query_long, fresh_review_db};

use super::normalize_optional_string;
use super::types::{
    ReviewTask, TaskRow, default_current_node, default_status, get_node_display_name,
};

pub(crate) async fn query_review_task_page(
    where_clause: &str,
    bindings: &[(&'static str, String)],
    limit: i64,
    offset: i64,
) -> anyhow::Result<Vec<ReviewTask>> {
    let db = fresh_review_db().await?;
    let data_sql = format!(
        "SELECT * FROM review_tasks {} ORDER BY created_at DESC LIMIT {} START {}",
        where_clause, limit, offset
    );
    let mut q = db.query(&data_sql);
    for (name, value) in bindings {
        q = q.bind((*name, value.clone()));
    }

    let mut response = await_review_query_long("review.tasks.page", q).await?;
    let rows: Vec<TaskRow> = match response.take_serde(0) {
        Ok(rows) => rows,
        Err(deser_err) => {
            warn!(
                "Failed to deserialize review_tasks page (limit={}, offset={}): {}",
                limit, offset, deser_err
            );
            Vec::new()
        }
    };
    Ok(rows.into_iter().map(|row| row.to_review_task()).collect())
}

/// Maximum number of single-row probes allowed when the bulk page query returns
/// zero rows but `count()` reports rows exist.
pub(crate) const REVIEW_TASK_FALLBACK_PROBE_CAP: i64 = 50;

pub(crate) async fn recover_review_task_page_with_row_probes(
    where_clause: &str,
    bindings: &[(&'static str, String)],
    offset: i64,
    limit: i64,
    total: i64,
) -> (Vec<ReviewTask>, usize) {
    let mut recovered = Vec::new();
    let mut skipped_rows = 0usize;
    let mut probe_offset = offset.max(0);
    let probe_end = total.max(0);
    let max_probe_count = limit.max(0).min(REVIEW_TASK_FALLBACK_PROBE_CAP);
    let probe_budget_end = probe_offset.saturating_add(max_probe_count);

    while probe_offset < probe_end
        && probe_offset < probe_budget_end
        && (recovered.len() as i64) < max_probe_count
    {
        match query_review_task_page(where_clause, bindings, 1, probe_offset).await {
            Ok(mut rows) if !rows.is_empty() => recovered.push(rows.remove(0)),
            Ok(_) => skipped_rows += 1,
            Err(error) => {
                warn!(
                    "Failed to probe review task row at offset {} during fallback recovery: {}",
                    probe_offset, error
                );
                skipped_rows += 1;
                break;
            }
        }
        probe_offset += 1;
    }

    if probe_offset < probe_end && (recovered.len() as i64) >= max_probe_count {
        warn!(
            "Review task fallback recovery hit probe cap {} (total={}, requested_limit={}); returning partial page to avoid ws channel exhaustion",
            max_probe_count, total, limit
        );
    }

    (recovered, skipped_rows)
}

#[derive(Debug, Clone)]
pub(crate) struct TaskRecordContext {
    pub(crate) form_id: String,
    pub(crate) status: String,
    pub(crate) current_node: String,
    pub(crate) requester_id: String,
    pub(crate) checker_id: String,
    pub(crate) reviewer_id: String,
    pub(crate) approver_id: String,
}

pub(crate) async fn lookup_task_record_context(
    id: &str,
) -> anyhow::Result<Option<TaskRecordContext>> {
    #[derive(Debug, Deserialize)]
    struct TaskContextRow {
        form_id: Option<String>,
        status: Option<String>,
        current_node: Option<String>,
        requester_id: Option<String>,
        checker_id: Option<String>,
        reviewer_id: Option<String>,
        approver_id: Option<String>,
    }

    let db = fresh_review_db().await?;
    let mut resp = await_review_query(
        "review.tasks.context",
        db.query(
            "SELECT form_id, status, current_node, requester_id, checker_id, reviewer_id, approver_id FROM review_tasks WHERE record::id(id) = $id AND (deleted IS NONE OR deleted = false) LIMIT 1",
        )
        .bind(("id", id.to_string())),
    )
    .await?;
    let rows: Vec<TaskContextRow> = resp.take_serde(0).unwrap_or_default();
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let form_id = normalize_optional_string(row.form_id).unwrap_or_default();
    let current_node =
        normalize_optional_string(row.current_node).unwrap_or_else(default_current_node);
    Ok(Some(TaskRecordContext {
        form_id,
        status: normalize_optional_string(row.status).unwrap_or_else(default_status),
        current_node,
        requester_id: normalize_optional_string(row.requester_id).unwrap_or_default(),
        checker_id: normalize_optional_string(row.checker_id).unwrap_or_default(),
        reviewer_id: normalize_optional_string(row.reviewer_id).unwrap_or_default(),
        approver_id: normalize_optional_string(row.approver_id).unwrap_or_default(),
    }))
}

/// 节点 → 负责人的唯一口径（sj=发起人、jd=校核人且缺失时回退 reviewer、sh|pz=审核人）。
pub(crate) fn current_node_owner_of<'a>(
    requester_id: &'a str,
    checker_id: &'a str,
    reviewer_id: &'a str,
    approver_id: &'a str,
    current_node: &str,
) -> (&'a str, &'static str) {
    match current_node {
        "sj" => (requester_id, "requester"),
        "jd" => {
            if !checker_id.is_empty() {
                (checker_id, "checker")
            } else {
                (reviewer_id, "reviewer")
            }
        }
        "sh" | "pz" => (approver_id, "approver"),
        _ => ("", "none"),
    }
}

pub(crate) fn current_node_owner_for_task_row<'a>(
    task: &'a TaskRow,
    current_node: &str,
) -> (&'a str, &'static str) {
    let field = |value: &'a Option<String>| value.as_deref().map(str::trim).unwrap_or_default();
    current_node_owner_of(
        field(&task.requester_id),
        field(&task.checker_id),
        field(&task.reviewer_id),
        field(&task.approver_id),
        current_node,
    )
}

/// 当 JWT user_id 与节点指定的 owner_id 不一致时，给调用方一条能定位真正问题的错误消息。
pub(crate) fn format_owner_mismatch_error(
    operator_user: &str,
    current_node: &str,
    owner_id: &str,
    owner_source: &'static str,
) -> String {
    let node_name = get_node_display_name(current_node);
    if owner_id.is_empty() {
        return format!(
            "权限不足：当前节点「{}」({}) 的 {} 字段为空，无法识别本节点负责人；\
             当前 JWT user_id={}。外部驱动模式下节点负责人由 PMS 在 \
             sync(active/agree/return) 调用时通过 next_step.assignee_id 显式同步给 plant3d；\
             若该 task 尚未经过对应 sync，请改用 POST /api/review/workflow/sync 推进流程。",
            node_name, current_node, owner_source, operator_user
        );
    }
    format!(
        "权限不足：用户 {} 不是「{}」({}) 节点的负责人（节点指定的 {} = {}）。\
         该接口仅供内部模式使用，要求 JWT user_id 与 task.{}_id 完全一致。\
         外部驱动模式（PMS 嵌入态）下，状态变更必须经过 \
         POST /api/review/workflow/sync，由 PMS 显式声明 actor 并通过 next_step 推进；\
         浏览器侧的 /tasks/{{id}}/{{submit,return,approve,reject}} 不适用于外部驱动场景。",
        operator_user, node_name, current_node, owner_source, owner_id, owner_source
    )
}

/// 任务写操作的操作者授权。
pub(crate) async fn authorize_task_write(
    id: &str,
    claims: &TokenClaims,
) -> Result<TaskRow, (StatusCode, String)> {
    let get_sql = "SELECT * FROM review_tasks WHERE record::id(id) = $id AND (deleted IS NONE OR deleted = false) LIMIT 1";
    let db = fresh_review_db().await.map_err(|e| {
        (
            StatusCode::GATEWAY_TIMEOUT,
            format!("连接校审数据库超时: {}", e),
        )
    })?;
    let mut resp = await_review_query(
        "review.tasks.authorize.get",
        db.query(get_sql).bind(("id", id.to_string())),
    )
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("查询任务失败: {}", e),
        )
    })?;
    let rows: Vec<TaskRow> = resp.take_serde(0).unwrap_or_default();
    let task = rows
        .into_iter()
        .next()
        .ok_or_else(|| (StatusCode::NOT_FOUND, format!("任务不存在或已删除: {}", id)))?;

    let current_node = task
        .current_node
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("sj")
        .to_string();
    let (owner_ref, _owner_source) = current_node_owner_for_task_row(&task, &current_node);
    let owner_id = owner_ref.to_string();

    let field = |v: &Option<String>| v.as_deref().map(str::trim).unwrap_or("").to_string();
    let requester = field(&task.requester_id);
    let checker = field(&task.checker_id);
    let approver = field(&task.approver_id);
    let reviewer = field(&task.reviewer_id);

    let any_owner_configured = [&requester, &checker, &approver, &reviewer]
        .iter()
        .any(|s| !s.is_empty());
    if !any_owner_configured {
        return Ok(task);
    }

    let actor = claims.user_id.trim();
    if !actor.is_empty() && (actor == owner_id || actor == requester) {
        Ok(task)
    } else {
        Err((
            StatusCode::FORBIDDEN,
            format!(
                "权限不足：用户 {} 既不是任务发起人（{}）也不是当前节点「{}」负责人（{}），无权执行该写操作。\
                 外部驱动（PMS 嵌入态）请改用 POST /api/review/workflow/sync 推进。",
                if actor.is_empty() { "<空>" } else { actor },
                if requester.is_empty() {
                    "<空>"
                } else {
                    requester.as_str()
                },
                current_node,
                if owner_id.is_empty() {
                    "<空>"
                } else {
                    owner_id.as_str()
                },
            ),
        ))
    }
}

pub(crate) fn current_node_owner_for_task_context<'a>(
    context: &'a TaskRecordContext,
    current_node: &str,
) -> (&'a str, &'static str) {
    current_node_owner_of(
        context.requester_id.trim(),
        context.checker_id.trim(),
        context.reviewer_id.trim(),
        context.approver_id.trim(),
        current_node,
    )
}

pub(crate) async fn lookup_task_form_id(id: &str) -> Option<String> {
    lookup_task_record_context(id)
        .await
        .ok()
        .flatten()
        .map(|context| context.form_id)
        .filter(|s| !s.trim().is_empty())
}
