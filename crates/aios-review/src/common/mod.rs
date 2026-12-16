//! 校审域各子模块共用的契约类型、附件规则、任务查询与持久层接缝。

mod attachment_rules;
mod task_access;
mod types;

pub(crate) use super::db::{await_review_query, await_review_query_long, fresh_review_db};
pub(crate) use super::schema::review_workflow_history_schema_ready;

pub(crate) use attachment_rules::{
    REVIEW_ATTACHMENT_ALLOWED_EXTENSIONS, REVIEW_ATTACHMENT_BODY_LIMIT_BYTES,
    REVIEW_ATTACHMENT_MAX_FILE_BYTES, attachment_content_matches_extension,
    hydrate_task_attachments, mime_type_for_extension,
};
pub(crate) use task_access::{
    TaskRecordContext, authorize_task_write, current_node_owner_for_task_context,
    current_node_owner_for_task_row, current_node_owner_of, format_owner_mismatch_error,
    lookup_task_form_id, lookup_task_record_context, query_review_task_page,
    recover_review_task_page_with_row_probes,
};
pub(crate) use types::{
    TaskRow, default_priority, format_beijing_datetime_millis, serialize_beijing_datetime_millis,
};
pub use types::{
    ActionResponse, ReviewAttachment, ReviewComponent, ReviewTask, TaskListQuery, TaskListResponse,
    TaskResponse, WORKFLOW_NODES, WorkflowStep, get_node_display_name,
};

pub(crate) fn datetime_to_millis(dt: &Option<surrealdb::types::Datetime>) -> i64 {
    dt.as_ref()
        .map(|d| d.timestamp_millis())
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis())
}

/// 显示名兜底：有非空名字用名字，否则退回 id。
pub(crate) fn preferred_name(value: Option<&str>, fallback: &str) -> String {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

pub(crate) fn normalize_optional_string(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

pub(crate) fn record_id_to_string(id: surrealdb::types::RecordId) -> String {
    match id.key {
        surrealdb::types::RecordIdKey::String(value) => value,
        other => format!("{:?}", other),
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    fn surrealql_literals(source: &str) -> Vec<(usize, String)> {
        const KEYWORDS: [&str; 12] = [
            "SELECT", "UPDATE", "CREATE", "DELETE", "INSERT", "UPSERT", "LET ", "BEGIN", "RETURN",
            "DEFINE", "IF ", "RELATE",
        ];
        let bytes = source.as_bytes();
        let mut out = Vec::new();
        let mut i = 0usize;
        let line_of = |at: usize| source[..at].matches('\n').count() + 1;
        while i < bytes.len() {
            if source[i..].starts_with("r#\"") {
                let start = i + 3;
                let Some(len) = source[start..].find("\"#") else {
                    break;
                };
                out.push((line_of(i), source[start..start + len].to_string()));
                i = start + len + 2;
            } else if bytes[i] == b'"' {
                let mut text = String::new();
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] != b'"' {
                    if bytes[j] == b'\\' {
                        match bytes.get(j + 1) {
                            Some(b'\n') | Some(b'\r') => {
                                j += 1;
                                while j < bytes.len() && (bytes[j] as char).is_whitespace() {
                                    j += 1;
                                }
                                continue;
                            }
                            Some(b'n') => text.push('\n'),
                            Some(&c) => text.push(c as char),
                            None => {}
                        }
                        j += 2;
                        continue;
                    }
                    let ch = source[j..].chars().next().unwrap();
                    text.push(ch);
                    j += ch.len_utf8();
                }
                out.push((line_of(i), text));
                i = j + 1;
            } else {
                i += source[i..].chars().next().map_or(1, char::len_utf8);
            }
        }
        out.into_iter()
            .filter(|(_, text)| {
                let head = text.trim_start();
                KEYWORDS.iter().any(|k| head.starts_with(k)) && text.contains("review_")
            })
            .collect()
    }

    #[test]
    fn every_static_surrealql_literal_in_review_handlers_parses_under_the_bundled_engine() {
        let sources: [(&str, &str); 9] = [
            ("tasks.rs", include_str!("../tasks.rs")),
            ("records.rs", include_str!("../records.rs")),
            ("comments.rs", include_str!("../comments.rs")),
            ("annotation_state.rs", include_str!("../annotation_state.rs")),
            ("attachments.rs", include_str!("../attachments.rs")),
            ("sync.rs", include_str!("../sync.rs")),
            ("users.rs", include_str!("../users.rs")),
            ("common/attachment_rules.rs", include_str!("attachment_rules.rs")),
            ("common/task_access.rs", include_str!("task_access.rs")),
        ];
        let (mut parsed, mut templates) = (0usize, 0usize);
        let mut failures = Vec::new();
        for (file, source) in sources {
            for (line, sql) in surrealql_literals(&strip_comments(source)) {
                if sql.contains("{}") {
                    templates += 1;
                    continue;
                }
                match surrealdb_expr::parser::parse(&sql) {
                    Ok(_) => parsed += 1,
                    Err(error) => failures.push(format!("{file}:{line}: {error}\n    {sql}")),
                }
            }
        }
        println!("surrealql literals: parsed={parsed} format_templates_skipped={templates}");
        assert!(
            parsed >= 40,
            "扫描器没认出足够的 SurrealQL 字面量（parsed={parsed}），扫描器本身坏了"
        );
        assert!(
            failures.is_empty(),
            "以下 SurrealQL 在SurrealDB 4.0.2 下解析失败（运行时会整条 500）：\n{}",
            failures.join("\n")
        );
    }

    const REVIEW_CONTRACT_ROUTES: &[(&str, &str, &str)] = &[
        ("auth.rs", "post", "/api/auth/token"),
        ("auth.rs", "post", "/api/auth/verify"),
        ("users.rs", "get", "/api/users"),
        ("users.rs", "get", "/api/users/me"),
        ("users.rs", "get", "/api/users/reviewers"),
        ("tasks.rs", "post", "/api/review/tasks"),
        ("tasks.rs", "get", "/api/review/tasks"),
        ("tasks.rs", "get", "/api/review/tasks/{id}"),
        ("tasks.rs", "patch", "/api/review/tasks/{id}"),
        ("tasks.rs", "delete", "/api/review/tasks/{id}"),
        ("tasks.rs", "post", "/api/review/tasks/{id}/start-review"),
        ("tasks.rs", "post", "/api/review/tasks/{id}/approve"),
        ("tasks.rs", "post", "/api/review/tasks/{id}/reject"),
        ("tasks.rs", "post", "/api/review/tasks/{id}/cancel"),
        ("tasks.rs", "get", "/api/review/tasks/{id}/history"),
        ("tasks.rs", "post", "/api/review/tasks/{id}/submit"),
        ("tasks.rs", "post", "/api/review/tasks/{id}/return"),
        ("tasks.rs", "get", "/api/review/tasks/{id}/workflow"),
        ("tasks.rs", "get", "/api/review/tasks/returned"),
        ("tasks.rs", "post", "/api/review/tasks/batch-reactivate"),
        ("records.rs", "post", "/api/review/records"),
        ("records.rs", "get", "/api/review/records/by-task/{task_id}"),
        ("records.rs", "delete", "/api/review/records/item/{record_id}"),
        ("records.rs", "delete", "/api/review/records/clear-task/{task_id}"),
        ("comments.rs", "post", "/api/review/comments"),
        ("comments.rs", "get", "/api/review/comments/by-annotation/{annotation_id}"),
        ("comments.rs", "delete", "/api/review/comments/item/{comment_id}"),
        ("comments.rs", "patch", "/api/review/comments/item/{comment_id}"),
        ("comments.rs", "patch", "/api/review/annotations/{annotation_id}"),
        ("comments.rs", "patch", "/api/review/annotations/{annotation_id}/severity"),
        ("annotation_state.rs", "post", "/api/review/annotation-states/apply"),
        ("annotation_state.rs", "get", "/api/review/annotation-states"),
        ("attachments.rs", "post", "/api/review/attachments"),
        ("attachments.rs", "delete", "/api/review/attachments/{attachment_id}"),
        ("sync.rs", "post", "/api/review/sync/export"),
        ("sync.rs", "post", "/api/review/sync/import"),
        ("lib.rs", "get", "/api/review/health"),
    ];

    fn router_fn_body<'a>(file: &str, source: &'a str, marker: &str) -> &'a str {
        source
            .split_once(marker)
            .unwrap_or_else(|| panic!("{file}: 找不到路由函数签名 `{marker}`"))
            .1
            .split_once("\n}")
            .unwrap_or_else(|| panic!("{file}: 路由函数体没有闭合"))
            .0
    }

    fn strip_comments(body: &str) -> String {
        let mut out = String::with_capacity(body.len());
        let mut chars = body.chars().peekable();
        let (mut in_string, mut in_line, mut in_block) = (false, false, false);
        while let Some(c) = chars.next() {
            if in_line {
                if c == '\n' {
                    in_line = false;
                    out.push('\n');
                }
            } else if in_block {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    in_block = false;
                } else if c == '\n' {
                    out.push('\n');
                }
            } else if in_string {
                out.push(c);
                if c == '\\' {
                    out.extend(chars.next());
                } else if c == '"' {
                    in_string = false;
                }
            } else {
                match c {
                    '"' => {
                        in_string = true;
                        out.push(c);
                    }
                    '/' if chars.peek() == Some(&'/') => {
                        chars.next();
                        in_line = true;
                    }
                    '/' if chars.peek() == Some(&'*') => {
                        chars.next();
                        in_block = true;
                    }
                    _ => out.push(c),
                }
            }
        }
        out
    }

    fn route_calls<'a>(file: &str, body: &'a str) -> Vec<&'a str> {
        let bytes = body.as_bytes();
        let mut calls = Vec::new();
        let mut cursor = 0usize;
        while let Some(offset) = body[cursor..].find(".route(") {
            let open = cursor + offset + ".route(".len();
            let mut depth = 1usize;
            let mut in_string = false;
            let mut at = open;
            while at < bytes.len() {
                match bytes[at] {
                    b'"' => in_string = !in_string,
                    b'(' if !in_string => depth += 1,
                    b')' if !in_string => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            assert_eq!(depth, 0, "{file}: `.route(` 括号没有配平");
            calls.push(&body[open..at]);
            cursor = at;
        }
        calls
    }

    fn route_path<'a>(file: &str, call: &'a str) -> &'a str {
        let rest = &call[call
            .find('"')
            .unwrap_or_else(|| panic!("{file}: `.route(` 第一个实参不是路径字面量：{call}"))
            + 1..];
        &rest[..rest
            .find('"')
            .unwrap_or_else(|| panic!("{file}: 路径字面量没有闭合：{call}"))]
    }

    fn route_methods(call: &str) -> Vec<&'static str> {
        ["get", "post", "put", "patch", "delete"]
            .into_iter()
            .filter(|verb| {
                let needle = format!("{verb}(");
                let mut cursor = 0usize;
                while let Some(offset) = call[cursor..].find(&needle) {
                    let at = cursor + offset;
                    let standalone = call[..at]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
                    if standalone {
                        return true;
                    }
                    cursor = at + needle.len();
                }
                false
            })
            .collect()
    }

    #[test]
    fn review_contract_routes_are_registered_verbatim() {
        use std::collections::BTreeSet;

        const SUBMODULE_MARKER: &str = "pub fn routes<S>() -> Router<S>";
        let sources: [(&str, &str, &str); 9] = [
            ("auth.rs", include_str!("../auth.rs"), SUBMODULE_MARKER),
            ("users.rs", include_str!("../users.rs"), SUBMODULE_MARKER),
            ("tasks.rs", include_str!("../tasks.rs"), SUBMODULE_MARKER),
            ("records.rs", include_str!("../records.rs"), SUBMODULE_MARKER),
            ("comments.rs", include_str!("../comments.rs"), SUBMODULE_MARKER),
            (
                "annotation_state.rs",
                include_str!("../annotation_state.rs"),
                SUBMODULE_MARKER,
            ),
            (
                "attachments.rs",
                include_str!("../attachments.rs"),
                SUBMODULE_MARKER,
            ),
            ("sync.rs", include_str!("../sync.rs"), SUBMODULE_MARKER),
            (
                "lib.rs",
                include_str!("../lib.rs"),
                "pub fn router<S: Clone + Send + Sync + 'static>() -> Router<S> {",
            ),
        ];

        let bodies: Vec<(&str, String)> = sources
            .into_iter()
            .map(|(file, source, marker)| {
                (file, strip_comments(router_fn_body(file, source, marker)))
            })
            .collect();

        let mut registered: BTreeSet<(&str, &str, &str)> = BTreeSet::new();
        for (file, body) in &bodies {
            let file = *file;
            for call in route_calls(file, body) {
                let path = route_path(file, call);
                let methods = route_methods(call);
                assert!(
                    !methods.is_empty(),
                    "{file}: `{path}` 没认出 HTTP 方法：{call}"
                );
                for method in methods {
                    assert!(
                        registered.insert((file, method, path)),
                        "{file}: {} {path} 注册了两次",
                        method.to_uppercase()
                    );
                }
            }
        }

        let expected: BTreeSet<(&str, &str, &str)> =
            REVIEW_CONTRACT_ROUTES.iter().copied().collect();
        assert_eq!(
            expected.len(),
            REVIEW_CONTRACT_ROUTES.len(),
            "契约表里有重复条目"
        );

        let missing: Vec<_> = expected.difference(&registered).collect();
        assert!(
            missing.is_empty(),
            "契约路由没注册（前端会 404）：{missing:#?}"
        );
        let extra: Vec<_> = registered.difference(&expected).collect();
        assert!(
            extra.is_empty(),
            "注册了契约表外的路由，要么是笔误要么得先改计划 §1.2：{extra:#?}"
        );
    }

    #[tokio::test]
    async fn contract_routes_are_reachable_without_path_conflicts() {
        use axum::routing::{MethodRouter, any};
        use std::collections::BTreeMap;

        let mut app: Router<()> = Router::new();
        let mut by_path: BTreeMap<&str, MethodRouter<()>> = BTreeMap::new();
        for (_, _, path) in REVIEW_CONTRACT_ROUTES {
            by_path
                .entry(path)
                .or_insert_with(|| any(|| async { "ok" }));
        }
        for (path, method_router) in by_path {
            app = app.route(path, method_router);
        }

        for probe in [
            "/api/review/tasks/returned",
            "/api/review/tasks/batch-reactivate",
            "/api/review/tasks/task-123",
            "/api/review/tasks/task-123/workflow",
            "/api/review/health",
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(probe)
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("router must answer");
            assert_ne!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{probe} 被路由表判成 404"
            );
        }
    }

    #[test]
    fn review_pagination_and_sort_defaults_are_pinned_verbatim() {
        const PINS: &[(&str, usize, &str, &str)] = &[
            (
                "tasks.rs",
                1,
                "let limit = query.limit.unwrap_or(100);",
                "review_api.rs:2251",
            ),
            (
                "tasks.rs",
                1,
                "let offset = query.offset.unwrap_or(0);",
                "review_api.rs:2252",
            ),
            (
                "common/task_access.rs",
                1,
                "SELECT * FROM review_tasks {} ORDER BY created_at DESC LIMIT {} START {}",
                "review_api.rs:1123",
            ),
            (
                "tasks.rs",
                1,
                "SELECT * FROM review_workflow_history WHERE task_id = $task_id ORDER BY timestamp DESC",
                "review_api.rs:2923",
            ),
            (
                "tasks.rs",
                1,
                "ORDER BY timestamp ASC",
                "review_api.rs:5644",
            ),
            (
                "tasks.rs",
                1,
                "ORDER BY updated_at DESC",
                "review_api.rs:4794",
            ),
            (
                "records.rs",
                1,
                "SELECT * FROM review_records WHERE task_id = $task_id ORDER BY confirmed_at DESC",
                "review_api.rs:3592",
            ),
            (
                "comments.rs",
                1,
                "SELECT * FROM review_comments WHERE {} ORDER BY created_at ASC",
                "review_api.rs:3948",
            ),
            (
                "comments.rs",
                1,
                "SELECT * FROM review_records WHERE {} ORDER BY confirmed_at DESC",
                "review_api.rs:4333",
            ),
            (
                "annotation_state.rs",
                3,
                "ORDER BY updated_at DESC",
                "review_annotation_state.rs:472,477,483",
            ),
            (
                "sync.rs",
                2,
                "SELECT * FROM review_tasks WHERE (deleted IS NONE OR deleted = false) ORDER BY created_at DESC LIMIT 100",
                "review_api.rs:6547,6558",
            ),
            (
                "sync.rs",
                1,
                "SELECT * FROM review_comments ORDER BY created_at ASC LIMIT 10000",
                "review_api.rs:6623",
            ),
            (
                "sync.rs",
                1,
                "SELECT * FROM review_records WHERE task_id IN $task_ids ORDER BY confirmed_at ASC LIMIT 10000",
                "review_api.rs:6658",
            ),
        ];

        let sources: [(&str, &str); 6] = [
            ("tasks.rs", include_str!("../tasks.rs")),
            ("records.rs", include_str!("../records.rs")),
            ("comments.rs", include_str!("../comments.rs")),
            ("annotation_state.rs", include_str!("../annotation_state.rs")),
            ("sync.rs", include_str!("../sync.rs")),
            ("common/task_access.rs", include_str!("task_access.rs")),
        ];

        let mut failures = Vec::new();
        for (file, expected, needle, legacy) in PINS {
            let (_, source) = sources
                .iter()
                .find(|(name, _)| name == file)
                .unwrap_or_else(|| panic!("{file} 不在扫描清单里"));
            let scanned = strip_comments(source);
            let hits = scanned.matches(needle).count();
            if hits != *expected {
                failures.push(format!(
                    "{file}: 期望 {expected} 处、实际 {hits} 处 —— 旧端出处 {legacy}\n    {needle}"
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "分页 / 排序默认值与旧端不再逐字一致：\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn record_id_debug_shape_matches_the_legacy_sdk() {
        use surrealdb::types::{RecordIdKey as Id, RecordId as Thing};

        let string_key = Thing::new("review_comments", "cmt-1");
        assert_eq!(
            format!("{:?}", string_key.key),
            "String(\"cmt-1\")",
            "字符串主键的线上形制变了，前端按 id 回调的删改评论会 404"
        );

        let number_key = Thing::new("review_comments", Id::Number(7));
        assert_eq!(format!("{:?}", number_key.key), "Number(7)");
    }
}
