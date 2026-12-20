use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::datetime_to_millis;

/// 工作流步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowStep {
    pub node: String,            // 节点: sj/jd/sh/pz
    pub action: String,          // 动作: submit/return/approve/reject
    pub operator_id: String,     // 操作人ID
    pub operator_name: String,   // 操作人姓名
    pub comment: Option<String>, // 备注
    #[serde(serialize_with = "serialize_beijing_datetime_millis")]
    pub timestamp: i64, // 时间戳
}

/// 工作流节点顺序常量
pub const WORKFLOW_NODES: [&str; 4] = ["sj", "jd", "sh", "pz"];

/// 获取节点显示名称
pub fn get_node_display_name(node: &str) -> &'static str {
    match node {
        "sj" => "编制",
        "jd" => "校对",
        "sh" => "审核",
        "pz" => "批准",
        _ => "未知",
    }
}

/// 组件信息
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComponent {
    pub id: String,
    pub name: String,
    pub ref_no: String,
    #[serde(default)]
    pub r#type: String,
}

/// 附件信息
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAttachment {
    pub id: String,
    pub name: String,
    pub url: String,
    pub size: Option<i64>,
    pub mime_type: Option<String>,
    /// 上传时间（毫秒时间戳）；旧数据可能缺失
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploaded_at: Option<i64>,
}

/// 提资单
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewTask {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clearance_recheck_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clearance_recheck_state: Option<String>,
    pub id: String,
    #[serde(default)]
    pub form_id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub model_name: String,
    #[serde(default = "default_status")]
    pub status: String,
    #[serde(default = "default_priority")]
    pub priority: String,
    pub requester_id: String,
    pub requester_name: String,
    /// 校核人 ID（jd 节点负责人）
    #[serde(default)]
    pub checker_id: String,
    #[serde(default)]
    pub checker_name: String,
    /// 审核人 ID（sh 节点负责人）
    #[serde(default)]
    pub approver_id: String,
    #[serde(default)]
    pub approver_name: String,
    /// 兼容旧字段（语义等同 checker_id）
    #[serde(default)]
    pub reviewer_id: String,
    #[serde(default)]
    pub reviewer_name: String,
    #[serde(default)]
    pub components: Vec<ReviewComponent>,
    pub attachments: Option<Vec<ReviewAttachment>>,
    pub review_comment: Option<String>,
    #[serde(serialize_with = "serialize_beijing_datetime_millis")]
    pub created_at: i64,
    #[serde(serialize_with = "serialize_beijing_datetime_millis")]
    pub updated_at: i64,
    #[serde(serialize_with = "serialize_optional_beijing_datetime_millis")]
    pub due_date: Option<i64>,
    #[serde(default = "default_current_node")]
    pub current_node: String,
    #[serde(default)]
    pub workflow_history: Vec<WorkflowStep>,
    pub return_reason: Option<String>,
}

pub(crate) fn default_current_node() -> String {
    "sj".to_string()
}

pub(crate) fn default_status() -> String {
    "draft".to_string()
}

pub(crate) fn format_beijing_datetime_millis(millis: i64) -> String {
    let Some(utc_dt) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis) else {
        return String::new();
    };
    let Some(beijing_offset) = chrono::FixedOffset::east_opt(8 * 3600) else {
        return String::new();
    };

    utc_dt
        .with_timezone(&beijing_offset)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub(crate) fn serialize_beijing_datetime_millis<S>(
    millis: &i64,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&format_beijing_datetime_millis(*millis))
}

pub(crate) fn serialize_optional_beijing_datetime_millis<S>(
    millis: &Option<i64>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    match millis {
        Some(value) => serializer.serialize_some(&format_beijing_datetime_millis(*value)),
        None => serializer.serialize_none(),
    }
}

pub(crate) fn default_priority() -> String {
    "medium".to_string()
}

/// 任务列表响应
#[derive(Debug, Serialize)]
pub struct TaskListResponse {
    pub success: bool,
    pub tasks: Vec<ReviewTask>,
    pub total: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// 单个任务响应
#[derive(Debug, Serialize)]
pub struct TaskResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<ReviewTask>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// 操作响应
#[derive(Debug, Serialize)]
pub struct ActionResponse {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// 查询参数
#[derive(Debug, Deserialize)]
pub struct TaskListQuery {
    pub status: Option<String>,
    pub priority: Option<String>,
    pub requester_id: Option<String>,
    pub checker_id: Option<String>,
    pub approver_id: Option<String>,
    pub reviewer_id: Option<String>,
    #[serde(alias = "formId")]
    pub form_id: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct TaskRow {
    pub(crate) clearance_recheck_run: Option<String>,
    pub(crate) clearance_recheck_state: Option<String>,
    pub(crate) id: surrealdb::sql::Thing,
    pub(crate) form_id: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) model_name: Option<String>,
    pub(crate) status: Option<String>,
    pub(crate) priority: Option<String>,
    pub(crate) requester_id: Option<String>,
    pub(crate) requester_name: Option<String>,
    pub(crate) checker_id: Option<String>,
    pub(crate) checker_name: Option<String>,
    pub(crate) approver_id: Option<String>,
    pub(crate) approver_name: Option<String>,
    pub(crate) reviewer_id: Option<String>,
    pub(crate) reviewer_name: Option<String>,
    pub(crate) components: Option<Vec<ReviewComponent>>,
    pub(crate) attachments: Option<Vec<ReviewAttachment>>,
    pub(crate) review_comment: Option<String>,
    pub(crate) created_at: Option<surrealdb::sql::Datetime>,
    pub(crate) updated_at: Option<surrealdb::sql::Datetime>,
    /// Historical writes stored RFC3339 strings; the 2.1.4 serde bridge
    /// delivers datetime/string values as strings and numeric epochs as numbers.
    pub(crate) due_date: Option<Value>,
    pub(crate) current_node: Option<String>,
    pub(crate) workflow_history: Option<Vec<WorkflowStep>>,
    pub(crate) return_reason: Option<String>,
}

impl TaskRow {
    pub(crate) fn to_review_task(self) -> ReviewTask {
        let id = match &self.id.id {
            surrealdb::sql::Id::String(s) => s.clone(),
            other => format!("{:?}", other),
        };
        let checker_id = self
            .checker_id
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| self.reviewer_id.clone())
            .unwrap_or_default();
        let checker_name = self
            .checker_name
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| self.reviewer_name.clone())
            .unwrap_or_default();
        ReviewTask {
            clearance_recheck_run: self.clearance_recheck_run,
            clearance_recheck_state: self.clearance_recheck_state,
            id,
            form_id: self.form_id.unwrap_or_default(),
            title: self.title.unwrap_or_default(),
            description: self.description.unwrap_or_default(),
            model_name: self.model_name.unwrap_or_default(),
            status: self.status.unwrap_or_else(default_status),
            priority: self.priority.unwrap_or_else(default_priority),
            requester_id: self.requester_id.unwrap_or_default(),
            requester_name: self.requester_name.unwrap_or_default(),
            checker_id: checker_id.clone(),
            checker_name: checker_name.clone(),
            approver_id: self.approver_id.unwrap_or_default(),
            approver_name: self.approver_name.unwrap_or_default(),
            reviewer_id: self.reviewer_id.unwrap_or(checker_id),
            reviewer_name: self.reviewer_name.unwrap_or(checker_name),
            components: self.components.unwrap_or_default(),
            attachments: self.attachments,
            review_comment: self.review_comment,
            created_at: datetime_to_millis(&self.created_at),
            updated_at: datetime_to_millis(&self.updated_at),
            due_date: self.due_date.as_ref().and_then(value_to_timestamp_millis),
            current_node: self.current_node.unwrap_or_else(default_current_node),
            workflow_history: self.workflow_history.unwrap_or_default(),
            return_reason: self.return_reason,
        }
    }
}

pub(crate) fn value_to_timestamp_millis(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|v| i64::try_from(v).ok())),
        Value::String(s) => s.parse::<i64>().ok().or_else(|| {
            chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|dt| dt.timestamp_millis())
        }),
        Value::Object(map) => map
            .get("$surrealdb::private::sql::Datetime")
            .and_then(value_to_timestamp_millis)
            .or_else(|| map.get("datetime").and_then(value_to_timestamp_millis))
            .or_else(|| map.get("value").and_then(value_to_timestamp_millis)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_node_display_name() {
        assert_eq!(get_node_display_name("sj"), "编制");
        assert_eq!(get_node_display_name("jd"), "校对");
        assert_eq!(get_node_display_name("sh"), "审核");
        assert_eq!(get_node_display_name("pz"), "批准");
        assert_eq!(get_node_display_name("invalid"), "未知");
    }

    #[test]
    fn test_workflow_nodes_order() {
        assert_eq!(WORKFLOW_NODES, ["sj", "jd", "sh", "pz"]);
        assert_eq!(WORKFLOW_NODES.len(), 4);
    }

    #[test]
    fn test_default_values() {
        assert_eq!(default_priority(), "medium");
        assert_eq!(default_status(), "draft");
        assert_eq!(default_current_node(), "sj");
    }

    #[test]
    fn test_task_row_to_review_task_compat() {
        let row = TaskRow {
            clearance_recheck_run: None,
            clearance_recheck_state: None,
            id: surrealdb::sql::Thing::from(("review_tasks", "task-123")),
            form_id: Some("form-456".to_string()),
            title: Some("Test Task".to_string()),
            description: None,
            model_name: Some("Model A".to_string()),
            status: Some("draft".to_string()),
            priority: Some("high".to_string()),
            requester_id: Some("user-1".to_string()),
            requester_name: Some("张三".to_string()),
            checker_id: None,
            checker_name: None,
            approver_id: Some("user-3".to_string()),
            approver_name: Some("王五".to_string()),
            reviewer_id: Some("user-2".to_string()),
            reviewer_name: Some("李四".to_string()),
            components: None,
            attachments: None,
            review_comment: None,
            created_at: None,
            updated_at: None,
            due_date: None,
            current_node: Some("jd".to_string()),
            workflow_history: None,
            return_reason: None,
        };

        let task = row.to_review_task();

        assert_eq!(task.id, "task-123");
        assert_eq!(task.form_id, "form-456");
        assert_eq!(task.title, "Test Task");
        assert_eq!(task.model_name, "Model A");
        assert_eq!(task.status, "draft");
        assert_eq!(task.priority, "high");
        assert_eq!(task.current_node, "jd");
        assert_eq!(task.checker_id, "user-2");
        assert_eq!(task.checker_name, "李四");
        assert_eq!(task.approver_id, "user-3");
        assert_eq!(task.approver_name, "王五");
        assert_eq!(task.reviewer_id, "user-2");
        assert_eq!(task.reviewer_name, "李四");
    }

    #[test]
    fn test_task_row_to_review_task_checker_preferred() {
        let row = TaskRow {
            clearance_recheck_run: None,
            clearance_recheck_state: None,
            id: surrealdb::sql::Thing::from(("review_tasks", "task-789")),
            form_id: None,
            title: Some("Task with checker".to_string()),
            description: None,
            model_name: None,
            status: None,
            priority: None,
            requester_id: None,
            requester_name: None,
            checker_id: Some("checker-1".to_string()),
            checker_name: Some("校核员".to_string()),
            approver_id: Some("approver-1".to_string()),
            approver_name: Some("审核员".to_string()),
            reviewer_id: Some("old-reviewer".to_string()),
            reviewer_name: Some("旧审核人".to_string()),
            components: None,
            attachments: None,
            review_comment: None,
            created_at: None,
            updated_at: None,
            due_date: None,
            current_node: None,
            workflow_history: None,
            return_reason: None,
        };

        let task = row.to_review_task();

        assert_eq!(task.checker_id, "checker-1");
        assert_eq!(task.checker_name, "校核员");
        assert_eq!(task.approver_id, "approver-1");
        assert_eq!(task.reviewer_id, "old-reviewer");
        assert_eq!(task.reviewer_name, "旧审核人");
        assert_eq!(task.status, "draft");
        assert_eq!(task.priority, "medium");
        assert_eq!(task.current_node, "sj");
    }

    /// 验证 `TaskRow` 经 2.1.4 fork serde 桥读取 RFC3339 字符串、原生 datetime 与缺省 `due_date`。
    #[tokio::test]
    async fn task_row_reads_every_due_date_shape_through_the_sdk_bridge() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem 引擎应能启动（kv-mem feature）");
        db.use_ns("review_probe")
            .use_db("task_row_due_date")
            .await
            .expect("use ns/db");

        let due_string = "2026-09-20T08:00:00+00:00";
        let due_datetime = chrono::DateTime::parse_from_rfc3339("2026-09-21T08:00:00Z")
            .expect("rfc3339")
            .with_timezone(&chrono::Utc);
        db.query(
            "CREATE type::thing('review_tasks', 'due-string') SET title = 'string', created_at = time::now(), due_date = $due_string; \
             CREATE type::thing('review_tasks', 'due-datetime') SET title = 'datetime', created_at = time::now(), due_date = $due_datetime; \
             CREATE type::thing('review_tasks', 'due-none') SET title = 'none', created_at = time::now();",
        )
        .bind(("due_string", due_string))
        .bind(("due_datetime", surrealdb::sql::Datetime::from(due_datetime)))
        .await
        .expect("seed 应执行")
        .check()
        .expect("seed 三条语句都应成功");

        let mut response = db
            .query("SELECT * FROM review_tasks ORDER BY title ASC")
            .await
            .expect("SELECT 应执行");
        let rows: Vec<TaskRow> = response.take(0).expect(
            "整页 TaskRow 必须能经 serde 桥读出：一行 due_date 读不出会让整页为空、写操作 404",
        );
        let tasks: Vec<ReviewTask> = rows.into_iter().map(TaskRow::to_review_task).collect();
        assert_eq!(tasks.len(), 3, "{tasks:?}");
        let by_id = |id: &str| {
            tasks
                .iter()
                .find(|task| task.id == id)
                .unwrap_or_else(|| panic!("missing {id}: {tasks:?}"))
        };
        assert_eq!(
            by_id("due-string").due_date,
            Some(
                chrono::DateTime::parse_from_rfc3339(due_string)
                    .unwrap()
                    .timestamp_millis()
            ),
            "RFC 3339 字符串形态（现役写法）"
        );
        assert_eq!(
            by_id("due-datetime").due_date,
            Some(due_datetime.timestamp_millis()),
            "原生 datetime 形态"
        );
        assert_eq!(by_id("due-none").due_date, None, "缺省形态");
        let json = serde_json::to_value(by_id("due-string")).expect("serialize");
        assert_eq!(json["dueDate"], "2026-09-20 16:00:00");
    }
}
