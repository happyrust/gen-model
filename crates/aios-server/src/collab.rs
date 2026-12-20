//! 异地协同控制面（规范 8.1）。除 archives 下载外只收回环。
//! 秘密字段只写进 `relay.toml`，任何应答都不带回。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use aios_database::store_ops::task_registry::{TaskEntry, TaskRegistry, TaskState};
use aios_database::relay::{
    self, ActivitySnapshot, BrokerProbeInput, LandedEntry, PublishedEntry, PutConfigInput, Relay,
    RelayError, RelayInit, RelayPaths, StatusSnapshot, detail_json, relay_dir_beside,
};

use super::collab_archives;
use crate::ApiError;

const BODY_LIMIT: usize = 64 * 1024;

#[derive(Clone)]
pub struct CollabCtx {
    pub relay: Arc<Relay>,
    pub backend_project_name: String,
}

impl CollabCtx {
    /// 工程根在每次激活 / 预检时现算，确保跟随运行时配置变化。
    pub fn from_process() -> Self {
        let option = aios_core::get_db_option();
        let paths = RelayPaths::under(relay_dir_beside(&aios_database::options::active_config_path()));
        let relay = Arc::new(Relay::new(RelayInit::with_system_clock(
            paths,
            option.project_code.clone(),
            Arc::new(live_project_roots),
        )));
        Self { relay, backend_project_name: option.project_name.clone() }
    }
}

fn live_project_roots() -> Vec<(String, PathBuf)> {
    let option = aios_core::get_db_option();
    aios_database::e3d_direct::project_paths::project_names(option)
        .into_iter()
        .filter_map(|name| {
            aios_database::e3d_direct::project_paths::resolve_project_root(option, &name)
                .map(|path| (name, path))
        })
        .collect()
}

pub fn router(ctx: CollabCtx) -> Router {
    let control = Router::new()
        .route("/api/v1/collab/config", get(get_config).put(put_config).delete(guard_required))
        .route("/api/v1/collab/management", post(management))
        .route("/api/v1/collab/activate", post(guard_required))
        .route("/api/v1/collab/stop", post(guard_required))
        .route("/api/v1/collab/status", get(status))
        .route("/api/v1/collab/peers", get(peers))
        .route("/api/v1/collab/doctor", get(doctor))
        .route("/api/v1/collab/test-broker", post(test_broker))
        .route("/api/v1/collab/inbox", get(inbox_list))
        .route("/api/v1/collab/activity", get(activity))
        .route("/api/v1/collab/events", get(events))
        .route("/api/v1/collab/inbox/{id}/retry", post(inbox_retry))
        .route("/api/v1/collab/push", post(push))
        .route("/api/v1/collab/pull", post(pull))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn(require_loopback));
    control.merge(collab_archives::router()).with_state(ctx)
}

fn is_loopback(addr: SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

async fn require_loopback(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: axum::extract::Request,
    next: Next,
) -> Result<Response, ApiError> {
    if is_loopback(peer) {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "collab.loopback_only",
            "协同控制接口只接受本机回环调用",
        ))
    }
}

pub(crate) fn map_relay_error(error: RelayError) -> ApiError {
    match error {
        RelayError::PreconditionRequired => ApiError::coded(StatusCode::PRECONDITION_REQUIRED,
            "collab.precondition_required", "请更新管理端并重新读取站点配置后再操作"),
        RelayError::StaleManagement => ApiError::coded(StatusCode::CONFLICT,
            "collab.stale_management", "工程、成员配置或运行状态已经变化，请刷新后核对"),
        RelayError::InvalidConfig(field_err) => {
            ApiError::coded(StatusCode::BAD_REQUEST, "collab.invalid_config", field_err.reason.clone())
                .with_detail(detail_json(&field_err))
        }
        RelayError::InvalidBody(message) => {
            ApiError::coded(StatusCode::BAD_REQUEST, "collab.invalid_config", message.clone())
                .with_detail(json!({ "field": "body", "reason": message }))
        }
        RelayError::SecretRequired => ApiError::coded(
            StatusCode::BAD_REQUEST,
            "collab.secret_required",
            "秘密字段不能为空；第一次写配置时必须给出",
        ),
        RelayError::InvalidParam { param, message } => {
            ApiError::coded(StatusCode::BAD_REQUEST, "collab.invalid_param", message)
                .with_detail(json!({ "param": param }))
        }
        RelayError::NotConfigured => ApiError::coded(StatusCode::NOT_FOUND, "collab.not_configured", "还没有 relay.toml"),
        RelayError::ProjectMismatch { expected } => ApiError::coded(
            StatusCode::CONFLICT,
            "collab.project_mismatch",
            format!("配置的 project_code 与本后端 {expected} 不同"),
        ),
        RelayError::NotActive => ApiError::coded(StatusCode::CONFLICT, "collab.not_active", "中继没在跑"),
        RelayError::StartFailed(message) => {
            ApiError::coded(StatusCode::UNPROCESSABLE_ENTITY, "collab.start_failed", message)
        }
        RelayError::InboxNotFound => ApiError::coded(
            StatusCode::NOT_FOUND,
            "collab.inbox_not_found",
            "收件箱没有这行，或这行不是 dead / pending",
        ),
        RelayError::TokenInvalid => {
            ApiError::coded(StatusCode::FORBIDDEN, "collab.token_invalid", "下载令牌缺失、过期或对不上")
        }
        RelayError::Internal(message) => ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", message),
    }
}

fn status_json(snap: &StatusSnapshot) -> Value {
    let mut val = serde_json::to_value(snap).expect("StatusSnapshot serializes to JSON");
    if let Some(obj) = val.as_object_mut() {
        obj.insert("backend_version".into(), json!(env!("CARGO_PKG_VERSION")));
    }
    val
}

async fn get_config(State(ctx): State<CollabCtx>) -> Json<Value> {
    let (snap, guard) = ctx.relay.management_snapshot().await;
    let mut val = serde_json::to_value(snap).expect("GetConfigSnapshot serializes to JSON");
    if let Some(obj) = val.as_object_mut() {
        obj.insert("backend_project_name".into(), json!(ctx.backend_project_name));
        obj.insert("write_guard".into(), json!(guard));
    }
    Json(val)
}

async fn put_config(
    State(ctx): State<CollabCtx>,
    body: Result<Json<PutConfigInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<relay::PutConfigOutcome>, ApiError> {
    let Json(input) = body.map_err(|err| map_relay_error(RelayError::InvalidBody(err.to_string())))?;
    if !input.check_only {
        return Err(map_relay_error(RelayError::PreconditionRequired));
    }
    let outcome = ctx.relay.put_config(input).await.map_err(map_relay_error)?;
    Ok(Json(outcome))
}

async fn guard_required() -> Result<Json<Value>, ApiError> {
    Err(map_relay_error(RelayError::PreconditionRequired))
}

async fn management(
    State(ctx): State<CollabCtx>,
    body: Result<Json<relay::ManagementRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(input) = body.map_err(|_| map_relay_error(RelayError::PreconditionRequired))?;
    ctx.relay.manage(input).await.map(Json).map_err(map_relay_error)
}

async fn status(State(ctx): State<CollabCtx>) -> Json<Value> {
    let snap = ctx.relay.status().await;
    Json(status_json(&snap))
}

async fn peers(State(ctx): State<CollabCtx>) -> Json<relay::PeersSnapshot> {
    Json(ctx.relay.peers().await)
}

async fn doctor(State(ctx): State<CollabCtx>) -> Json<relay::DoctorReport> {
    Json(ctx.relay.doctor().await)
}

async fn test_broker(
    State(ctx): State<CollabCtx>,
    body: Result<Json<BrokerProbeInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<relay::BrokerProbeResult>, ApiError> {
    let Json(input) = body.map_err(|err| {
        map_relay_error(RelayError::InvalidParam { param: "body", message: err.to_string() })
    })?;
    let probe = ctx.relay.probe_broker(input).await.map_err(map_relay_error)?;
    Ok(Json(probe))
}

#[derive(Debug, Deserialize)]
struct InboxQuery {
    state: Option<String>,
    limit: Option<u32>,
}

async fn inbox_list(
    State(ctx): State<CollabCtx>,
    Query(query): Query<InboxQuery>,
) -> Result<Json<relay::InboxListSnapshot>, ApiError> {
    let snap = ctx
        .relay
        .list_inbox(query.state.as_deref(), query.limit)
        .await
        .map_err(map_relay_error)?;
    Ok(Json(snap))
}

async fn inbox_retry(State(ctx): State<CollabCtx>, AxumPath(id): AxumPath<String>) -> Result<Json<Value>, ApiError> {
    ctx.relay.retry_inbox(id.clone()).await.map_err(map_relay_error)?;
    Ok(Json(json!({ "id": id, "state": "pending" })))
}

#[derive(Debug, Deserialize)]
struct ActivityQuery {
    recent: Option<u32>,
}

async fn events(
    State(ctx): State<CollabCtx>,
    query: Result<Query<relay::EventQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<relay::EventPage>, ApiError> {
    let Query(q) = query.map_err(|_| ApiError::coded(StatusCode::BAD_REQUEST, "collab.invalid_param", "无效的事件查询"))?;
    ctx.relay.events(q).await.map(Json).map_err(map_relay_error)
}

async fn activity(State(ctx): State<CollabCtx>, Query(query): Query<ActivityQuery>) -> Result<Json<Value>, ApiError> {
    let snap = ctx.relay.activity(query.recent).await.map_err(map_relay_error)?;
    let files: Vec<_> = snap
        .landed
        .iter()
        .filter_map(|it| Some((it.dbnum?, it.file_name.clone())))
        .collect();
    let mut body = activity_json(snap);
    if !files.is_empty() {
        let observe = async {
            let nums = files.iter().map(|(n, _)| *n).collect();
            let (sessions, observed, tree) = tokio::join!(
                ctx.relay.file_sessions(files),
                aios_database::runtime_exec::dbnum_consistency::observations_for_all(&aios_core::SUL_DB, &nums),
                aios_database::spatial::aabb_tree::spatial_tree_status()
            );
            let drift = tree["drift"].as_bool();
            if let Ok(observed) = observed
                && let Some(rows) = body["landed"].as_array_mut()
            {
                for item in rows {
                    let Some(num) = item["dbnum"].as_u64().map(|n| n as u32) else {
                        continue;
                    };
                    let Some(obs) = observed.get(&num) else { continue };
                    let v = obs.verdict.columns();
                    let file = sessions.get(&num).copied();
                    let aligned = obs.initialized
                        && obs.verdict.is_in_sync()
                        && item["outcome"] == "landed"
                        && item["sesno"]
                            .as_u64()
                            .is_some_and(|sn| file.is_some_and(|v| u64::from(v) >= sn))
                        && v.model_sesno == obs.applied_sesno
                        && file.is_some_and(|sn| sn > 0 && i64::from(sn) == i64::from(obs.applied_sesno))
                        && v.model_chasing_roots == 0
                        && v.model_dead_roots == 0
                        && tree["ready"] == true
                        && drift == Some(false);
                    item["water"] = json!({"file":file,"applied":obs.applied_sesno,"model":v.model_sesno,
                        "chasing":v.model_chasing_roots,"dead":v.model_dead_roots,"drift":drift,"caught_up":aligned});
                }
            }
        };
        let _ = tokio::time::timeout(std::time::Duration::from_millis(1300), observe).await;
    }
    body["capabilities"] = json!(["collab.evidence.v1", "collab.recovery.v1"]);
    Ok(Json(body))
}

fn activity_json(snap: ActivitySnapshot) -> Value {
    json!({
        "generated_at": snap.generated_at,
        "location": snap.location,
        "queued": snap.queued,
        "in_flight": snap.in_flight,
        "published": published_values(snap.published),
        "landed": landed_values(snap.landed),
    })
}

fn published_values(items: Vec<PublishedEntry>) -> Vec<Value> {
    items
        .into_iter()
        .map(|item| {
            let diff = item.diff.map_or(Value::Null, |d| {
                json!({ "inserted": d.inserted, "deleted": d.deleted, "modified": d.modified })
            });
            json!({
                "at": item.at,
                "file_name": item.file_name,
                "dbnum": item.dbnum,
                "sesno_from": item.sesno_from,
                "sesno_to": item.sesno_to,
                "cba_bytes": item.cba_bytes,
                "diff": diff,
                "status": item.status,
            })
        })
        .collect()
}

fn landed_values(items: Vec<LandedEntry>) -> Vec<Value> {
    let tasks = TaskRegistry::global().list_summaries(None, Some("data_batch"), 160);
    let now = Utc::now();
    items
        .into_iter()
        .map(|item| {
            let increment = if item.outcome == "landed" {
                match item.dbnum {
                    Some(dbnum) => match_increment(dbnum, item.sesno, &item.finished_at, &tasks, now),
                    None => Value::Null,
                }
            } else {
                Value::Null
            };
            json!({
                "inbox_id": item.inbox_id,
                "from": item.from,
                "file_name": item.file_name,
                "dbnum": item.dbnum,
                "sesno": item.sesno,
                "received_at": item.received_at,
                "finished_at": item.finished_at,
                "outcome": item.outcome,
                "error": item.error,
                "next_retry_at": item.next_retry_at,
                "increment": increment,
            })
        })
        .collect()
}

fn match_increment(
    dbnum: u32,
    sesno: Option<u32>,
    finished_at: &str,
    tasks: &[TaskEntry],
    now: DateTime<Utc>,
) -> Value {
    let same: Vec<&TaskEntry> = tasks.iter().filter(|task| task.dbnum == Some(dbnum)).collect();
    if let Some(sesno) = sesno {
        let ranged: Vec<&TaskEntry> = same.iter().copied().filter(|task| covers(task, sesno)).collect();
        if let Some(task) = most_recent(&ranged) {
            return increment_found(task);
        }
    }
    if let Some(finished) = parse_ts(finished_at) {
        let later: Vec<&TaskEntry> = same
            .iter()
            .copied()
            .filter(|task| parse_ts(&task.created_at).is_some_and(|created| created >= finished))
            .collect();
        if let Some(task) = earliest(&later) {
            return json!({"state":"unknown","basis":"time_candidate","candidate_task_id":task.task_id,"task_id":Value::Null});
        }
        let age = now.signed_duration_since(finished).num_seconds();
        if (0..60).contains(&age) {
            return json!({ "state": "waiting", "task_id": Value::Null, "basis":"unmatched" });
        }
    }
    json!({ "state": "unknown", "task_id": Value::Null, "basis":"unmatched" })
}

fn covers(task: &TaskEntry, sesno: u32) -> bool {
    let (Some(start), Some(end)) = (task.start_sesno, task.end_sesno) else {
        return false;
    };
    let sesno = i64::from(sesno);
    sesno >= i64::from(start) && sesno <= i64::from(end)
}

fn most_recent<'a>(tasks: &[&'a TaskEntry]) -> Option<&'a TaskEntry> {
    tasks.iter().copied().max_by(|left, right| cmp_ts(&left.created_at, &right.created_at))
}

fn earliest<'a>(tasks: &[&'a TaskEntry]) -> Option<&'a TaskEntry> {
    tasks.iter().copied().min_by(|left, right| cmp_ts(&left.created_at, &right.created_at))
}

fn cmp_ts(left: &str, right: &str) -> std::cmp::Ordering {
    match (parse_ts(left), parse_ts(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => left.cmp(right),
    }
}

fn parse_ts(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|stamp| stamp.with_timezone(&Utc))
}

fn increment_found(task: &TaskEntry) -> Value {
    json!({ "state": increment_label(task.state), "task_id": task.task_id, "basis":"session_range", "start_sesno":task.start_sesno,"end_sesno":task.end_sesno })
}

fn increment_label(state: TaskState) -> &'static str {
    match state {
        TaskState::Queued | TaskState::Yielded => "queued",
        TaskState::Running => "running",
        TaskState::Succeeded => "done",
        TaskState::Failed | TaskState::Partial => "failed",
    }
}

async fn push(State(ctx): State<CollabCtx>) -> Result<Json<Value>, ApiError> {
    ctx.relay.push().await.map_err(map_relay_error)?;
    Ok(Json(json!({ "requested": true })))
}

async fn pull(State(ctx): State<CollabCtx>) -> Result<Json<Value>, ApiError> {
    let (peers, queued) = ctx.relay.pull().await.map_err(map_relay_error)?;
    Ok(Json(json!({ "peers": peers, "queued": queued })))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use axum::body::{Body, to_bytes};
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::{Request, header};
    use tower::ServiceExt;

    use super::*;
    use aios_database::relay::{DOCTOR_IDS, download_token};

    fn ctx_in(dir: &Path) -> CollabCtx {
        let root = dir.join("project");
        std::fs::create_dir_all(&root).unwrap();
        let paths = RelayPaths::under(dir.join("relay"));
        let relay = Arc::new(Relay::new(RelayInit::with_system_clock(
            paths,
            "SCB",
            Arc::new(move || vec![("SCB".into(), root.clone())]),
        )));
        CollabCtx { relay, backend_project_name: "SCB".into() }
    }

    fn ctx_without_roots(dir: &Path) -> CollabCtx {
        let paths = RelayPaths::under(dir.join("relay"));
        let relay = Arc::new(Relay::new(RelayInit::with_system_clock(
            paths,
            "SCB",
            Arc::new(Vec::new),
        )));
        CollabCtx { relay, backend_project_name: "SCB".into() }
    }

    fn app(ctx: CollabCtx, peer: &str) -> Router {
        router(ctx).layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
    }

    async fn call(app: Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
        let data = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
        let action = match (method, uri) {
            ("PUT", "/api/v1/collab/config") if data["check_only"] != true => "config",
            ("DELETE", "/api/v1/collab/config") => "delete-config",
            ("POST", "/api/v1/collab/activate") => "activate",
            ("POST", "/api/v1/collab/stop") => "stop",
            _ => return raw_call(app, method, uri, body).await,
        };
        let (code, cfg) = raw_call(app.clone(), "GET", "/api/v1/collab/config", "").await;
        if code != StatusCode::OK { return (code, cfg); }
        let request = json!({
            "guard": cfg["write_guard"], "action": action,
            "input": if action == "config" { data } else { Value::Null }
        });
        raw_call(app, "POST", "/api/v1/collab/management", &request.to_string()).await
    }

    async fn raw_call(app: Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
        let response = app
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into()))
        };
        (status, value)
    }

    fn sample_body(secret: &str) -> String {
        json!({
            "group_id": "scb-main",
            "project_code": "SCB",
            "location": "site-a",
            "location_dbs": [6000],
            "broker": {"host": "127.0.0.1", "port": 1, "username": "collab-scb-main", "password": "pw"},
            "shared_secret": secret,
            "advertise_base": "http://127.0.0.1:9",
        })
        .to_string()
    }

    #[test]
    fn doctor_ids_match_the_spec_order() {
        assert_eq!(
            DOCTOR_IDS,
            &[
                "config.file",
                "config.project_code",
                "config.location",
                "config.location_dbs",
                "project.roots",
                "project.index",
                "project.own_writable",
                "broker.connect",
                "broker.acl",
                "advertise.self",
                "advertise.loopback",
                "security.signature",
                "relay.active",
                "mqtt.publisher",
                "mqtt.subscriber",
                "inbox.dead",
                "peers.conflicts",
                "peers.signature",
                "peers.stale",
            ]
        );
    }

    #[tokio::test]
    async fn control_routes_reject_non_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let routes = [
            ("POST", "/api/v1/collab/management"),
            ("GET", "/api/v1/collab/config"),
            ("PUT", "/api/v1/collab/config"),
            ("DELETE", "/api/v1/collab/config"),
            ("POST", "/api/v1/collab/activate"),
            ("POST", "/api/v1/collab/stop"),
            ("GET", "/api/v1/collab/status"),
            ("GET", "/api/v1/collab/peers"),
            ("GET", "/api/v1/collab/doctor"),
            ("POST", "/api/v1/collab/test-broker"),
            ("GET", "/api/v1/collab/inbox"),
            ("GET", "/api/v1/collab/activity"),
            ("GET", "/api/v1/collab/events"),
            ("POST", "/api/v1/collab/inbox/nope/retry"),
            ("POST", "/api/v1/collab/push"),
            ("POST", "/api/v1/collab/pull"),
        ];
        assert_eq!(routes.len(), 16);
        for (method, uri) in routes {
            let (status, body) = raw_call(app(ctx_in(dir.path()), "10.30.230.42:9"), method, uri, "{}").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} -> {body}");
            assert_eq!(body["code"], "collab.loopback_only");
        }
    }

    #[tokio::test]
    async fn reserved_station_rejects_direct_mutation_until_its_owner_releases() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let api = app(ctx.clone(), "127.0.0.1:9");
        let (_, old) = raw_call(api.clone(), "GET", "/api/v1/collab/config", "").await;
        let uri = "/api/v1/collab/management";
        let id = "a".repeat(32);
        let another = "b".repeat(32);
        for (action, owner, result) in [
            ("reserve", Some(&id), 200),
            ("reserve", Some(&another), 409),
            ("release", Some(&another), 409),
            ("stop", None, 409),
            ("check", Some(&id), 200),
            ("release", Some(&id), 200),
            ("check", Some(&id), 409),
            ("check", None, 200),
        ] {
            let req = json!({"guard":old["write_guard"],"action":action,"operation_id":owner});
            let (code, _) = raw_call(api.clone(), "POST", uri, &req.to_string()).await;
            assert_eq!(code.as_u16(), result, "{action}");
        }
        assert!(!ctx.relay.paths().config.exists());
        assert!(!ctx.relay.paths().state.exists());
    }

    #[tokio::test]
    async fn stale_management_and_unconditional_writes_leave_the_current_member_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let api = app(ctx.clone(), "127.0.0.1:9");
        let body = sample_body("0123456789abcdef0123456789abcdef");
        for (method, path) in [("PUT", "config"), ("DELETE", "config"), ("POST", "stop"), ("POST", "activate")] {
            let (code, _) = raw_call(api.clone(), method, &format!("/api/v1/collab/{path}"), &body).await;
            assert_eq!(code, StatusCode::PRECONDITION_REQUIRED);
        }
        assert!(!ctx.relay.paths().config.exists());
        let (_, old) = raw_call(api.clone(), "GET", "/api/v1/collab/config", "").await;
        let request = json!({"guard":old["write_guard"],"action":"config","input":serde_json::from_str::<Value>(&body).unwrap()});
        let command = "/api/v1/collab/management";
        let payload = request.to_string();
        let (one, two) = tokio::join!(
            raw_call(api.clone(), "POST", command, &payload),
            raw_call(api.clone(), "POST", command, &payload)
        );
        assert!(matches!((one.0.as_u16(), two.0.as_u16()), (200,409) | (409,200)));
        let (_, first) = raw_call(api.clone(), "GET", "/api/v1/collab/config", "").await;
        let (code, _) = call(api.clone(), "PUT", "/api/v1/collab/config", &body).await;
        assert_eq!(code, StatusCode::OK);
        let current = std::fs::read(&ctx.relay.paths().config).unwrap();
        for action in ["delete-config", "activate", "stop", "check"] {
            let request = json!({"guard":first["write_guard"],"action":action});
            let (code, _) = raw_call(api.clone(), "POST", command, &request.to_string()).await;
            assert_eq!(code, StatusCode::CONFLICT);
        }
        assert_eq!(current, std::fs::read(&ctx.relay.paths().config).unwrap());
        assert!(!ctx.relay.paths().state.exists());
    }

    #[tokio::test]
    async fn config_round_trip_hides_the_sentinel_and_keeps_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        ctx.relay.paths().ensure_dirs().unwrap();
        let initial = sample_body("0123456789abcdef0123456789abcdef");
        ctx.relay.put_config(serde_json::from_str(&initial).unwrap()).await.unwrap();
        let path = &ctx.relay.paths().config;
        let text = std::fs::read_to_string(path).unwrap();
        std::fs::write(path, format!("note = \"keep-me\"\n{text}")).unwrap();
        let secret = "SENTINEL-SECRET-0123456789abcdefEXTRA";
        let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["saved"], true);
        let text = std::fs::read_to_string(&ctx.relay.paths().config).unwrap();
        assert!(text.contains("keep-me"), "{text}");
        assert!(ctx.relay.paths().config.with_extension("toml.bak").is_file());
        let (status, got) = call(app(ctx.clone(), "[::1]:9"), "GET", "/api/v1/collab/config", "").await;
        assert_eq!(status, StatusCode::OK, "{got}");
        let rendered = got.to_string();
        assert!(!rendered.contains(secret), "{rendered}");
        assert!(!rendered.contains("\"pw\""), "{rendered}");
        assert_eq!(got["config"]["shared_secret_set"], true);
        assert_eq!(got["config"]["broker"]["password_set"], true);
        assert_eq!(got["backend_project_code"], "SCB");
        let (status, denied) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &json!({
                "group_id": "scb-main",
                "project_code": "OTHER",
                "location": "site-a",
                "broker": {"host": "127.0.0.1", "username": "collab-scb-main"},
                "advertise_base": "http://127.0.0.1:9",
                "check_only": true
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{denied}");
        assert_eq!(denied["code"], "collab.project_mismatch");
        let (status, empty) = call(
            app(ctx, "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &json!({
                "group_id": "scb-main",
                "project_code": "SCB",
                "location": "site-a",
                "broker": {"host": "127.0.0.1", "username": "u", "password": ""},
                "shared_secret": secret,
                "advertise_base": "http://127.0.0.1:9"
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{empty}");
        assert_eq!(empty["code"], "collab.secret_required");
    }

    #[tokio::test]
    async fn check_only_does_not_create_a_file_and_first_secret_is_required() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config?x=1",
            &json!({
                "group_id": "scb-main",
                "project_code": "SCB",
                "location": "site-a",
                "broker": {"host": "127.0.0.1", "username": "collab-scb-main", "password": "pw"},
                "shared_secret": "0123456789abcdef0123456789abcdef",
                "advertise_base": "http://127.0.0.1:9",
                "check_only": true
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["saved"], false);
        assert!(!ctx.relay.paths().config.exists());
        let (status, missing) = call(
            app(ctx, "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &json!({
                "group_id": "scb-main",
                "project_code": "SCB",
                "location": "site-a",
                "broker": {"host": "127.0.0.1", "username": "collab-scb-main"},
                "advertise_base": "http://127.0.0.1:9"
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
        assert_eq!(missing["code"], "collab.secret_required");
    }

    #[tokio::test]
    async fn activate_without_config_is_404_and_bad_roots_do_not_touch_state() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/activate", "{}").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "collab.not_configured");
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, _) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        assert_eq!(status, StatusCode::OK);
        let empty = ctx_without_roots(dir.path());
        let (status, body) = call(app(empty, "127.0.0.1:9"), "POST", "/api/v1/collab/activate", "{}").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "collab.start_failed");
        assert!(!ctx.relay.paths().state.exists(), "失败不能改 state.json");
    }

    #[tokio::test]
    async fn activate_survives_a_dead_broker_and_stop_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, _) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/activate", "{}").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["active"], true);
        assert_eq!(body["status"]["active"], true);
        assert!(ctx.relay.paths().state.is_file());
        let (status, stopped) = call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/stop", "{}").await;
        assert_eq!(status, StatusCode::OK, "{stopped}");
        assert_eq!(stopped["active"], false);
        let (status, again) = call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/stop", "{}").await;
        assert_eq!(status, StatusCode::OK, "{again}");
        let (status, pushed) = call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/push", "{}").await;
        assert_eq!(status, StatusCode::CONFLICT, "{pushed}");
        assert_eq!(pushed["code"], "collab.not_active");
        let (status, pulled) = call(app(ctx, "127.0.0.1:9"), "POST", "/api/v1/collab/pull", "{}").await;
        assert_eq!(pulled["code"], "collab.not_active");
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn status_covers_missing_configured_and_running() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, missing) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/status", "").await;
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert_eq!(missing["configured"], false);
        assert_eq!(missing["active"], false);
        assert_eq!(missing["intent"], "never");
        assert!(missing["publisher"].is_null());
        assert_eq!(missing["inbox"]["dead"], 0);
        let secret = "0123456789abcdef0123456789abcdef";
        call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        let (_, configured) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/status", "").await;
        assert_eq!(configured["configured"], true);
        assert_eq!(configured["active"], false);
        assert_eq!(configured["group_id"], "scb-main");
        assert!(configured["publisher"].is_null());
        call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/activate", "{}").await;
        let (_, running) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/status", "").await;
        assert_eq!(running["active"], true);
        assert_eq!(running["intent"], "active");
        assert!(running["publisher"].is_object());
        ctx.relay.stop().await.unwrap();
    }

    #[tokio::test]
    async fn inbox_rejects_a_bad_query_and_archives_check_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/inbox?state=nope", "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], "collab.invalid_param");
        let (status, missing) = call(app(ctx.clone(), "10.1.2.3:9"), "GET", "/api/v1/collab/archives/", "").await;
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert_eq!(missing["ok"], true);
        let (status, gone) = call(app(ctx.clone(), "10.1.2.3:9"), "GET", "/api/v1/collab/archives/a.cba", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");
        assert_eq!(gone["code"], "collab.not_configured");
        let secret = "0123456789abcdef0123456789abcdef";
        call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        ctx.relay.paths().ensure_dirs().unwrap();
        std::fs::write(ctx.relay.paths().archives.join("lib.cba"), b"cba-bytes").unwrap();
        let (status, denied) = call(app(ctx.clone(), "10.9.9.9:9"), "GET", "/api/v1/collab/archives/lib.cba", "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert_eq!(denied["code"], "collab.token_invalid");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let expired = download_token(secret, "lib.cba", now.saturating_sub(5));
        let (status, old) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            &format!("/api/v1/collab/archives/lib.cba?e={}&t={expired}", now.saturating_sub(5)),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{old}");
        let other = download_token("0123456789abcdef0123456789abcdefXXXX", "lib.cba", now + 100);
        let (status, _) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            &format!("/api/v1/collab/archives/lib.cba?e={}&t={other}", now + 100),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let swapped = download_token(secret, "other.cba", now + 100);
        let (status, _) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            &format!("/api/v1/collab/archives/lib.cba?e={}&t={swapped}", now + 100),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, dot) = call(app(ctx.clone(), "10.9.9.9:9"), "GET", "/api/v1/collab/archives/..cba", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{dot}");
        assert_eq!(dot["code"], "collab.archive_not_found");
        let token = download_token(secret, "lib.cba", now + 100);
        let response = app(ctx, "10.9.9.9:9")
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/collab/archives/lib.cba?e={}&t={token}", now + 100))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("application/octet-stream")
        );
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"cba-bytes");
    }

    #[tokio::test]
    async fn delete_removes_config_and_intent_but_keeps_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, missing) = call(app(ctx.clone(), "127.0.0.1:9"), "DELETE", "/api/v1/collab/config", "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
        let secret = "0123456789abcdef0123456789abcdef";
        call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        call(app(ctx.clone(), "127.0.0.1:9"), "POST", "/api/v1/collab/stop", "{}").await;
        std::fs::write(ctx.relay.paths().sqlite.as_path(), b"keep").unwrap();
        let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "DELETE", "/api/v1/collab/config", "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["removed"], true);
        assert!(!ctx.relay.paths().config.exists());
        assert!(!ctx.relay.paths().state.exists());
        assert_eq!(std::fs::read(ctx.relay.paths().sqlite.as_path()).unwrap(), b"keep");
    }

    async fn read_mqtt_packet(socket: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
        use tokio::io::AsyncReadExt;
        let mut kind = [0u8; 1];
        socket.read_exact(&mut kind).await.ok()?;
        let mut remaining = 0usize;
        let mut shift = 1usize;
        for _ in 0..4 {
            let mut byte = [0u8; 1];
            socket.read_exact(&mut byte).await.ok()?;
            remaining += ((byte[0] & 0x7f) as usize) * shift;
            if (byte[0] & 0x80) == 0 {
                break;
            }
            shift *= 128;
        }
        let mut body = vec![0u8; remaining];
        socket.read_exact(&mut body).await.ok()?;
        Some(body)
    }

    #[tokio::test]
    async fn doctor_order_and_fake_broker_connack() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (_, bare) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/doctor", "").await;
        let ids: Vec<&str> = bare["checks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["id"].as_str())
            .collect();
        assert_eq!(ids, DOCTOR_IDS);
        assert_eq!(bare["checks"][0]["status"], "fail");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let _ = read_mqtt_packet(&mut socket).await;
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, &[0x20, 0x02, 0x00, 0x00]).await;
            let subscribe = read_mqtt_packet(&mut socket).await.unwrap_or_default();
            let pkid = if subscribe.len() >= 2 { [subscribe[0], subscribe[1]] } else { [0, 1] };
            let mut suback = vec![0x90, 0x03, pkid[0], pkid[1], 0x01];
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, &mut suback).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let body = json!({
            "group_id": "scb-main",
            "project_code": "SCB",
            "location": "site-a",
            "location_dbs": [6000],
            "broker": {"host": "127.0.0.1", "port": port, "username": "collab-scb-main", "password": "pw"},
            "shared_secret": "0123456789abcdef0123456789abcdef",
            "advertise_base": "http://127.0.0.1:9",
        })
        .to_string();
        call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &body).await;
        let (status, probed) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/test-broker",
            &json!({"host": "127.0.0.1", "port": port, "username": "collab-scb-main", "password": "pw", "group_id": "scb-main"}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{probed}");
        assert_eq!(probed["reachable"], true, "{probed}");
        assert_eq!(probed["connack"], 0);
        assert_eq!(probed["subscribe_ok"], true, "{probed}");
        let bad = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_port = bad.local_addr().unwrap().port();
        tokio::spawn(async move {
            let Ok((mut socket, _)) = bad.accept().await else { return };
            let _ = read_mqtt_packet(&mut socket).await;
            let _ = tokio::io::AsyncWriteExt::write_all(&mut socket, &[0x20, 0x02, 0x00, 0x04]).await;
        });
        let (status, refused) = call(
            app(ctx, "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/test-broker",
            &json!({"host": "127.0.0.1", "port": bad_port, "username": "collab-scb-main", "password": "nope", "group_id": "scb-main"}).to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{refused}");
        assert_eq!(refused["reachable"], false);
        assert_eq!(refused["connack"], 4);
    }

    fn header_text(response: &Response, name: &header::HeaderName) -> String {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    }

    async fn archive_request(app: Router, method: &str, uri: &str, range: Option<&str>) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(range) = range {
            builder = builder.header(header::RANGE, range);
        }
        app.oneshot(builder.body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn archives_supports_head_range_206_and_416() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, saved) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        ctx.relay.paths().ensure_dirs().unwrap();
        let data: Vec<u8> = (0u8..100).collect();
        std::fs::write(ctx.relay.paths().archives.join("lib.cba"), &data).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let token = download_token(secret, "lib.cba", now + 100);
        let uri = format!("/api/v1/collab/archives/lib.cba?e={}&t={token}", now + 100);
        let head = archive_request(app(ctx.clone(), "10.1.2.3:9"), "HEAD", &uri, None).await;
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(header_text(&head, &header::ACCEPT_RANGES), "bytes");
        assert_eq!(header_text(&head, &header::CONTENT_TYPE), "application/octet-stream");
        assert_eq!(header_text(&head, &header::CONTENT_LENGTH), "100");
        assert!(to_bytes(head.into_body(), 1024).await.unwrap().is_empty());
        let partial = archive_request(app(ctx.clone(), "10.1.2.3:9"), "GET", &uri, Some("bytes=14-40")).await;
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_text(&partial, &header::CONTENT_RANGE), "bytes 14-40/100");
        assert_eq!(header_text(&partial, &header::CONTENT_LENGTH), "27");
        let slice = to_bytes(partial.into_body(), 1024).await.unwrap();
        assert_eq!(slice.as_ref(), &data[14..=40]);
        let tail = archive_request(app(ctx.clone(), "10.1.2.3:9"), "GET", &uri, Some("bytes=10-")).await;
        assert_eq!(tail.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_text(&tail, &header::CONTENT_RANGE), "bytes 10-99/100");
        assert_eq!(to_bytes(tail.into_body(), 1024).await.unwrap().as_ref(), &data[10..]);
        let suffix = archive_request(app(ctx.clone(), "10.1.2.3:9"), "GET", &uri, Some("bytes=-8")).await;
        assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_text(&suffix, &header::CONTENT_RANGE), "bytes 92-99/100");
        assert_eq!(to_bytes(suffix.into_body(), 1024).await.unwrap().as_ref(), &data[92..]);
        let head_range = archive_request(app(ctx.clone(), "10.1.2.3:9"), "HEAD", &uri, Some("bytes=14-40")).await;
        assert_eq!(head_range.status(), StatusCode::PARTIAL_CONTENT);
        assert!(to_bytes(head_range.into_body(), 1024).await.unwrap().is_empty());
        let missing = archive_request(app(ctx.clone(), "10.1.2.3:9"), "GET", &uri, Some("bytes=1000-1001")).await;
        assert_eq!(missing.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header_text(&missing, &header::CONTENT_RANGE), "bytes */100");
        let denied = archive_request(app(ctx, "10.1.2.3:9"), "HEAD", "/api/v1/collab/archives/lib.cba", None).await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn archives_http_cba_clone_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, saved) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &sample_body(secret)).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        ctx.relay.paths().ensure_dirs().unwrap();
        let old = {
            let mut x = 0x5eed_u64;
            let mut out = Vec::with_capacity(16 * 1024);
            while out.len() < 16 * 1024 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                out.extend_from_slice(&x.to_le_bytes());
            }
            out.truncate(16 * 1024);
            out
        };
        let mut current = old.clone();
        current[4000..4500].copy_from_slice(&[0x5a; 500]);
        current.extend_from_slice(&[0x11; 800]);
        let source = dir.path().join("sample_0001");
        let seed = dir.path().join("sample_old");
        std::fs::write(&source, &current).unwrap();
        std::fs::write(&seed, &old).unwrap();
        let archive_name = "sample_0001.cba";
        let archive = ctx.relay.paths().archives.join(archive_name);
        relay::cba::execute_compress(relay::cba::CompressOptions::new(
            &source,
            &archive,
            &ctx.relay.paths().temp,
        ))
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = router(ctx.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, served).await;
        });
        let probe = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build().unwrap();
        let root = format!("http://127.0.0.1:{port}/api/v1/collab/archives/");
        let mut up = false;
        for _ in 0..50 {
            if probe.get(&root).send().await.ok().is_some_and(|r| r.status().is_success()) {
                up = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(up, "archives 端口没有起来");
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let token = download_token(secret, archive_name, now + 3600);
        let url = format!("http://127.0.0.1:{port}/api/v1/collab/archives/{archive_name}?e={}&t={token}", now + 3600);
        let plain = dir.path().join("plain");
        let mut bare = relay::cba::CloneOptions::new_remote(&url, &plain).unwrap();
        bare.seed_output = false;
        bare.seed_files.clear();
        if let relay::cba::InputArchive::Remote(input) = &mut bare.input_archive {
            input.retries = 1;
            input.retry_delay = Duration::from_millis(50);
        }
        assert!(relay::cba::execute_clone(bare).await.unwrap(), "空种子 HTTP 克隆失败");
        assert_eq!(std::fs::read(&plain).unwrap(), current, "空种子还原与原文件不一致");
        let seeded_path = dir.path().join("seeded");
        let mut seeded = relay::cba::CloneOptions::new_remote(&url, &seeded_path).unwrap();
        seeded.seed_output = false;
        seeded.seed_files.push(seed);
        if let relay::cba::InputArchive::Remote(input) = &mut seeded.input_archive {
            input.retries = 1;
            input.retry_delay = Duration::from_millis(50);
        }
        assert!(relay::cba::execute_clone(seeded).await.unwrap(), "旧版本种子 HTTP 克隆失败");
        assert_eq!(std::fs::read(&seeded_path).unwrap(), current, "旧版本种子还原与原文件不一致");
    }

    #[tokio::test]
    async fn activity_rejects_non_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let (status, body) = raw_call(app(ctx_in(dir.path()), "10.30.230.42:9"), "GET", "/api/v1/collab/activity", "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "collab.loopback_only");
    }

    #[tokio::test]
    async fn activity_rejects_recent_outside_1_to_50() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        for recent in [0, 51] {
            let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", &format!("/api/v1/collab/activity?recent={recent}"), "").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{recent} -> {body}");
            assert_eq!(body["code"], "collab.invalid_param");
            assert_eq!(body["detail"]["param"], "recent");
        }
    }

    #[tokio::test]
    async fn events_are_read_only_with_strict_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        for bad in ["limit=501", "limit=0", "after=-1", "before=1&after=0", "dbnum=x"] {
            let (code, _) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", &format!("/api/v1/collab/events?{bad}"), "").await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
        }
        let (code, body) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/events?after=0", "").await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(body, json!({"events": [], "limit": 100, "oldest_id": null}));
        assert!(!ctx.relay.paths().sqlite.exists());
    }

    #[tokio::test]
    async fn activity_without_sqlite_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        assert!(!ctx.relay.paths().sqlite.exists());
        for uri in ["/api/v1/collab/activity", "/api/v1/collab/activity?recent=1", "/api/v1/collab/activity?recent=50"] {
            let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", uri, "").await;
            assert_eq!(status, StatusCode::OK, "{uri} -> {body}");
            assert!(body["location"].is_null(), "{body}");
            assert_eq!(body["queued"], 0);
            assert!(body["in_flight"].is_null(), "{body}");
            assert_eq!(body["published"].as_array().unwrap().len(), 0);
            assert_eq!(body["landed"].as_array().unwrap().len(), 0);
            chrono::DateTime::parse_from_rfc3339(body["generated_at"].as_str().unwrap()).unwrap();
        }
    }

    #[test]
    fn increment_requires_coverage_and_time_only_is_a_candidate() {
        assert_eq!(relay::dbnum_from_file_name("scb6000_0001"), Some(6000));
        assert_eq!(relay::dbnum_from_file_name("ams7998_0001"), Some(7998));
        assert_eq!(relay::dbnum_from_file_name("plain"), None);
        assert_eq!(increment_label(TaskState::Queued), "queued");
        assert_eq!(increment_label(TaskState::Yielded), "queued");
        assert_eq!(increment_label(TaskState::Running), "running");
        assert_eq!(increment_label(TaskState::Succeeded), "done");
        assert_eq!(increment_label(TaskState::Failed), "failed");
        assert_eq!(increment_label(TaskState::Partial), "failed");
        let mut early = TaskEntry::blank("t-early", "data_batch", "P");
        early.state = TaskState::Failed;
        early.dbnum = Some(6000);
        early.start_sesno = Some(1);
        early.end_sesno = Some(2);
        early.created_at = "2026-11-24T00:00:00+00:00".into();
        let mut late = TaskEntry::blank("t-late", "data_batch", "P");
        late.state = TaskState::Succeeded;
        late.dbnum = Some(6000);
        late.start_sesno = Some(100);
        late.end_sesno = Some(120);
        late.created_at = "2026-11-24T00:05:00+00:00".into();
        let tasks = vec![late, early];
        let now = DateTime::parse_from_rfc3339("2026-11-24T01:00:00+00:00").unwrap().with_timezone(&Utc);
        let ranged = match_increment(6000, Some(113), "2026-11-24T00:00:00+00:00", &tasks, now);
        assert_eq!(ranged["state"], "done");
        assert_eq!(ranged["task_id"], "t-late");
        let fallback = match_increment(6000, Some(50), "2026-11-23T00:00:00+00:00", &tasks, now);
        assert_eq!(fallback["state"], "unknown");
        assert!(fallback["task_id"].is_null());
        assert_eq!(fallback["candidate_task_id"], "t-early");
        let only_late = match_increment(6000, Some(50), "2026-11-24T00:04:00+00:00", &tasks, now);
        assert!(only_late["task_id"].is_null());
        assert_eq!(only_late["basis"], "time_candidate");
        assert_eq!(only_late["candidate_task_id"], "t-late");
        let at_one_minute = DateTime::parse_from_rfc3339("2026-11-24T00:01:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let waiting = match_increment(1, Some(1), "2026-11-24T00:00:01+00:00", &[], at_one_minute);
        assert_eq!(waiting["state"], "waiting");
        assert!(waiting["task_id"].is_null());
        let unknown = match_increment(1, Some(1), "2026-11-24T00:00:00+00:00", &[], at_one_minute);
        assert_eq!(unknown["state"], "unknown");
    }

    #[tokio::test]
    async fn readonly_gets_do_not_create_relay_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        assert!(!ctx.relay.paths().sqlite.exists());
        for uri in ["/api/v1/collab/status", "/api/v1/collab/peers", "/api/v1/collab/inbox", "/api/v1/collab/doctor"] {
            let (status, body) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", uri, "").await;
            assert_eq!(status, StatusCode::OK, "{uri} -> {body}");
            assert!(!ctx.relay.paths().sqlite.exists(), "只读接口 {uri} 不应当把 relay.sqlite 建出来");
        }
    }

    #[tokio::test]
    async fn stop_propagates_state_store_filesystem_error() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        ctx.relay.paths().ensure_dirs().unwrap();
        std::fs::create_dir_all(&ctx.relay.paths().state).unwrap();
        let (status, body) = call(app(ctx, "127.0.0.1:9"), "POST", "/api/v1/collab/stop", "{}").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    }
}
