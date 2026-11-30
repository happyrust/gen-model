//! 异地协同控制面（规范 8.1）。除 archives 下载外只收回环。
//!
//! 秘密字段只写进 `relay.toml`，任何应答都不带回。

use std::io::SeekFrom;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, head, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::data_interface::task_registry::{TaskEntry, TaskState};
use crate::relay::clock::now_rfc3339;
use crate::relay::config::{self, FieldError, RelayConfig};
use crate::relay::paths::{self, RelayPaths};
use crate::relay::signing;
use crate::relay::state::{self, Intent};
use crate::relay::topics;
use crate::relay::{self, conflicts, file_sync, inbox, manifest, resume};
use crate::web_service::ApiError;

const BODY_LIMIT: usize = 64 * 1024;
const DOCTOR_IDS: &[&str] = &[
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
];

static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone)]
pub struct CollabCtx {
    pub paths: RelayPaths,
    pub backend_project_code: String,
    pub backend_project_name: String,
    pub project_roots: Arc<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>,
}

impl CollabCtx {
    /// 正常启动时用。工程根在每次激活 / 预检时现算。
    pub fn from_process() -> Self {
        let option = aios_core::get_db_option();
        let paths = RelayPaths::under(paths::relay_dir_beside(
            &crate::options::active_config_path(),
        ));
        Self {
            paths,
            backend_project_code: option.project_code.clone(),
            backend_project_name: option.project_name.clone(),
            project_roots: Arc::new(live_project_roots),
        }
    }
}

fn live_project_roots() -> Vec<(String, PathBuf)> {
    let option = aios_core::get_db_option();
    crate::data_interface::project_paths::project_names(option)
        .into_iter()
        .filter_map(|name| {
            crate::data_interface::project_paths::resolve_project_root(option, &name)
                .map(|path| (name, path))
        })
        .collect()
}

pub fn router(ctx: CollabCtx) -> Router {
    let control = Router::new()
        .route(
            "/api/v1/collab/config",
            get(get_config).put(put_config).delete(delete_config),
        )
        .route("/api/v1/collab/activate", post(activate))
        .route("/api/v1/collab/stop", post(stop))
        .route("/api/v1/collab/status", get(status))
        .route("/api/v1/collab/peers", get(peers))
        .route("/api/v1/collab/doctor", get(doctor))
        .route("/api/v1/collab/test-broker", post(test_broker))
        .route("/api/v1/collab/inbox", get(inbox_list))
        .route("/api/v1/collab/activity", get(activity))
        .route("/api/v1/collab/inbox/{id}/retry", post(inbox_retry))
        .route("/api/v1/collab/push", post(push))
        .route("/api/v1/collab/pull", post(pull))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn(require_loopback));
    let archives = Router::new()
        .route("/api/v1/collab/archives", get(archives_root))
        .route("/api/v1/collab/archives/", get(archives_root))
        .route(
            "/api/v1/collab/archives/{name}",
            get(archives_file).head(archives_file),
        );
    control.merge(archives).with_state(ctx)
}

fn is_loopback(addr: SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(ip) => ip.is_loopback(),
        IpAddr::V6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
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
        Err(loopback_only())
    }
}

fn use_paths(ctx: &CollabCtx) {
    paths::set_active(ctx.paths.clone());
}

fn loopback_only() -> ApiError {
    ApiError::coded(
        StatusCode::FORBIDDEN,
        "collab.loopback_only",
        "协同控制接口只接受本机回环调用",
    )
}

fn invalid_config(error: &FieldError) -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        "collab.invalid_config",
        error.reason.clone(),
    )
    .with_detail(json!({ "field": error.field, "reason": error.reason }))
}

fn invalid_body(message: impl Into<String>) -> ApiError {
    let message = message.into();
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        "collab.invalid_config",
        message.clone(),
    )
    .with_detail(json!({ "field": "body", "reason": message }))
}

fn secret_required() -> ApiError {
    ApiError::coded(
        StatusCode::BAD_REQUEST,
        "collab.secret_required",
        "秘密字段不能为空；第一次写配置时必须给出",
    )
}

fn invalid_param(param: &str, message: impl Into<String>) -> ApiError {
    ApiError::coded(StatusCode::BAD_REQUEST, "collab.invalid_param", message)
        .with_detail(json!({ "param": param }))
}

fn not_configured() -> ApiError {
    ApiError::coded(
        StatusCode::NOT_FOUND,
        "collab.not_configured",
        "还没有 relay.toml",
    )
}

fn project_mismatch(backend: &str) -> ApiError {
    ApiError::coded(
        StatusCode::CONFLICT,
        "collab.project_mismatch",
        format!("配置的 project_code 与本后端 {backend} 不同"),
    )
}

fn not_active() -> ApiError {
    ApiError::coded(StatusCode::CONFLICT, "collab.not_active", "中继没在跑")
}

fn start_failed(message: impl Into<String>) -> ApiError {
    ApiError::coded(
        StatusCode::UNPROCESSABLE_ENTITY,
        "collab.start_failed",
        message,
    )
}

enum Loaded {
    Missing,
    Invalid(String),
    Ready(RelayConfig),
}

fn load_config(paths: &RelayPaths) -> Loaded {
    let text = match std::fs::read_to_string(&paths.config) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
        Err(error) => return Loaded::Invalid(error.to_string()),
    };
    match config::parse_toml(&text) {
        Ok(config) => Loaded::Ready(config),
        Err(errors) => Loaded::Invalid(
            errors
                .iter()
                .map(|error| format!("{}: {}", error.field, error.reason))
                .collect::<Vec<_>>()
                .join("; "),
        ),
    }
}

fn config_view(config: &RelayConfig) -> Value {
    json!({
        "group_id": config.group_id,
        "project_code": config.project_code,
        "location": config.location,
        "location_dbs": config.location_dbs,
        "broker": {
            "host": config.broker_host,
            "port": config.broker_port,
            "username": config.broker_username,
            "password_set": !config.broker_password.is_empty(),
        },
        "shared_secret_set": config.shared_secret_opt().is_some(),
        "advertise_base": config.advertise_base,
        "archives_url": config.archives_url(),
        "manifest_interval_secs": config.manifest_interval_secs,
        "detect_interval_secs": config.detect_interval_secs,
        "require_signature": config.require_signature,
        "readonly_copies": config.readonly_copies,
        "backup_keep": config.backup_keep,
        "inbox_max_attempts": config.inbox_max_attempts,
        "updated_at": config.updated_at,
    })
}

fn same_except_stamp(left: &RelayConfig, right: &RelayConfig) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    left.updated_at = None;
    right.updated_at = None;
    left == right
}

async fn get_config(State(ctx): State<CollabCtx>) -> Json<Value> {
    use_paths(&ctx);
    let (configured, config, parse_error) = match load_config(&ctx.paths) {
        Loaded::Ready(config) => (true, Some(config_view(&config)), None),
        Loaded::Missing => (false, None, None),
        Loaded::Invalid(error) => (false, None, Some(error)),
    };
    let mut body = json!({
        "configured": configured,
        "config_path": ctx.paths.config.display().to_string(),
        "backend_project_code": ctx.backend_project_code,
        "backend_project_name": ctx.backend_project_name,
        "config": config,
    });
    if let Some(error) = parse_error {
        body["parse_error"] = json!(error);
    }
    Json(body)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemberConfigInput {
    group_id: String,
    project_code: String,
    location: String,
    #[serde(default)]
    location_dbs: Vec<u32>,
    broker: BrokerInput,
    #[serde(default)]
    shared_secret: Option<String>,
    advertise_base: String,
    #[serde(default)]
    manifest_interval_secs: Option<u64>,
    #[serde(default)]
    detect_interval_secs: Option<u64>,
    #[serde(default)]
    require_signature: Option<bool>,
    #[serde(default)]
    readonly_copies: Option<bool>,
    #[serde(default)]
    backup_keep: Option<u32>,
    #[serde(default)]
    inbox_max_attempts: Option<u32>,
    #[serde(default)]
    check_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrokerInput {
    host: String,
    #[serde(default)]
    port: Option<u16>,
    username: String,
    #[serde(default)]
    password: Option<String>,
}

async fn put_config(
    State(ctx): State<CollabCtx>,
    body: Result<Json<MemberConfigInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(input) = body.map_err(|error| invalid_body(error.to_string()))?;
    let _guard = WRITES.lock().await;
    use_paths(&ctx);
    // 文件在但还不是一份完整配置（例如只有未知键）时按「还没有秘密」处理，写盘仍走 toml_edit，未知键留着。
    // 语法都坏了的文件留给 write_relay_toml 拒绝，避免悄悄覆盖。
    let previous = match load_config(&ctx.paths) {
        Loaded::Ready(config) => Some(config),
        Loaded::Missing | Loaded::Invalid(_) => None,
    };
    let password = take_secret(
        input.broker.password,
        previous.as_ref().map(|c| c.broker_password.as_str()),
    )?;
    let shared_secret = take_secret(
        input.shared_secret,
        previous.as_ref().map(|c| c.shared_secret.as_str()),
    )?;
    let mut candidate = RelayConfig {
        schema: 1,
        group_id: input.group_id,
        project_code: input.project_code,
        location: input.location,
        location_dbs: input.location_dbs,
        broker_host: input.broker.host,
        broker_port: input.broker.port.unwrap_or(1883),
        broker_username: input.broker.username,
        broker_password: password,
        shared_secret,
        advertise_base: input.advertise_base,
        manifest_interval_secs: input.manifest_interval_secs.unwrap_or(300),
        detect_interval_secs: input.detect_interval_secs.unwrap_or(30),
        require_signature: input.require_signature.unwrap_or(true),
        readonly_copies: input.readonly_copies.unwrap_or(true),
        backup_keep: input.backup_keep.unwrap_or(2) as usize,
        inbox_max_attempts: input.inbox_max_attempts.unwrap_or(12),
        updated_at: previous
            .as_ref()
            .and_then(|config| config.updated_at.clone()),
    };
    if let Some(error) = config::validate(&candidate).into_iter().next() {
        return Err(invalid_config(&error));
    }
    if !candidate.project_matches(&ctx.backend_project_code) {
        return Err(project_mismatch(&ctx.backend_project_code));
    }
    let saved = !input.check_only;
    if saved {
        let secret_rotated = previous
            .as_ref()
            .is_some_and(|prev| prev.shared_secret != candidate.shared_secret);
        candidate.updated_at = Some(now_rfc3339());
        write_relay_toml(&ctx.paths, &candidate)?;
        if secret_rotated {
            manifest::clear_peers().await;
            conflicts::clear();
        } else {
            manifest::purge_foreign_group_peers(&candidate.group_id).await;
        }
        log::info!(
            "collab: 已写入成员配置 group={} location={}",
            candidate.group_id,
            candidate.location
        );
    }
    let active = relay::is_active().await;
    let compared = if saved {
        &candidate
    } else {
        previous.as_ref().unwrap_or(&candidate)
    };
    let pending = if active && (saved || previous.is_some()) {
        match relay::runtime_view(&crate::relay::clock::SystemClock)
            .await
            .config
        {
            Some(running) => !same_except_stamp(&running, compared),
            None => false,
        }
    } else {
        false
    };
    Ok(Json(json!({
        "saved": saved,
        "active": active,
        "pending_activation": pending,
        "config": config_view(&candidate),
    })))
}

fn take_secret(incoming: Option<String>, previous: Option<&str>) -> Result<String, ApiError> {
    match incoming {
        Some(value) if value.is_empty() => Err(secret_required()),
        Some(value) => Ok(value),
        None => match previous.filter(|value| !value.is_empty()) {
            Some(value) => Ok(value.to_string()),
            None => Err(secret_required()),
        },
    }
}

fn write_relay_toml(paths: &RelayPaths, config: &RelayConfig) -> Result<(), ApiError> {
    paths.ensure_dirs().map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("创建中继目录失败：{error}"),
        )
    })?;
    let text = if paths.config.is_file() {
        std::fs::read_to_string(&paths.config).unwrap_or_default()
    } else {
        String::new()
    };
    let mut document: toml_edit::DocumentMut = text.parse().map_err(|error| {
        invalid_config(&FieldError {
            field: "relay.toml".into(),
            reason: format!("现有文件不是合法 TOML：{error}"),
        })
    })?;
    let mut dbs = toml_edit::Array::new();
    for db in &config.location_dbs {
        dbs.push(*db as i64);
    }
    for (key, item) in [
        ("schema", toml_edit::value(config.schema as i64)),
        ("group_id", toml_edit::value(&config.group_id)),
        ("project_code", toml_edit::value(&config.project_code)),
        ("location", toml_edit::value(&config.location)),
        (
            "location_dbs",
            toml_edit::Item::Value(toml_edit::Value::Array(dbs)),
        ),
        ("broker_host", toml_edit::value(&config.broker_host)),
        ("broker_port", toml_edit::value(config.broker_port as i64)),
        ("broker_username", toml_edit::value(&config.broker_username)),
        ("broker_password", toml_edit::value(&config.broker_password)),
        ("shared_secret", toml_edit::value(&config.shared_secret)),
        ("advertise_base", toml_edit::value(&config.advertise_base)),
        (
            "manifest_interval_secs",
            toml_edit::value(config.manifest_interval_secs as i64),
        ),
        (
            "detect_interval_secs",
            toml_edit::value(config.detect_interval_secs as i64),
        ),
        (
            "require_signature",
            toml_edit::value(config.require_signature),
        ),
        ("readonly_copies", toml_edit::value(config.readonly_copies)),
        ("backup_keep", toml_edit::value(config.backup_keep as i64)),
        (
            "inbox_max_attempts",
            toml_edit::value(config.inbox_max_attempts as i64),
        ),
        (
            "updated_at",
            toml_edit::value(config.updated_at.as_deref().unwrap_or("")),
        ),
    ] {
        document[key] = item;
    }
    if paths.config.is_file() {
        let backup = paths.config.with_extension("toml.bak");
        std::fs::copy(&paths.config, &backup).map_err(|error| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("写备份失败：{error}"),
            )
        })?;
    }
    crate::relay::persist::atomic_write(paths.config.as_path(), document.to_string().as_bytes())
        .map_err(|error| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("写 relay.toml 失败：{error}"),
            )
        })
}

async fn delete_config(State(ctx): State<CollabCtx>) -> Result<Json<Value>, ApiError> {
    let _guard = WRITES.lock().await;
    use_paths(&ctx);
    if !ctx.paths.config.is_file() {
        return Err(not_configured());
    }
    let was_active = relay::is_active().await;
    relay::stop().await;
    let _ = std::fs::remove_file(&ctx.paths.config);
    let _ = std::fs::remove_file(&ctx.paths.state);
    let cleared_peers = manifest::clear_peers().await;
    log::info!("collab: 已退出协同 was_active={was_active} cleared_peers={cleared_peers}");
    Ok(Json(json!({ "removed": true, "was_active": was_active })))
}

async fn activate(State(ctx): State<CollabCtx>) -> Result<Json<Value>, ApiError> {
    let _guard = WRITES.lock().await;
    use_paths(&ctx);
    let config = match load_config(&ctx.paths) {
        Loaded::Ready(config) => config,
        Loaded::Missing => return Err(not_configured()),
        Loaded::Invalid(error) => return Err(start_failed(error)),
    };
    if !config.project_matches(&ctx.backend_project_code) {
        return Err(project_mismatch(&ctx.backend_project_code));
    }
    let roots = (ctx.project_roots)();
    if roots.is_empty() {
        return Err(start_failed("工程根不可用"));
    }
    let outcome = relay::start(relay::StartRequest {
        config: Arc::new(config),
        paths: ctx.paths.clone(),
        project_roots: roots,
    })
    .await
    .map_err(|error| start_failed(format!("{error:#}")))?;
    if let Err(error) = state::store(&ctx.paths.state, Intent::Active) {
        relay::stop().await;
        return Err(start_failed(format!("写 state.json 失败：{error}")));
    }
    let body = status_body(&ctx).await;
    Ok(Json(json!({
        "active": true,
        "activated_at": outcome.activated_at.to_rfc3339(),
        "reused_subscriber": outcome.reused_subscriber,
        "status": body,
    })))
}

async fn stop(State(ctx): State<CollabCtx>) -> Json<Value> {
    let _guard = WRITES.lock().await;
    use_paths(&ctx);
    relay::stop().await;
    let stopped_at = now_rfc3339();
    if let Err(error) = state::store(&ctx.paths.state, Intent::Stopped) {
        log::warn!("collab: 写 stopped 意图失败：{error}");
    }
    Json(json!({ "active": false, "stopped_at": stopped_at }))
}

async fn status(State(ctx): State<CollabCtx>) -> Json<Value> {
    use_paths(&ctx);
    Json(status_body(&ctx).await)
}

async fn status_body(ctx: &CollabCtx) -> Value {
    let loaded = load_config(&ctx.paths);
    let configured = matches!(loaded, Loaded::Ready(_));
    let intent_file = state::load(&ctx.paths.state);
    let intent = match intent_file.as_ref().map(|file| file.intent) {
        Some(Intent::Active) => "active",
        Some(Intent::Stopped) => "stopped",
        None => "never",
    };
    let view = relay::runtime_view(&crate::relay::clock::SystemClock).await;
    let file_config = match &loaded {
        Loaded::Ready(config) => Some(config),
        _ => None,
    };
    let shown = view.config.as_deref().or(file_config);
    let inbox_counts = inbox::counts().await;
    let resume_snap = resume::snapshot();
    let publish = manifest::publish_snapshot();
    json!({
        "configured": configured,
        "active": view.active,
        "intent": intent,
        "intent_changed_at": intent_file.as_ref().map(|file| file.changed_at.clone()),
        "group_id": shown.map(|config| config.group_id.clone()),
        "location": shown.map(|config| config.location.clone()),
        "project_code": shown.map(|config| config.project_code.clone()),
        "location_dbs": shown.map(|config| config.location_dbs.clone()),
        "activated_at": view.activated_at.map(|at| at.to_rfc3339()),
        "publisher": view.publisher.as_ref().map(conn_json),
        "subscriber": view.subscriber.as_ref().map(conn_json),
        "watch": view.watch.as_ref().map(|watch| json!({
            "running": watch.running,
            "last_round_at": watch.last_round_completed_at.map(|at| at.to_rfc3339()),
            "interval_secs": shown.map(|config| config.detect_interval_secs).unwrap_or(30),
        })),
        "subscription": view.subscription.as_ref().map(|sub| json!({
            "running": sub.running,
            "last_message_at": sub.last_message_at.map(|at| at.to_rfc3339()),
        })),
        "manifest": if configured {
            Some(json!({
                "last_published_at": publish.last_published_at.map(|at| at.to_rfc3339()),
                "last_error": publish.last_error,
                "owned_count": publish.owned_count,
            }))
        } else {
            None
        },
        "inbox": {
            "pending": inbox_counts.pending,
            "running": inbox_counts.running,
            "retrying": inbox_counts.retrying,
            "dead": inbox_counts.dead,
            "done": inbox_counts.done,
        },
        "resume": {
            "state": resume_snap.state,
            "attempts": resume_snap.attempts,
            "reason": resume_snap.reason,
            "last_error": resume_snap.last_error,
            "updated_at": resume_snap.updated_at.map(|at| at.to_rfc3339()),
        },
        "conflicts": conflicts::as_warnings(),
        "backend_version": env!("CARGO_PKG_VERSION"),
    })
}

fn conn_json(snapshot: &crate::relay::health::ConnSnapshot) -> Value {
    let disconnected = snapshot.state == crate::relay::health::ConnState::Disconnected;
    json!({
        "state": snapshot.state,
        "state_changed_at": snapshot.state_changed_at.map(|at| at.to_rfc3339()),
        "last_error": if disconnected { snapshot.last_error.clone() } else { None },
        "last_error_at": if disconnected { snapshot.last_error_at.map(|at| at.to_rfc3339()) } else { None },
    })
}

async fn peers(State(ctx): State<CollabCtx>) -> Json<Value> {
    use_paths(&ctx);
    let (location, dbs, group, interval) = match load_config(&ctx.paths) {
        Loaded::Ready(config) => (
            config.location,
            config.location_dbs,
            config.group_id,
            config.manifest_interval_secs,
        ),
        _ => (String::new(), Vec::new(), String::new(), 300),
    };
    let mut view = manifest::peers_view(&group, &location, &dbs).await;
    if let Some(object) = view.as_object_mut() {
        object.remove("success");
        object.remove("mode");
        object.insert("relay_active".into(), json!(relay::is_active().await));
    }
    if let Some(items) = view.get_mut("items").and_then(Value::as_array_mut) {
        for item in items {
            let age = item.get("age_secs").and_then(Value::as_i64).unwrap_or(0);
            let stale = age > (interval as i64).saturating_mul(3);
            if let Some(object) = item.as_object_mut() {
                object.insert("stale".into(), json!(stale));
            }
        }
    }
    Json(view)
}

async fn doctor(State(ctx): State<CollabCtx>) -> Json<Value> {
    use_paths(&ctx);
    let started = Instant::now();
    let checks = run_doctor(&ctx).await;
    let mut ok = 0u64;
    let mut warn = 0u64;
    let mut fail = 0u64;
    let mut skip = 0u64;
    for check in &checks {
        match check["status"].as_str().unwrap_or("fail") {
            "ok" => ok += 1,
            "warn" => warn += 1,
            "skip" => skip += 1,
            _ => fail += 1,
        }
    }
    let summary = json!({ "ok": ok, "warn": warn, "fail": fail, "skip": skip });
    Json(json!({
        "checks": checks,
        "summary": summary,
        "latency_ms": started.elapsed().as_millis() as u64,
    }))
}

fn check(id: &str, status: &str, message: impl Into<String>, fix: Option<&str>) -> Value {
    json!({
        "id": id,
        "status": status,
        "message": message.into(),
        "fix": fix,
    })
}

async fn run_doctor(ctx: &CollabCtx) -> Vec<Value> {
    let loaded = load_config(&ctx.paths);
    let ready = match &loaded {
        Loaded::Ready(config) => Some(config),
        _ => None,
    };
    let mut checks = Vec::with_capacity(DOCTOR_IDS.len());
    checks.push(match &loaded {
        Loaded::Missing => check(
            "config.file",
            "fail",
            "relay.toml 不在",
            Some("先在组网向导里下发成员配置"),
        ),
        Loaded::Invalid(error) => check(
            "config.file",
            "fail",
            format!("relay.toml 解析失败：{error}"),
            None,
        ),
        Loaded::Ready(_) => check("config.file", "ok", "relay.toml 可读", None),
    });
    checks.push(match ready {
        None => check("config.project_code", "skip", "没有可用配置", None),
        Some(config) if config.project_matches(&ctx.backend_project_code) => {
            check("config.project_code", "ok", "与本后端工程代号一致", None)
        }
        Some(_) => check(
            "config.project_code",
            "fail",
            format!("与本后端 {} 不同", ctx.backend_project_code),
            Some("把成员的 project_code 改成这个后端的工程代号"),
        ),
    });
    checks.push(match ready {
        None => check("config.location", "skip", "没有可用配置", None),
        Some(config) if config::is_ident(&config.location) => {
            check("config.location", "ok", "标识格式合法", None)
        }
        Some(_) => check("config.location", "fail", "不合标识格式", None),
    });
    checks.push(match ready {
        None => check("config.location_dbs", "skip", "没有可用配置", None),
        Some(config) if config.location_dbs.is_empty() => check(
            "config.location_dbs",
            "warn",
            "自有库为空，本站只收不发",
            None,
        ),
        Some(_) => check("config.location_dbs", "ok", "已分配自有库", None),
    });
    let roots = (ctx.project_roots)();
    checks.push(if roots.is_empty() {
        check(
            "project.roots",
            "fail",
            "工程根不可用",
            Some("确认本后端已经能定位工程目录"),
        )
    } else {
        check(
            "project.roots",
            "ok",
            format!("{} 个工程根", roots.len()),
            None,
        )
    });
    checks.push(index_check(ctx, ready));
    checks.push(writable_check(ctx, ready));
    let probe = match ready {
        Some(config) => Some(
            probe_broker(
                &config.broker_host,
                config.broker_port,
                &config.broker_username,
                &config.broker_password,
                Some(config.group_id.as_str()),
            )
            .await,
        ),
        None => None,
    };
    checks.push(match &probe {
        None => check("broker.connect", "skip", "没有可用配置", None),
        Some(probe) if probe.reachable => {
            check("broker.connect", "ok", probe.message.clone(), None)
        }
        Some(probe) => check(
            "broker.connect",
            "fail",
            probe.message.clone(),
            Some("核对 broker 地址、端口和口令"),
        ),
    });
    checks.push(match &probe {
        None => check("broker.acl", "skip", "没有可用配置", None),
        Some(probe) if !probe.reachable => check("broker.acl", "skip", "还没连上 broker", None),
        Some(probe) => match probe.subscribe_ok {
            Some(true) => check("broker.acl", "ok", "可以订阅本组清单", None),
            Some(false) => check(
                "broker.acl",
                "fail",
                "订阅本组清单被拒",
                Some("ACL 要放行 Sync/E3d/<group_id> 与 Sync/E3d/<group_id>/#"),
            ),
            None => check("broker.acl", "skip", "没有组标识，没测订阅", None),
        },
    });
    checks.push(advertise_self(ready).await);
    checks.push(match ready {
        None => check("advertise.loopback", "skip", "没有可用配置", None),
        Some(config) if advertise_is_loopback(&config.advertise_base) => check(
            "advertise.loopback",
            "warn",
            "advertise_base 是回环地址，只适合本机多站点",
            None,
        ),
        Some(_) => check(
            "advertise.loopback",
            "ok",
            "advertise_base 不是回环地址",
            None,
        ),
    });
    checks.push(match ready {
        None => check("security.signature", "skip", "没有可用配置", None),
        Some(config) if !config.require_signature => check(
            "security.signature",
            "warn",
            "require_signature = false，无签名消息也会收",
            None,
        ),
        Some(_) => check("security.signature", "ok", "无签名消息会拒收", None),
    });
    let active = relay::is_active().await;
    let intent = state::load(&ctx.paths.state).map(|file| file.intent);
    let resume_snap = resume::snapshot();
    checks.push(match intent {
        None => check("relay.active", "skip", "还没激活过", None),
        Some(Intent::Stopped) => check("relay.active", "warn", "意图是 stopped", None),
        Some(Intent::Active) if active => check("relay.active", "ok", "在跑", None),
        Some(Intent::Active) => check(
            "relay.active",
            "fail",
            format!(
                "意图是 active 但没在跑{}",
                resume_snap
                    .last_error
                    .as_deref()
                    .map(|error| format!("：{error}"))
                    .unwrap_or_default()
            ),
            Some("看 resume.last_error，或再激活一次"),
        ),
    });
    let view = relay::runtime_view(&crate::relay::clock::SystemClock).await;
    checks.push(mqtt_check(
        "mqtt.publisher",
        view.active,
        view.publisher.as_ref(),
    ));
    checks.push(mqtt_check(
        "mqtt.subscriber",
        view.active,
        view.subscriber.as_ref(),
    ));
    let counts = inbox::counts().await;
    checks.push(if counts.dead > 0 {
        check(
            "inbox.dead",
            "warn",
            format!("{} 条死信", counts.dead),
            Some("在收件箱里重试或核对对端下载地址"),
        )
    } else {
        check("inbox.dead", "ok", "没有死信", None)
    });
    let peer_view = match ready {
        Some(config) => {
            manifest::peers_view(&config.group_id, &config.location, &config.location_dbs).await
        }
        None => json!({ "items": [], "warnings": [] }),
    };
    let warnings = peer_view
        .get("warnings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let items = peer_view
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let conflict_kinds = ["duplicate_location", "dbnums_overlap", "mqtt_flapping"];
    let hard: Vec<_> = warnings
        .iter()
        .filter(|item| {
            item.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|kind| conflict_kinds.contains(&kind))
        })
        .collect();
    checks.push(if items.is_empty() && hard.is_empty() {
        check("peers.conflicts", "skip", "还没收到任何对端清单", None)
    } else if hard.is_empty() {
        check(
            "peers.conflicts",
            "ok",
            "没有库号重叠、location 重名或连接互踢",
            None,
        )
    } else {
        check(
            "peers.conflicts",
            "fail",
            format!("{} 条冲突", hard.len()),
            Some("调整成员的 location 和自有库号"),
        )
    });
    let rejected: Vec<String> = items
        .iter()
        .filter(|item| item.get("outcome").and_then(Value::as_str) == Some("rejected"))
        .filter_map(|item| {
            item.get("location")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    checks.push(if rejected.is_empty() {
        check("peers.signature", "ok", "没有被拒的对端清单", None)
    } else {
        check(
            "peers.signature",
            "fail",
            format!("对端清单被拒：{}", rejected.join(", ")),
            Some("多半是共享密钥不一致，轮换全组密钥"),
        )
    });
    let interval = ready
        .map(|config| config.manifest_interval_secs)
        .unwrap_or(300);
    let stale: Vec<String> = items
        .iter()
        .filter(|item| {
            item.get("age_secs")
                .and_then(Value::as_i64)
                .is_some_and(|age| age > (interval as i64).saturating_mul(3))
        })
        .filter_map(|item| {
            item.get("location")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    checks.push(if stale.is_empty() {
        check("peers.stale", "ok", "没有过期的对端清单", None)
    } else {
        check(
            "peers.stale",
            "warn",
            format!("清单过期：{}", stale.join(", ")),
            None,
        )
    });
    debug_assert_eq!(checks.len(), DOCTOR_IDS.len());
    checks
}

fn index_check(ctx: &CollabCtx, ready: Option<&RelayConfig>) -> Value {
    let Some(config) = ready else {
        return check("project.index", "skip", "没有可用配置", None);
    };
    if !ctx.paths.sqlite.is_file() {
        return check("project.index", "skip", "索引还没建", None);
    }
    let table = rusqlite::Connection::open(&ctx.paths.sqlite)
        .and_then(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='db_file_index'",
                [],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap_or(0);
    if table == 0 {
        return check("project.index", "skip", "索引还没建", None);
    }
    let records = crate::relay::db_index::DbIndexStore::open(&ctx.paths.sqlite)
        .map(|store| store.all_db_files())
        .unwrap_or_default();
    let have: std::collections::BTreeSet<u32> = records.iter().map(|record| record.dbnum).collect();
    let missing: Vec<u32> = config
        .location_dbs
        .iter()
        .copied()
        .filter(|db| !have.contains(db))
        .collect();
    if missing.is_empty() {
        check("project.index", "ok", "自有库都在文件索引里", None)
    } else {
        check(
            "project.index",
            "warn",
            format!("文件索引里找不到自有库 {missing:?}"),
            None,
        )
    }
}

fn writable_check(ctx: &CollabCtx, ready: Option<&RelayConfig>) -> Value {
    let Some(config) = ready else {
        return check("project.own_writable", "skip", "没有可用配置", None);
    };
    if config.location_dbs.is_empty() || !ctx.paths.sqlite.is_file() {
        return check("project.own_writable", "ok", "没有需要写的自有库文件", None);
    }
    let Ok(store) = crate::relay::db_index::DbIndexStore::open(&ctx.paths.sqlite) else {
        return check("project.own_writable", "skip", "索引还没建", None);
    };
    let readonly: Vec<String> = store
        .all_db_files()
        .into_iter()
        .filter(|record| config.location_dbs.contains(&record.dbnum))
        .filter(|record| file_sync::is_readonly(Path::new(&record.file_path)))
        .map(|record| record.file_name)
        .collect();
    if readonly.is_empty() {
        check("project.own_writable", "ok", "自有库文件可写", None)
    } else {
        check(
            "project.own_writable",
            "fail",
            format!("自有库文件是只读的：{}", readonly.join(", ")),
            Some("去掉这些文件的只读属性；只读应该只打在外库副本上"),
        )
    }
}

fn mqtt_check(
    id: &str,
    active: bool,
    snapshot: Option<&crate::relay::health::ConnSnapshot>,
) -> Value {
    if !active {
        return check(id, "skip", "中继没在跑", None);
    }
    match snapshot {
        Some(snapshot) if snapshot.state == crate::relay::health::ConnState::Connected => {
            check(id, "ok", "已连接", None)
        }
        Some(snapshot) => check(
            id,
            "fail",
            format!(
                "没连上（{}）",
                serde_json::to_value(snapshot.state).unwrap_or(json!("unknown"))
            ),
            None,
        ),
        None => check(id, "skip", "中继没在跑", None),
    }
}

async fn advertise_self(ready: Option<&RelayConfig>) -> Value {
    let Some(config) = ready else {
        return check("advertise.self", "skip", "没有可用配置", None);
    };
    let url = format!("{}/", config.archives_url());
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            return check(
                "advertise.self",
                "fail",
                format!("探测器初始化失败：{error}"),
                None,
            );
        }
    };
    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => check(
            "advertise.self",
            "ok",
            format!("GET {url} 返回 {}", response.status()),
            None,
        ),
        Ok(response) => check(
            "advertise.self",
            "fail",
            format!("GET {url} 返回 {}", response.status()),
            Some("本机后端端口要对其他成员开放，并确认 advertise_base 写的是他们能访问的地址"),
        ),
        Err(error) => check(
            "advertise.self",
            "fail",
            format!("GET {url} 失败：{error}"),
            Some("本机后端端口要对其他成员开放，并确认 advertise_base 写的是他们能访问的地址"),
        ),
    }
}

fn advertise_is_loopback(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    match url.host_str().unwrap_or("") {
        "localhost" | "127.0.0.1" | "::1" | "[::1]" => true,
        host => host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback()),
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct BrokerProbeInput {
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    group_id: Option<String>,
}

async fn test_broker(
    State(ctx): State<CollabCtx>,
    body: Result<Json<BrokerProbeInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(input) = body.map_err(|error| invalid_param("body", error.to_string()))?;
    use_paths(&ctx);
    let file = match load_config(&ctx.paths) {
        Loaded::Ready(config) => Some(config),
        _ => None,
    };
    let host = input
        .host
        .or_else(|| file.as_ref().map(|config| config.broker_host.clone()))
        .unwrap_or_default();
    let port = input
        .port
        .or_else(|| file.as_ref().map(|config| config.broker_port))
        .unwrap_or(1883);
    let username = input
        .username
        .or_else(|| file.as_ref().map(|config| config.broker_username.clone()))
        .unwrap_or_default();
    let password = input
        .password
        .or_else(|| file.as_ref().map(|config| config.broker_password.clone()))
        .unwrap_or_default();
    let group_id = input
        .group_id
        .or_else(|| file.as_ref().map(|config| config.group_id.clone()));
    if host.is_empty()
        || host.contains("://")
        || host.contains('/')
        || host.chars().any(|ch| ch.is_whitespace())
        || !(1..=65535).contains(&port)
    {
        return Err(invalid_param("host", "broker 主机或端口不合法"));
    }
    if let Some(group) = group_id.as_deref()
        && !group.is_empty()
        && !config::is_ident(group)
    {
        return Err(invalid_param("group_id", "组标识不合法"));
    }
    let probe = probe_broker(
        &host,
        port,
        &username,
        &password,
        group_id.as_deref().filter(|group| !group.is_empty()),
    )
    .await;
    Ok(Json(probe_json(&probe)))
}

struct Probe {
    reachable: bool,
    auth: &'static str,
    connack: Option<u8>,
    subscribe_ok: Option<bool>,
    message: String,
    latency_ms: u64,
}

/// `probe-<pid>-<unix_ms>-<seq>`。刚创建的 `Instant` 立刻取 elapsed 几乎恒为 0，
/// doctor 与 test-broker 会抢同一个 `probe-<pid>-0`。序号加毫秒戳，且只含 ASCII。
fn probe_client_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    format!("probe-{}-{unix_ms}-{seq}", std::process::id())
}

fn probe_json(probe: &Probe) -> Value {
    json!({
        "reachable": probe.reachable,
        "auth": probe.auth,
        "connack": probe.connack,
        "subscribe_ok": probe.subscribe_ok,
        "message": probe.message,
        "latency_ms": probe.latency_ms,
    })
}

async fn probe_broker(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    group_id: Option<&str>,
) -> Probe {
    use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
    let started = Instant::now();
    let auth = if username.is_empty() {
        "anonymous"
    } else {
        "password"
    };
    let client_id = probe_client_id();
    let mut options = MqttOptions::new(client_id, host, port);
    options.set_keep_alive(Duration::from_secs(30));
    options.set_clean_session(true);
    if !username.is_empty() {
        options.set_credentials(username, password);
    }
    let (client, mut event_loop) = AsyncClient::new(options, 8);
    let connect = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match event_loop.poll().await {
                Ok(Event::Incoming(Packet::ConnAck(ack))) => return Ok(ack.code as u8),
                Ok(_) => continue,
                Err(error) => return Err(error),
            }
        }
    })
    .await;
    let connack = match connect {
        Ok(Ok(0)) => 0,
        Ok(Ok(code)) => {
            let _ = client.disconnect().await;
            let message = match code {
                4 | 5 => format!("口令错（CONNACK {code}）"),
                _ => format!("broker 拒绝连接（CONNACK {code}）"),
            };
            return Probe {
                reachable: false,
                auth,
                connack: Some(code),
                subscribe_ok: None,
                message,
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
        Ok(Err(rumqttc::ConnectionError::ConnectionRefused(code))) => {
            let code = code as u8;
            let _ = client.disconnect().await;
            let message = match code {
                4 | 5 => format!("口令错（CONNACK {code}）"),
                _ => format!("broker 拒绝连接（CONNACK {code}）"),
            };
            return Probe {
                reachable: false,
                auth,
                connack: Some(code),
                subscribe_ok: None,
                message,
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
        Ok(Err(error)) => {
            let _ = client.disconnect().await;
            return Probe {
                reachable: false,
                auth,
                connack: None,
                subscribe_ok: None,
                message: format!("连不上：{error}"),
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
        Err(_) => {
            let _ = client.disconnect().await;
            return Probe {
                reachable: false,
                auth,
                connack: None,
                subscribe_ok: None,
                message: "连不上：5 秒内没有 CONNACK".into(),
                latency_ms: started.elapsed().as_millis() as u64,
            };
        }
    };
    let Some(group_id) = group_id else {
        let _ = client.disconnect().await;
        return Probe {
            reachable: true,
            auth,
            connack: Some(connack),
            subscribe_ok: None,
            message: "已连接".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        };
    };
    let filter = topics::manifest_filter(group_id);
    if let Err(error) = client.subscribe(&filter, QoS::AtLeastOnce).await {
        let _ = client.disconnect().await;
        return Probe {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(false),
            message: format!("订阅被拒：{error}"),
            latency_ms: started.elapsed().as_millis() as u64,
        };
    }
    let sub = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match event_loop.poll().await {
                Ok(Event::Incoming(Packet::SubAck(ack))) => {
                    let ok = ack
                        .return_codes
                        .iter()
                        .all(|code| matches!(code, rumqttc::SubscribeReasonCode::Success(_)));
                    return Ok(ok);
                }
                Ok(_) => continue,
                Err(error) => return Err(error.to_string()),
            }
        }
    })
    .await;
    let _ = client.disconnect().await;
    match sub {
        Ok(Ok(true)) => Probe {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(true),
            message: "已连接".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
        Ok(Ok(false)) => Probe {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(false),
            message: "订阅被拒".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
        _ => Probe {
            reachable: true,
            auth,
            connack: Some(0),
            subscribe_ok: Some(false),
            message: "订阅被拒：没有收到 SUBACK".into(),
            latency_ms: started.elapsed().as_millis() as u64,
        },
    }
}

#[derive(Debug, Deserialize)]
struct InboxQuery {
    state: Option<String>,
    limit: Option<u32>,
}

async fn inbox_list(
    State(ctx): State<CollabCtx>,
    Query(query): Query<InboxQuery>,
) -> Result<Json<Value>, ApiError> {
    use_paths(&ctx);
    let state = match query.state.as_deref() {
        None => None,
        Some("pending") => Some(inbox::InboxState::Pending),
        Some("running") => Some(inbox::InboxState::Running),
        Some("done") => Some(inbox::InboxState::Done),
        Some("dead") => Some(inbox::InboxState::Dead),
        Some("superseded") => Some(inbox::InboxState::Superseded),
        Some(_) => {
            return Err(invalid_param(
                "state",
                "state 只能是 pending、running、done、dead、superseded",
            ));
        }
    };
    let limit = query.limit.unwrap_or(100);
    if !(1..=500).contains(&limit) {
        return Err(invalid_param("limit", "limit 必须在 1–500"));
    }
    let items = inbox::list(state, limit as usize).await.map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            error.to_string(),
        )
    })?;
    let counts = inbox::counts().await;
    let items: Vec<Value> = items
        .into_iter()
        .map(|row| {
            json!({
                "id": row.id,
                "msg_id": row.msg_id,
                "location": row.location,
                "file_name": row.file_name,
                "dbnum": row.dbnum,
                "url": strip_query(&row.url),
                "declared_hash": row.declared_hash,
                "declared_sesno": row.declared_sesno,
                "msg_timestamp": row.msg_timestamp,
                "target_path": row.target_path,
                "state": row.state,
                "attempts": row.attempts,
                "next_retry_at": row.next_retry_at,
                "last_error": row.last_error.as_deref().map(crate::relay::text::redact_url_queries),
                "last_status": row.last_status,
                "created_at": row.created_at,
                "updated_at": row.updated_at,
            })
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "counts": counts,
        "limit": limit,
    })))
}

fn strip_query(url: &str) -> String {
    crate::relay::text::strip_url_query(url)
}

async fn inbox_retry(
    State(ctx): State<CollabCtx>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    use_paths(&ctx);
    let ok = inbox::retry(id.clone()).await.map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            error.to_string(),
        )
    })?;
    if !ok {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "collab.inbox_not_found",
            "收件箱没有这行，或这行不是 dead / pending",
        ));
    }
    Ok(Json(json!({ "id": id, "state": "pending" })))
}

#[derive(Debug, Deserialize)]
struct ActivityQuery {
    recent: Option<u32>,
}

struct ActivityRead {
    queued: u64,
    published: Vec<Value>,
    landed: Vec<LandedItem>,
}

struct LandedItem {
    inbox_id: String,
    from: String,
    file_name: String,
    dbnum: Option<u32>,
    sesno: Option<u32>,
    received_at: String,
    finished_at: String,
    outcome: &'static str,
    error: Option<String>,
    next_retry_at: Option<String>,
}

impl ActivityRead {
    fn empty() -> Self {
        Self {
            queued: 0,
            published: Vec::new(),
            landed: Vec::new(),
        }
    }
}

/// `GET /api/v1/collab/activity`：发布记录、落盘记录，以及正在处理的那一行。库不在时列表为空。
async fn activity(
    State(ctx): State<CollabCtx>,
    Query(query): Query<ActivityQuery>,
) -> Result<Json<Value>, ApiError> {
    let recent = query.recent.unwrap_or(20);
    if !(1..=50).contains(&recent) {
        return Err(invalid_param("recent", "recent 必须在 1–50"));
    }
    let location = match load_config(&ctx.paths) {
        Loaded::Ready(config) => Some(config.location),
        Loaded::Missing | Loaded::Invalid(_) => None,
    };
    let sqlite = ctx.paths.sqlite.clone();
    let archives = ctx.paths.archives.clone();
    let read =
        tokio::task::spawn_blocking(move || read_activity_tables(&sqlite, &archives, recent))
            .await
            .unwrap_or_else(|error| {
                log::warn!("collab activity 查询任务异常，按空结果返回: {error}");
                ActivityRead::empty()
            });
    Ok(Json(json!({
        "generated_at": now_rfc3339(),
        "location": location,
        "queued": read.queued,
        "in_flight": relay::activity::current(),
        "published": read.published,
        "landed": landed_values(read.landed),
    })))
}

fn read_activity_tables(sqlite: &Path, archives: &Path, recent: u32) -> ActivityRead {
    let Some(conn) = open_activity_db(sqlite) else {
        return ActivityRead::empty();
    };
    let published = match query_published(&conn, archives, recent) {
        Ok(rows) => rows,
        Err(error) => {
            log::warn!("collab activity 读取 published 失败，按空列表返回: {error}");
            Vec::new()
        }
    };
    let landed = match query_landed(&conn, recent) {
        Ok(rows) => rows,
        Err(error) => {
            log::warn!("collab activity 读取 landed 失败，按空列表返回: {error}");
            Vec::new()
        }
    };
    let queued = match query_queued(&conn) {
        Ok(count) => count,
        Err(error) => {
            log::warn!("collab activity 读取 queued 失败，按 0 返回: {error}");
            0
        }
    };
    ActivityRead {
        queued,
        published,
        landed,
    }
}

fn open_activity_db(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_millis(200)).ok()?;
    Some(conn)
}

fn query_published(
    conn: &Connection,
    archives: &Path,
    recent: u32,
) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT file_name, sesno_from, sesno_to, diff_inserted, diff_deleted, diff_modified, \
         verify_status, created_at \
         FROM e3d_sync_ledger WHERE direction = 'outbound' \
         ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![i64::from(recent)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // 单次请求内对归档文件名做局部缓存，避免 2 秒高频轮询下对同名 .cba 重复调用 fs::metadata
    let mut size_cache: std::collections::HashMap<String, Option<u64>> =
        std::collections::HashMap::new();
    Ok(rows
        .into_iter()
        .map(
            |(file_name, sesno_from, sesno_to, inserted, deleted, modified, status, at)| {
                let sesno_to = opt_u32(sesno_to);
                let cba_name = file_sync::cba_file_name(&file_name, sesno_to);
                let cba_bytes = *size_cache.entry(cba_name).or_insert_with(|| {
                    cba_len(archives, &file_name, sesno_to)
                });
                json!({
                    "at": at,
                    "file_name": file_name,
                    "dbnum": dbnum_from_file_name(&file_name),
                    "sesno_from": opt_u32(sesno_from),
                    "sesno_to": sesno_to,
                    "cba_bytes": cba_bytes,
                    "diff": diff_value(inserted, deleted, modified),
                    "status": status,
                })
            },
        )
        .collect())
}

fn query_landed(conn: &Connection, recent: u32) -> rusqlite::Result<Vec<LandedItem>> {
    let mut stmt = conn.prepare(
        "SELECT id, location, file_name, dbnum, declared_sesno, created_at, updated_at, \
         state, attempts, last_error, last_status, next_retry_at \
         FROM relay_inbox \
         WHERE state IN ('done', 'dead') OR (state = 'pending' AND attempts > 0) \
         ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![i64::from(recent)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, String>(11)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut items = Vec::new();
    for (
        id,
        from,
        file_name,
        dbnum,
        sesno,
        received_at,
        finished_at,
        state,
        attempts,
        last_error,
        last_status,
        next_retry_at,
    ) in rows
    {
        let Some(outcome) = landing_outcome(&state, attempts, last_status.as_deref()) else {
            continue;
        };
        items.push(LandedItem {
            dbnum: opt_u32(dbnum).or_else(|| dbnum_from_file_name(&file_name)),
            sesno: opt_u32(sesno),
            error: last_error
                .as_deref()
                .map(crate::relay::text::redact_url_queries),
            next_retry_at: (outcome == "retrying").then_some(next_retry_at),
            inbox_id: id,
            from,
            file_name,
            received_at,
            finished_at,
            outcome,
        });
    }
    Ok(items)
}

fn query_queued(conn: &Connection) -> rusqlite::Result<u64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM relay_inbox WHERE state = 'pending'",
        [],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as u64)
}

fn landing_outcome(state: &str, attempts: i64, last_status: Option<&str>) -> Option<&'static str> {
    match state {
        "done" if last_status == Some("skipped") => Some("skipped"),
        "done" => Some("landed"),
        "dead" => Some("dead"),
        "pending" if attempts > 0 => Some("retrying"),
        _ => None,
    }
}

fn dbnum_from_file_name(file_name: &str) -> Option<u32> {
    let mut digits = String::new();
    for ch in file_name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        if !digits.is_empty() {
            break;
        }
    }
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn opt_u32(value: Option<i64>) -> Option<u32> {
    value.and_then(|value| u32::try_from(value).ok())
}

fn cba_len(archives: &Path, file_name: &str, sesno_to: Option<u32>) -> Option<u64> {
    let name = file_sync::cba_file_name(file_name, sesno_to);
    std::fs::metadata(archives.join(name))
        .ok()
        .map(|meta| meta.len())
}

fn diff_value(inserted: Option<i64>, deleted: Option<i64>, modified: Option<i64>) -> Value {
    if inserted.is_none() && deleted.is_none() && modified.is_none() {
        return Value::Null;
    }
    json!({
        "inserted": inserted.unwrap_or(0).max(0),
        "deleted": deleted.unwrap_or(0).max(0),
        "modified": modified.unwrap_or(0).max(0),
    })
}

fn landed_values(items: Vec<LandedItem>) -> Vec<Value> {
    let tasks = crate::data_interface::task_registry::TaskRegistry::global().list(
        None,
        Some("data_batch"),
        160,
    );
    let now = Utc::now();
    items
        .into_iter()
        .map(|item| {
            let increment = if item.outcome == "landed" {
                match item.dbnum {
                    Some(dbnum) => {
                        match_increment(dbnum, item.sesno, &item.finished_at, &tasks, now)
                    }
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
    let same: Vec<&TaskEntry> = tasks
        .iter()
        .filter(|task| task.dbnum == Some(dbnum))
        .collect();
    if let Some(sesno) = sesno {
        let ranged: Vec<&TaskEntry> = same
            .iter()
            .copied()
            .filter(|task| covers(task, sesno))
            .collect();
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
            return increment_found(task);
        }
        let age = now.signed_duration_since(finished).num_seconds();
        if (0..60).contains(&age) {
            return json!({ "state": "waiting", "task_id": Value::Null });
        }
    }
    json!({ "state": "unknown", "task_id": Value::Null })
}

fn covers(task: &TaskEntry, sesno: u32) -> bool {
    let (Some(start), Some(end)) = (task.start_sesno, task.end_sesno) else {
        return false;
    };
    let sesno = i64::from(sesno);
    sesno >= i64::from(start) && sesno <= i64::from(end)
}

fn most_recent<'a>(tasks: &[&'a TaskEntry]) -> Option<&'a TaskEntry> {
    tasks
        .iter()
        .copied()
        .max_by(|left, right| cmp_ts(&left.created_at, &right.created_at))
}

fn earliest<'a>(tasks: &[&'a TaskEntry]) -> Option<&'a TaskEntry> {
    tasks
        .iter()
        .copied()
        .min_by(|left, right| cmp_ts(&left.created_at, &right.created_at))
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
    json!({
        "state": increment_label(task.state),
        "task_id": task.task_id,
    })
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
    use_paths(&ctx);
    if !relay::request_push().await {
        return Err(not_active());
    }
    Ok(Json(json!({ "requested": true })))
}

async fn pull(State(ctx): State<CollabCtx>) -> Result<Json<Value>, ApiError> {
    use_paths(&ctx);
    let Some((peers, queued)) = relay::pull_all().await else {
        return Err(not_active());
    };
    Ok(Json(json!({ "peers": peers, "queued": queued })))
}

async fn archives_root() -> Json<Value> {
    Json(json!({ "ok": true }))
}

fn archive_name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && name.ends_with(".cba")
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// `dpcsync` 的 `HttpReader` 只发单区间 `bytes=start-end`（含首尾）。多区间退回整文件。
enum ByteRange {
    Entire,
    /// 闭区间，且已经落在 `0..total` 内。
    Partial {
        start: u64,
        end_inclusive: u64,
    },
    Unsatisfiable,
}

fn byte_range(header: Option<&str>, total: u64) -> ByteRange {
    let Some(header) = header.map(str::trim).filter(|value| !value.is_empty()) else {
        return ByteRange::Entire;
    };
    let Some(spec) = header.strip_prefix("bytes=") else {
        return ByteRange::Entire;
    };
    let spec = spec.trim();
    if spec.is_empty() {
        return ByteRange::Unsatisfiable;
    }
    if spec.contains(',') {
        return ByteRange::Entire;
    }
    if let Some(suffix) = spec.strip_prefix('-') {
        return suffix_range(suffix.trim(), total);
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return ByteRange::Unsatisfiable;
    };
    let start_raw = start_raw.trim();
    if start_raw.is_empty() {
        return ByteRange::Unsatisfiable;
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return ByteRange::Unsatisfiable;
    };
    if start >= total {
        return ByteRange::Unsatisfiable;
    }
    let end_raw = end_raw.trim();
    let end_inclusive = if end_raw.is_empty() {
        total - 1
    } else {
        let Ok(end) = end_raw.parse::<u64>() else {
            return ByteRange::Unsatisfiable;
        };
        if end < start {
            return ByteRange::Unsatisfiable;
        }
        end.min(total - 1)
    };
    ByteRange::Partial {
        start,
        end_inclusive,
    }
}

fn suffix_range(suffix: &str, total: u64) -> ByteRange {
    let Ok(len) = suffix.parse::<u64>() else {
        return ByteRange::Unsatisfiable;
    };
    if len == 0 || total == 0 {
        return ByteRange::Unsatisfiable;
    }
    let len = len.min(total);
    ByteRange::Partial {
        start: total - len,
        end_inclusive: total - 1,
    }
}

fn apply_archive_headers(response: &mut Response, len: u64, content_range: Option<&str>) {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    if let Some(content_range) = content_range
        && let Ok(value) = HeaderValue::from_str(content_range)
    {
        headers.insert(header::CONTENT_RANGE, value);
    }
}

fn range_not_satisfiable(total: u64) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    let headers = response.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
    if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
        headers.insert(header::CONTENT_RANGE, value);
    }
    response
}

fn file_body(file: tokio::fs::File, len: u64) -> Body {
    if len == 0 {
        return Body::empty();
    }
    let limited = file.take(len);
    let stream = futures_util::stream::unfold(limited, |mut file| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match file.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)), file))
            }
            Err(error) => Some((Err(error), file)),
        }
    });
    Body::from_stream(stream)
}

async fn archive_bytes(
    status: StatusCode,
    content_length: u64,
    content_range: Option<String>,
    head: bool,
    mut file: tokio::fs::File,
    start: u64,
    len: u64,
) -> Result<Response, ApiError> {
    if !head && start > 0 {
        file.seek(SeekFrom::Start(start)).await.map_err(|error| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("读取 CBA 失败：{error}"),
            )
        })?;
    }
    let body = if head {
        Body::empty()
    } else {
        file_body(file, len)
    };
    let mut response = Response::new(body);
    *response.status_mut() = status;
    apply_archive_headers(&mut response, content_length, content_range.as_deref());
    Ok(response)
}

async fn archives_file(
    State(ctx): State<CollabCtx>,
    method: Method,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    uri: axum::http::Uri,
) -> Result<Response, ApiError> {
    if !archive_name_ok(&name) {
        return Err(ApiError::coded(
            StatusCode::NOT_FOUND,
            "collab.archive_not_found",
            "没有这个 CBA",
        ));
    }
    let secret = match load_config(&ctx.paths) {
        Loaded::Ready(config) => config.shared_secret_opt().map(str::to_string),
        _ => None,
    };
    let Some(secret) = secret.filter(|value| !value.is_empty()) else {
        return Err(not_configured());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if !signing::verify_download(&name, uri.query(), Some(&secret), now) {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "collab.token_invalid",
            "下载令牌缺失、过期或对不上",
        ));
    }
    let path = ctx.paths.archives.join(&name);
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(_) => {
            return Err(ApiError::coded(
                StatusCode::NOT_FOUND,
                "collab.archive_not_found",
                "没有这个 CBA",
            ));
        }
    };
    let total = file
        .metadata()
        .await
        .map(|meta| meta.len())
        .map_err(|error| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("读取 CBA 失败：{error}"),
            )
        })?;
    let head = method == Method::HEAD;
    let requested = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());
    match byte_range(requested, total) {
        ByteRange::Entire => archive_bytes(StatusCode::OK, total, None, head, file, 0, total).await,
        ByteRange::Partial {
            start,
            end_inclusive,
        } => {
            let len = end_inclusive - start + 1;
            let content_range = format!("bytes {start}-{end_inclusive}/{total}");
            archive_bytes(
                StatusCode::PARTIAL_CONTENT,
                len,
                Some(content_range),
                head,
                file,
                start,
                len,
            )
            .await
        }
        ByteRange::Unsatisfiable => Ok(range_not_satisfiable(total)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::extract::connect_info::MockConnectInfo;
    use axum::http::Request;
    use tower::ServiceExt;

    fn lock_tests() -> std::sync::MutexGuard<'static, ()> {
        crate::relay::paths::test_lock()
    }

    fn ctx_in(dir: &Path) -> CollabCtx {
        let root = dir.join("project");
        std::fs::create_dir_all(&root).unwrap();
        CollabCtx {
            paths: RelayPaths::under(dir.join("relay")),
            backend_project_code: "SCB".into(),
            backend_project_name: "SCB".into(),
            project_roots: Arc::new(move || vec![("SCB".into(), root.clone())]),
        }
    }

    fn app(ctx: CollabCtx, peer: &str) -> Router {
        router(ctx).layer(MockConnectInfo(peer.parse::<SocketAddr>().unwrap()))
    }

    async fn call(app: Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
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
            serde_json::from_slice(&bytes)
                .unwrap_or(Value::String(String::from_utf8_lossy(&bytes).into()))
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
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let routes = [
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
            ("POST", "/api/v1/collab/inbox/nope/retry"),
            ("POST", "/api/v1/collab/push"),
            ("POST", "/api/v1/collab/pull"),
        ];
        assert_eq!(routes.len(), 14);
        for (method, uri) in routes {
            let (status, body) =
                call(app(ctx_in(dir.path()), "10.30.230.42:9"), method, uri, "{}").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri} -> {body}");
            assert_eq!(body["code"], "collab.loopback_only");
        }
    }

    #[tokio::test]
    async fn config_round_trip_hides_the_sentinel_and_keeps_unknown_keys() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        ctx.paths.ensure_dirs().unwrap();
        std::fs::write(ctx.paths.config.as_path(), "note = \"keep-me\"\n").unwrap();
        let secret = "SENTINEL-SECRET-0123456789abcdefEXTRA";
        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["saved"], true);
        let text = std::fs::read_to_string(&ctx.paths.config).unwrap();
        assert!(text.contains("keep-me"), "{text}");
        assert!(ctx.paths.config.with_extension("toml.bak").is_file());
        let (status, got) = call(
            app(ctx.clone(), "[::1]:9"),
            "GET",
            "/api/v1/collab/config",
            "",
        )
        .await;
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
        let _guard = lock_tests();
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
        assert!(!ctx.paths.config.exists());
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
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/activate",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "collab.not_configured");

        let secret = "0123456789abcdef0123456789abcdef";
        let (status, _) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let empty = CollabCtx {
            project_roots: Arc::new(|| Vec::new()),
            ..ctx.clone()
        };
        let (status, body) = call(
            app(empty, "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/activate",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["code"], "collab.start_failed");
        assert!(!ctx.paths.state.exists(), "失败不能改 state.json");
    }

    #[tokio::test]
    async fn activate_survives_a_dead_broker_and_stop_is_idempotent() {
        let _guard = lock_tests();
        relay::stop().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, _) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/activate",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["active"], true);
        assert_eq!(body["status"]["active"], true);
        assert!(ctx.paths.state.is_file());
        let (status, stopped) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/stop",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{stopped}");
        assert_eq!(stopped["active"], false);
        let (status, again) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/stop",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{again}");
        let (status, pushed) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/push",
            "{}",
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{pushed}");
        assert_eq!(pushed["code"], "collab.not_active");
        let (status, pulled) =
            call(app(ctx, "127.0.0.1:9"), "POST", "/api/v1/collab/pull", "{}").await;
        assert_eq!(pulled["code"], "collab.not_active");
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn status_covers_missing_configured_and_running() {
        let _guard = lock_tests();
        relay::stop().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, missing) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/status",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert_eq!(missing["configured"], false);
        assert_eq!(missing["active"], false);
        assert_eq!(missing["intent"], "never");
        assert!(missing["publisher"].is_null());
        assert_eq!(missing["inbox"]["dead"], 0);

        let secret = "0123456789abcdef0123456789abcdef";
        call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        let (_, configured) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/status",
            "",
        )
        .await;
        assert_eq!(configured["configured"], true);
        assert_eq!(configured["active"], false);
        assert_eq!(configured["group_id"], "scb-main");
        assert!(configured["publisher"].is_null());

        call(
            app(ctx.clone(), "127.0.0.1:9"),
            "POST",
            "/api/v1/collab/activate",
            "{}",
        )
        .await;
        let (_, running) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/status",
            "",
        )
        .await;
        assert_eq!(running["active"], true);
        assert_eq!(running["intent"], "active");
        assert!(running["publisher"].is_object());
        relay::stop().await;
    }

    #[tokio::test]
    async fn inbox_rejects_a_bad_query_and_archives_check_the_token() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/inbox?state=nope",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["code"], "collab.invalid_param");
        let (status, missing) = call(
            app(ctx.clone(), "10.1.2.3:9"),
            "GET",
            "/api/v1/collab/archives/",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{missing}");
        assert_eq!(missing["ok"], true);

        let (status, gone) = call(
            app(ctx.clone(), "10.1.2.3:9"),
            "GET",
            "/api/v1/collab/archives/a.cba",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{gone}");
        assert_eq!(gone["code"], "collab.not_configured");

        let secret = "0123456789abcdef0123456789abcdef";
        call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        ctx.paths.ensure_dirs().unwrap();
        std::fs::write(ctx.paths.archives.join("lib.cba"), b"cba-bytes").unwrap();
        let (status, denied) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            "/api/v1/collab/archives/lib.cba",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert_eq!(denied["code"], "collab.token_invalid");
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let expired = signing::download_token(secret, "lib.cba", now.saturating_sub(5));
        let (status, old) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            &format!(
                "/api/v1/collab/archives/lib.cba?e={}&t={expired}",
                now.saturating_sub(5)
            ),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{old}");
        let other =
            signing::download_token("0123456789abcdef0123456789abcdefXXXX", "lib.cba", now + 100);
        let (status, _) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            &format!("/api/v1/collab/archives/lib.cba?e={}&t={other}", now + 100),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let swapped = signing::download_token(secret, "other.cba", now + 100);
        let (status, _) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            &format!(
                "/api/v1/collab/archives/lib.cba?e={}&t={swapped}",
                now + 100
            ),
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, dot) = call(
            app(ctx.clone(), "10.9.9.9:9"),
            "GET",
            "/api/v1/collab/archives/..cba",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{dot}");
        assert_eq!(dot["code"], "collab.archive_not_found");
        let token = signing::download_token(secret, "lib.cba", now + 100);
        let response = app(ctx, "10.9.9.9:9")
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/api/v1/collab/archives/lib.cba?e={}&t={token}",
                        now + 100
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/octet-stream")
        );
        let bytes = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"cba-bytes");
    }

    #[tokio::test]
    async fn delete_removes_config_and_intent_but_keeps_the_ledger() {
        let _guard = lock_tests();
        relay::stop().await;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (status, missing) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "DELETE",
            "/api/v1/collab/config",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
        let secret = "0123456789abcdef0123456789abcdef";
        call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        state::store(&ctx.paths.state, Intent::Stopped).unwrap();
        std::fs::write(ctx.paths.sqlite.as_path(), b"keep").unwrap();
        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "DELETE",
            "/api/v1/collab/config",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["removed"], true);
        assert!(!ctx.paths.config.exists());
        assert!(!ctx.paths.state.exists());
        assert_eq!(std::fs::read(ctx.paths.sqlite.as_path()).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn doctor_order_and_fake_broker_connack() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let (_, bare) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/doctor",
            "",
        )
        .await;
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
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let _ = read_mqtt_packet(&mut socket).await;
            let _ =
                tokio::io::AsyncWriteExt::write_all(&mut socket, &[0x20, 0x02, 0x00, 0x00]).await;
            let subscribe = read_mqtt_packet(&mut socket).await.unwrap_or_default();
            let pkid = if subscribe.len() >= 2 {
                [subscribe[0], subscribe[1]]
            } else {
                [0, 1]
            };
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
        call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &body,
        )
        .await;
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
            let Ok((mut socket, _)) = bad.accept().await else {
                return;
            };
            let _ = read_mqtt_packet(&mut socket).await;
            let _ =
                tokio::io::AsyncWriteExt::write_all(&mut socket, &[0x20, 0x02, 0x00, 0x04]).await;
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

    async fn read_mqtt_packet(socket: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
        use tokio::io::AsyncReadExt;
        let mut kind = [0u8; 1];
        socket.read_exact(&mut kind).await.ok()?;
        let mut remaining = 0usize;
        let mut shift = 1usize;
        for _ in 0..4 {
            let mut byte = [0u8; 1];
            socket.read_exact(&mut byte).await.ok()?;
            remaining += (byte[0] & 0x7f) as usize * shift;
            if byte[0] & 0x80 == 0 {
                break;
            }
            shift *= 128;
        }
        let mut body = vec![0u8; remaining];
        if remaining > 0 {
            socket.read_exact(&mut body).await.ok()?;
        }
        Some(body)
    }

    struct RelayLog;

    static RELAY_LOG: RelayLog = RelayLog;
    static RELAY_LOG_LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    impl log::Log for RelayLog {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            let target = metadata.target();
            target.contains("relay") || target.contains("dpcsync")
        }

        fn log(&self, record: &log::Record) {
            if self.enabled(record.metadata())
                && let Ok(mut lines) = RELAY_LOG_LINES.lock()
            {
                lines.push(format!("{}", record.args()));
            }
        }

        fn flush(&self) {}
    }

    fn install_relay_log() {
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            let _ = log::set_logger(&RELAY_LOG);
            log::set_max_level(log::LevelFilter::Info);
        });
    }

    #[test]
    fn probe_client_ids_differ_and_stay_short_ascii() {
        let first = probe_client_id();
        let second = probe_client_id();
        assert_ne!(first, second);
        for id in [&first, &second] {
            assert!(id.starts_with("probe-"), "{id}");
            assert!(id.len() < 64, "{id}");
            assert!(
                id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'),
                "{id}"
            );
            assert_eq!(id.matches('-').count(), 3, "{id}");
        }
    }

    #[tokio::test]
    async fn download_failure_does_not_leak_the_url_token() {
        use crate::relay::config::RelayConfig;
        use crate::relay::context::RelayContext;
        use crate::relay::db_index::LocalFileIndex;
        use crate::relay::file_sync::LandOutcome;
        use crate::relay::inbox::InboxItem;

        install_relay_log();
        RELAY_LOG_LINES.lock().unwrap().clear();

        fn assert_no_token(label: &str, text: &str) {
            assert!(!text.contains("SENTINEL_TOKEN"), "{label} 泄漏令牌: {text}");
            assert!(!text.contains("t="), "{label} 残留查询串: {text}");
        }

        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        paths::set_active(ctx.paths.clone());
        let target = dir.path().join("scb7001_0001");
        let token_url =
            "http://127.0.0.1:1/scb7001_0001.cba?e=9999999999&t=SENTINEL_TOKEN".to_string();
        let item = InboxItem {
            msg_id: "m-sentinel".into(),
            location: "site-b".into(),
            file_name: "scb7001_0001".into(),
            dbnum: None,
            url: token_url.clone(),
            declared_hash: None,
            declared_sesno: None,
            msg_timestamp: None,
            target_path: Some(target.display().to_string()),
        };
        let outcomes = inbox::enqueue(vec![item]).await;
        let inbox::EnqueueOutcome::Queued { id, .. } = &outcomes[0] else {
            panic!("{outcomes:?}")
        };
        let row = inbox::list(None, 10)
            .await
            .unwrap()
            .into_iter()
            .find(|row| &row.id == id)
            .expect("刚入队的行");
        let relay_ctx = RelayContext {
            config: Arc::new(RelayConfig::for_test("scb-main", "site-a")),
            paths: ctx.paths.clone(),
            project_roots: Vec::new(),
            files: Arc::new(LocalFileIndex::default()),
        };
        let outcome = file_sync::land_inbox_item(&relay_ctx, &row, 2).await;
        let LandOutcome::Retry { error, .. } = &outcome else {
            panic!("下载应当失败: {outcome:?}")
        };
        assert_no_token("错误文本", error);
        inbox::settle(row, outcome, 12).await;

        let logged = RELAY_LOG_LINES.lock().unwrap().clone();
        let relevant: Vec<&String> = logged
            .iter()
            .filter(|line| {
                line.contains("scb7001_0001")
                    || line.contains("clone_failed")
                    || line.contains("Cloning archive")
                    || line.contains("Failed to read archive")
                    || line.contains("SENTINEL")
            })
            .collect();
        assert!(
            relevant.iter().any(|line| line.contains("scb7001_0001")),
            "应当记下这次失败: {logged:?}"
        );
        for line in &relevant {
            assert_no_token("日志", line);
        }
        assert!(
            logged.iter().all(|line| !line.contains("SENTINEL_TOKEN")),
            "日志缓冲区含令牌: {logged:?}"
        );

        let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
        let last_error: String = conn
            .query_row(
                "SELECT last_error FROM relay_inbox WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap();
        let detail: String = conn
            .query_row(
                "SELECT verify_detail FROM e3d_sync_ledger WHERE file_name = 'scb7001_0001'",
                (),
                |row| row.get(0),
            )
            .unwrap();
        assert_no_token("last_error", &last_error);
        assert_no_token("verify_detail", &detail);
        drop(conn);

        let (status, body) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/inbox",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_no_token("inbox 应答", &body.to_string());

        let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
        conn.execute(
            "UPDATE relay_inbox SET last_error = ?1 WHERE id = ?2",
            (
                "历史: error sending request for url (http://127.0.0.1:1/scb7001_0001.cba?e=9999999999&t=SENTINEL_TOKEN)",
                id,
            ),
        )
        .unwrap();
        drop(conn);
        let (status, poisoned) =
            call(app(ctx, "127.0.0.1:9"), "GET", "/api/v1/collab/inbox", "").await;
        assert_eq!(status, StatusCode::OK, "{poisoned}");
        assert_no_token("历史 last_error", &poisoned.to_string());
    }

    fn header_text(response: &Response, name: &header::HeaderName) -> String {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string()
    }

    async fn archive_request(
        app: Router,
        method: &str,
        uri: &str,
        range: Option<&str>,
    ) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(range) = range {
            builder = builder.header(header::RANGE, range);
        }
        app.oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn archives_supports_head_range_206_and_416() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, saved) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        ctx.paths.ensure_dirs().unwrap();
        let data: Vec<u8> = (0u8..100).collect();
        std::fs::write(ctx.paths.archives.join("lib.cba"), &data).unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = signing::download_token(secret, "lib.cba", now + 100);
        let uri = format!("/api/v1/collab/archives/lib.cba?e={}&t={token}", now + 100);

        let head = archive_request(app(ctx.clone(), "10.1.2.3:9"), "HEAD", &uri, None).await;
        assert_eq!(head.status(), StatusCode::OK);
        assert_eq!(header_text(&head, &header::ACCEPT_RANGES), "bytes");
        assert_eq!(
            header_text(&head, &header::CONTENT_TYPE),
            "application/octet-stream"
        );
        assert_eq!(header_text(&head, &header::CONTENT_LENGTH), "100");
        assert!(to_bytes(head.into_body(), 1024).await.unwrap().is_empty());

        let partial = archive_request(
            app(ctx.clone(), "10.1.2.3:9"),
            "GET",
            &uri,
            Some("bytes=14-40"),
        )
        .await;
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(header_text(&partial, &header::ACCEPT_RANGES), "bytes");
        assert_eq!(
            header_text(&partial, &header::CONTENT_TYPE),
            "application/octet-stream"
        );
        assert_eq!(
            header_text(&partial, &header::CONTENT_RANGE),
            "bytes 14-40/100"
        );
        assert_eq!(header_text(&partial, &header::CONTENT_LENGTH), "27");
        let slice = to_bytes(partial.into_body(), 1024).await.unwrap();
        assert_eq!(slice.as_ref(), &data[14..=40]);
        assert_eq!(slice[0], 14, "偏移 14 不能被文件头的字节冒充");

        let tail = archive_request(
            app(ctx.clone(), "10.1.2.3:9"),
            "GET",
            &uri,
            Some("bytes=10-"),
        )
        .await;
        assert_eq!(tail.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_text(&tail, &header::CONTENT_RANGE),
            "bytes 10-99/100"
        );
        assert_eq!(header_text(&tail, &header::CONTENT_LENGTH), "90");
        assert_eq!(
            to_bytes(tail.into_body(), 1024).await.unwrap().as_ref(),
            &data[10..]
        );

        let suffix = archive_request(
            app(ctx.clone(), "10.1.2.3:9"),
            "GET",
            &uri,
            Some("bytes=-8"),
        )
        .await;
        assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_text(&suffix, &header::CONTENT_RANGE),
            "bytes 92-99/100"
        );
        assert_eq!(header_text(&suffix, &header::CONTENT_LENGTH), "8");
        assert_eq!(
            to_bytes(suffix.into_body(), 1024).await.unwrap().as_ref(),
            &data[92..]
        );

        let head_range = archive_request(
            app(ctx.clone(), "10.1.2.3:9"),
            "HEAD",
            &uri,
            Some("bytes=14-40"),
        )
        .await;
        assert_eq!(head_range.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            header_text(&head_range, &header::CONTENT_RANGE),
            "bytes 14-40/100"
        );
        assert_eq!(header_text(&head_range, &header::CONTENT_LENGTH), "27");
        assert_eq!(header_text(&head_range, &header::ACCEPT_RANGES), "bytes");
        assert!(
            to_bytes(head_range.into_body(), 1024)
                .await
                .unwrap()
                .is_empty()
        );

        let missing = archive_request(
            app(ctx.clone(), "10.1.2.3:9"),
            "GET",
            &uri,
            Some("bytes=1000-1001"),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(header_text(&missing, &header::CONTENT_RANGE), "bytes */100");

        let denied = archive_request(
            app(ctx, "10.1.2.3:9"),
            "HEAD",
            "/api/v1/collab/archives/lib.cba",
            None,
        )
        .await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn archives_http_cba_clone_round_trip() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, saved) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        ctx.paths.ensure_dirs().unwrap();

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
        let archive = ctx.paths.archives.join(archive_name);
        crate::relay::cba::execute_compress(crate::relay::cba::CompressOptions::new(
            &source,
            &archive,
            &ctx.paths.temp,
        ))
        .await
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = router(ctx.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, served).await;
        });
        let probe = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let root = format!("http://127.0.0.1:{port}/api/v1/collab/archives/");
        let mut up = false;
        for _ in 0..50 {
            if probe
                .get(&root)
                .send()
                .await
                .ok()
                .is_some_and(|response| response.status().is_success())
            {
                up = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(up, "archives 端口没有起来");

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = signing::download_token(secret, archive_name, now + 3600);
        let url = format!(
            "http://127.0.0.1:{port}/api/v1/collab/archives/{archive_name}?e={}&t={token}",
            now + 3600
        );

        let plain = dir.path().join("plain");
        let mut bare = crate::relay::cba::CloneOptions::new_remote(&url, &plain).unwrap();
        bare.seed_output = false;
        bare.seed_files.clear();
        if let crate::relay::cba::InputArchive::Remote(input) = &mut bare.input_archive {
            input.retries = 1;
            input.retry_delay = Duration::from_millis(50);
        }
        assert!(
            crate::relay::cba::execute_clone(bare).await.unwrap(),
            "空种子 HTTP 克隆失败"
        );
        assert_eq!(
            std::fs::read(&plain).unwrap(),
            current,
            "空种子还原与原文件不一致"
        );

        let seeded_path = dir.path().join("seeded");
        let mut seeded = crate::relay::cba::CloneOptions::new_remote(&url, &seeded_path).unwrap();
        seeded.seed_output = false;
        seeded.seed_files.push(seed);
        if let crate::relay::cba::InputArchive::Remote(input) = &mut seeded.input_archive {
            input.retries = 1;
            input.retry_delay = Duration::from_millis(50);
        }
        assert!(
            crate::relay::cba::execute_clone(seeded).await.unwrap(),
            "旧版本种子 HTTP 克隆失败"
        );
        assert_eq!(
            std::fs::read(&seeded_path).unwrap(),
            current,
            "旧版本种子还原与原文件不一致"
        );
    }

    #[tokio::test]
    async fn activity_rejects_non_loopback() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let (status, body) = call(
            app(ctx_in(dir.path()), "10.30.230.42:9"),
            "GET",
            "/api/v1/collab/activity",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["code"], "collab.loopback_only");
    }

    #[tokio::test]
    async fn activity_rejects_recent_outside_1_to_50() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        for recent in [0, 51] {
            let (status, body) = call(
                app(ctx.clone(), "127.0.0.1:9"),
                "GET",
                &format!("/api/v1/collab/activity?recent={recent}"),
                "",
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{recent} -> {body}");
            assert_eq!(body["code"], "collab.invalid_param");
            assert_eq!(body["detail"]["param"], "recent");
        }
    }

    #[tokio::test]
    async fn activity_without_sqlite_is_empty() {
        let _guard = lock_tests();
        let _activity = crate::relay::activity::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        assert!(!ctx.paths.sqlite.exists());
        for uri in [
            "/api/v1/collab/activity",
            "/api/v1/collab/activity?recent=1",
            "/api/v1/collab/activity?recent=50",
        ] {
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

    #[tokio::test]
    async fn activity_reports_inflight_published_and_landed() {
        let _guard = lock_tests();
        let _activity = crate::relay::activity::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        ctx.paths.ensure_dirs().unwrap();
        let secret = "SENTINEL_TOKEN_0123456789abcdefEXTRA";
        let (status, saved) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &json!({
                "group_id": "scb-main",
                "project_code": "SCB",
                "location": "ding-scb",
                "location_dbs": [6047047],
                "broker": {
                    "host": "127.0.0.1",
                    "port": 1,
                    "username": "collab-scb-main",
                    "password": "SENTINEL_TOKEN"
                },
                "shared_secret": secret,
                "advertise_base": "http://127.0.0.1:9"
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");

        let now = chrono::Utc::now();
        let stamp = |mins: i64| (now - chrono::Duration::minutes(mins)).to_rfc3339();
        let token_url = "http://10.1.2.3/scb.cba?e=9999999999&t=SENTINEL_TOKEN";
        {
            let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
            conn.execute_batch(crate::relay::ledger::SCHEMA_SQL)
                .unwrap();
            let insert_inbox = |id: &str,
                                file_name: &str,
                                dbnum: Option<i64>,
                                sesno: Option<i64>,
                                state: &str,
                                attempts: i64,
                                last_error: Option<&str>,
                                last_status: Option<&str>,
                                created_at: &str,
                                updated_at: &str| {
                conn.execute(
                "INSERT INTO relay_inbox (
                    id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno,
                    msg_timestamp, target_path, state, attempts, next_retry_at, last_error,
                    last_status, created_at, updated_at
                ) VALUES (?1, 'm', 'yi-scb', ?2, ?3, ?4, NULL, ?5, NULL, NULL, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                rusqlite::params![
                    id,
                    file_name,
                    dbnum,
                    token_url,
                    sesno,
                    state,
                    attempts,
                    "2026-11-24T09:05:00+00:00",
                    last_error,
                    last_status,
                    created_at,
                    updated_at,
                ],
            )
            .unwrap();
            };
            insert_inbox(
                "in-range",
                "scb6047047_0001",
                Some(6_047_047),
                Some(113),
                "done",
                1,
                None,
                Some("ok"),
                &stamp(30),
                &stamp(20),
            );
            insert_inbox(
                "in-retry",
                "scb6047048_0001",
                Some(6_047_048),
                Some(4),
                "pending",
                2,
                Some("clone_failed: http://10.1.2.3/scb.cba?e=9999999999&t=SENTINEL_TOKEN"),
                Some("clone_failed"),
                &stamp(40),
                &stamp(15),
            );
            insert_inbox(
                "in-skip",
                "scb6047049_0001",
                Some(6_047_049),
                Some(8),
                "done",
                1,
                None,
                Some("skipped"),
                &stamp(50),
                &stamp(14),
            );
            insert_inbox(
                "in-dead",
                "scb6047050_0001",
                Some(6_047_050),
                Some(9),
                "dead",
                12,
                Some("disk full"),
                Some("clone_failed"),
                &stamp(60),
                &stamp(13),
            );
            insert_inbox(
                "in-wait",
                "ams7998047_0001",
                None,
                Some(3),
                "done",
                1,
                None,
                Some("ok"),
                &stamp(5),
                &now.to_rfc3339(),
            );
            insert_inbox(
                "in-unknown",
                "zdj1111047_0001",
                None,
                Some(2),
                "done",
                1,
                None,
                Some("ok"),
                "2020-01-01T00:00:00+00:00",
                "2020-01-01T00:00:01+00:00",
            );
            insert_inbox(
                "in-fresh",
                "scb6047051_0001",
                Some(6_047_051),
                Some(1),
                "pending",
                0,
                None,
                None,
                &stamp(3),
                &stamp(3),
            );
            insert_inbox(
                "in-running",
                "scb6047052_0001",
                Some(6_047_052),
                Some(1),
                "running",
                1,
                None,
                None,
                &stamp(2),
                &stamp(1),
            );
            conn.execute(
                "INSERT INTO e3d_sync_ledger (
                id, msg_id, direction, location, file_name, file_hash,
                sesno_from, sesno_to, sesno_seen,
                diff_inserted, diff_deleted, diff_modified, diff_status,
                verify_status, verify_detail, msg_timestamp, created_at
            ) VALUES ('pub-new', 'm', 'outbound', 'ding-scb', 'scb6047047_0001', NULL,
                112, 113, 113, 3, 0, 12, 'ok', 'ok', NULL, NULL, ?1)",
                rusqlite::params![stamp(10)],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO e3d_sync_ledger (
                id, msg_id, direction, location, file_name, verify_status, created_at
            ) VALUES ('pub-old', 'm', 'outbound', 'ding-scb', 'ams7998047_0001', 'ok', ?1)",
                rusqlite::params![stamp(80)],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO e3d_sync_ledger (
                id, msg_id, direction, location, file_name, verify_status, created_at
            ) VALUES ('pub-in', 'm', 'inbound', 'yi-scb', 'inbound_only_9999', 'ok', ?1)",
                rusqlite::params![now.to_rfc3339()],
            )
            .unwrap();
        }
        let cba_name = crate::relay::file_sync::cba_file_name("scb6047047_0001", Some(113));
        std::fs::write(ctx.paths.archives.join(&cba_name), vec![7u8; 42]).unwrap();

        crate::data_interface::task_registry::TaskRegistry::global().insert_queued_batch(
            "t-activity-6047047",
            "SCB",
            6_047_047,
            "DESI",
            100,
            None,
            120,
            None,
        );
        let flying = crate::relay::inbox::InboxRow {
            id: "inflight-1".into(),
            msg_id: "m".into(),
            location: "yi-scb".into(),
            file_name: "scb6047047_0001".into(),
            dbnum: Some(6_047_047),
            url: token_url.into(),
            declared_hash: None,
            declared_sesno: Some(113),
            msg_timestamp: None,
            target_path: None,
            state: crate::relay::inbox::InboxState::Running,
            attempts: 2,
            next_retry_at: stamp(1),
            last_error: None,
            last_status: None,
            created_at: stamp(1),
            updated_at: stamp(1),
        };
        let guard = crate::relay::activity::begin(&flying);
        crate::relay::activity::set_stage(&flying.id, crate::relay::activity::Stage::Download);
        crate::relay::activity::set_bytes(&flying.id, 100, Some(400));
        crate::relay::activity::set_bytes(&flying.id, 40, None);
        crate::relay::activity::set_bytes(&flying.id, 260, None);

        let (status, body) = call(
            app(ctx.clone(), "[::1]:9"),
            "GET",
            "/api/v1/collab/activity",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let rendered = body.to_string();
        assert!(!rendered.contains("SENTINEL_TOKEN"), "{rendered}");
        assert!(!rendered.contains("t="), "{rendered}");
        assert!(!rendered.contains("inbound_only_9999"), "{rendered}");
        assert!(!rendered.contains("in-fresh"), "{rendered}");
        assert!(!rendered.contains("in-running"), "{rendered}");
        assert_eq!(body["location"], "ding-scb");
        assert_eq!(body["queued"], 2);
        chrono::DateTime::parse_from_rfc3339(body["generated_at"].as_str().unwrap()).unwrap();

        let flight = &body["in_flight"];
        assert_eq!(flight["inbox_id"], "inflight-1");
        assert_eq!(flight["from"], "yi-scb");
        assert_eq!(flight["file_name"], "scb6047047_0001");
        assert_eq!(flight["dbnum"], 6_047_047);
        assert_eq!(flight["sesno"], 113);
        assert_eq!(flight["stage"], "download");
        assert_eq!(flight["attempt"], 3);
        assert_eq!(flight["bytes_done"], 260);
        assert_eq!(flight["bytes_total"], 400);
        chrono::DateTime::parse_from_rfc3339(flight["started_at"].as_str().unwrap()).unwrap();

        let published = body["published"].as_array().unwrap();
        assert_eq!(published.len(), 2, "{body}");
        assert_eq!(published[0]["file_name"], "scb6047047_0001");
        assert_eq!(published[0]["dbnum"], 6_047_047);
        assert_eq!(published[0]["sesno_from"], 112);
        assert_eq!(published[0]["sesno_to"], 113);
        assert_eq!(published[0]["cba_bytes"], 42);
        assert_eq!(published[0]["status"], "ok");
        assert_eq!(published[0]["diff"]["inserted"], 3);
        assert_eq!(published[0]["diff"]["deleted"], 0);
        assert_eq!(published[0]["diff"]["modified"], 12);
        assert_eq!(published[1]["file_name"], "ams7998047_0001");
        assert_eq!(published[1]["dbnum"], 7_998_047);
        assert!(published[1]["cba_bytes"].is_null(), "{body}");
        assert!(published[1]["diff"].is_null(), "{body}");

        assert_eq!(body["landed"].as_array().unwrap().len(), 6, "{body}");
        let landed = |id: &str| {
            body["landed"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["inbox_id"] == id)
                .unwrap_or_else(|| panic!("缺少 {id}: {body}"))
        };
        let ranged = landed("in-range");
        assert_eq!(ranged["from"], "yi-scb");
        assert_eq!(ranged["outcome"], "landed");
        assert_eq!(ranged["dbnum"], 6_047_047);
        assert_eq!(ranged["sesno"], 113);
        assert!(ranged["error"].is_null());
        assert!(ranged["next_retry_at"].is_null(), "{ranged}");
        assert_eq!(ranged["increment"]["state"], "queued");
        assert_eq!(ranged["increment"]["task_id"], "t-activity-6047047");

        let retrying = landed("in-retry");
        assert_eq!(retrying["outcome"], "retrying");
        assert_eq!(retrying["next_retry_at"], "2026-11-24T09:05:00+00:00");
        assert_eq!(retrying["error"], "clone_failed: http://10.1.2.3/scb.cba");
        assert!(retrying["increment"].is_null(), "{retrying}");

        let skipped = landed("in-skip");
        assert_eq!(skipped["outcome"], "skipped");
        assert!(skipped["next_retry_at"].is_null());
        assert!(skipped["increment"].is_null(), "{skipped}");

        let dead = landed("in-dead");
        assert_eq!(dead["outcome"], "dead");
        assert_eq!(dead["error"], "disk full");
        assert!(dead["increment"].is_null());

        let waiting = landed("in-wait");
        assert_eq!(waiting["outcome"], "landed");
        assert_eq!(waiting["dbnum"], 7_998_047);
        assert_eq!(waiting["increment"]["state"], "waiting");
        assert!(waiting["increment"]["task_id"].is_null());

        let unknown = landed("in-unknown");
        assert_eq!(unknown["outcome"], "landed");
        assert_eq!(unknown["dbnum"], 1_111_047);
        assert_eq!(unknown["increment"]["state"], "unknown");

        let (status, one) = call(
            app(ctx, "127.0.0.1:9"),
            "GET",
            "/api/v1/collab/activity?recent=1",
            "",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{one}");
        assert_eq!(one["published"].as_array().unwrap().len(), 1);
        assert_eq!(one["published"][0]["file_name"], "scb6047047_0001");
        assert_eq!(one["landed"].as_array().unwrap().len(), 1);
        assert_eq!(one["landed"][0]["inbox_id"], "in-wait");
        drop(guard);
    }

    #[test]
    fn dbnum_reads_the_first_number_and_increment_matching_follows_the_spec() {
        use crate::data_interface::task_registry::{TaskEntry, TaskState};

        assert_eq!(super::dbnum_from_file_name("scb6000_0001"), Some(6000));
        assert_eq!(super::dbnum_from_file_name("ams7998_0001"), Some(7998));
        assert_eq!(super::dbnum_from_file_name("plain"), None);
        assert_eq!(super::increment_label(TaskState::Queued), "queued");
        assert_eq!(super::increment_label(TaskState::Yielded), "queued");
        assert_eq!(super::increment_label(TaskState::Running), "running");
        assert_eq!(super::increment_label(TaskState::Succeeded), "done");
        assert_eq!(super::increment_label(TaskState::Failed), "failed");
        assert_eq!(super::increment_label(TaskState::Partial), "failed");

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
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-24T01:00:00+00:00")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let ranged =
            super::match_increment(6000, Some(113), "2026-11-24T00:00:00+00:00", &tasks, now);
        assert_eq!(ranged["state"], "done");
        assert_eq!(ranged["task_id"], "t-late");
        let fallback =
            super::match_increment(6000, Some(50), "2026-11-23T00:00:00+00:00", &tasks, now);
        assert_eq!(fallback["state"], "failed");
        assert_eq!(fallback["task_id"], "t-early");
        let only_late =
            super::match_increment(6000, Some(50), "2026-11-24T00:04:00+00:00", &tasks, now);
        assert_eq!(only_late["task_id"], "t-late");

        let at_one_minute = chrono::DateTime::parse_from_rfc3339("2026-11-24T00:01:00+00:00")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let waiting =
            super::match_increment(1, Some(1), "2026-11-24T00:00:01+00:00", &[], at_one_minute);
        assert_eq!(waiting["state"], "waiting");
        assert!(waiting["task_id"].is_null());
        let unknown =
            super::match_increment(1, Some(1), "2026-11-24T00:00:00+00:00", &[], at_one_minute);
        assert_eq!(unknown["state"], "unknown");
    }

    // SC-3 真实 HTTP 多块大文件全量克隆：验证下载期间 activity 百分比单调上升且至少出现 3 个不同值
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn activity_http_large_archive_clone_records_at_least_three_monotonic_percentages() {
        let _guard = lock_tests();
        let _activity = crate::relay::activity::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        let secret = "0123456789abcdef0123456789abcdef";
        let (status, saved) = call(
            app(ctx.clone(), "127.0.0.1:9"),
            "PUT",
            "/api/v1/collab/config",
            &sample_body(secret),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        ctx.paths.ensure_dirs().unwrap();

        // 构造 512 KiB 伪随机数据（约 8 个 CDC 分块）并压缩成真实 .cba 归档
        let data = {
            let mut x = 0x047_5c3_u64;
            let mut out = Vec::with_capacity(512 * 1024);
            while out.len() < 512 * 1024 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                out.extend_from_slice(&x.to_le_bytes());
            }
            out.truncate(512 * 1024);
            out
        };
        let source = dir.path().join("scb6000_0001");
        std::fs::write(&source, &data).unwrap();
        let archive_name = "scb6000_0001.s113.cba";
        let archive_path = ctx.paths.archives.join(archive_name);
        crate::relay::cba::execute_compress(crate::relay::cba::CompressOptions::new(
            &source,
            &archive_path,
            &ctx.paths.temp,
        ))
        .await
        .unwrap();

        // 在回环空闲端口启动真实 HTTP 归档下载服务
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = router(ctx.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, served).await;
        });

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = signing::download_token(secret, archive_name, now + 3600);
        let url = format!(
            "http://127.0.0.1:{port}/api/v1/collab/archives/{archive_name}?e={}&t={token}",
            now + 3600
        );

        let flying = crate::relay::inbox::InboxRow {
            id: "sc3-large-http".into(),
            msg_id: "m-sc3".into(),
            location: "yi-scb".into(),
            file_name: "scb6000_0001".into(),
            dbnum: Some(6000),
            url: url.clone(),
            declared_hash: None,
            declared_sesno: Some(113),
            msg_timestamp: None,
            target_path: None,
            state: crate::relay::inbox::InboxState::Running,
            attempts: 0,
            next_retry_at: "2026-11-24T00:00:00+00:00".into(),
            last_error: None,
            last_status: None,
            created_at: "2026-11-24T00:00:00+00:00".into(),
            updated_at: "2026-11-24T00:00:00+00:00".into(),
        };
        let guard = crate::relay::activity::begin(&flying);
        crate::relay::activity::set_stage(&flying.id, crate::relay::activity::Stage::Download);

        let observed_pcts = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        let observed_clone = std::sync::Arc::clone(&observed_pcts);
        let inbox_id = flying.id.clone();
        let out_path = dir.path().join("cloned_scb6000_0001");
        let mut opts = crate::relay::cba::CloneOptions::new_remote(&url, &out_path).unwrap();
        opts.seed_output = false;
        opts.seed_files.clear();
        opts.progress = crate::relay::cba::CloneProgress::with_callback(std::sync::Arc::new(
            move |done, total| {
                crate::relay::activity::set_bytes(&inbox_id, done, total);
                if let Some(cur) = crate::relay::activity::current()
                    && let Some(tot) = cur.bytes_total
                    && tot > 0
                {
                    let pct = (cur.bytes_done * 100) / tot;
                    observed_clone.lock().unwrap().push(pct);
                }
            },
        ));

        assert!(
            crate::relay::cba::execute_clone(opts).await.unwrap(),
            "512 KiB 真实 HTTP 全量克隆应成功"
        );
        assert_eq!(std::fs::read(&out_path).unwrap(), data);

        let pcts = observed_pcts.lock().unwrap().clone();
        let mut prev_pct = 0u64;
        let mut distinct = std::collections::BTreeSet::new();
        for p in &pcts {
            assert!(*p >= prev_pct, "百分比不能回退: {pcts:?}");
            assert!(*p <= 100, "百分比不能超过 100: {pcts:?}");
            prev_pct = *p;
            distinct.insert(*p);
        }
        assert!(
            distinct.len() >= 3,
            "SC-3 要求大文件下载期间百分比至少出现 3 个不同值，实际为: {distinct:?} ({pcts:?})"
        );
        assert_eq!(*pcts.last().unwrap(), 100);
        drop(guard);
    }

    /// #448：解散并换组重建后，旧组成员残留的对端行不得计入对端数、warnings 与 doctor；
    /// 退出协同后 GET /collab/peers 为空，但台账历史保留；同组密钥错时 peers.signature 仍报 fail。
    #[tokio::test]
    async fn regroup_and_delete_config_drop_stale_foreign_peers_while_keeping_ledger() {
        let _guard = lock_tests();
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx_in(dir.path());
        ctx.paths.ensure_dirs().unwrap();
        use_paths(&ctx);
        crate::relay::ledger::ensure_schema_blocking().unwrap();
        crate::relay::conflicts::clear();

        let secret = "0123456789abcdef0123456789abcdef";
        // 1. 先配置旧组 1516，在 relay_peers 写入旧对端、在 relay_ledger 写入一条历史同步记录。
        let old_cfg = json!({
            "group_id": "1516",
            "project_code": "SCB",
            "location": "site-c",
            "location_dbs": [],
            "broker": {"host": "127.0.0.1", "port": 1, "username": "collab-1516", "password": "pw"},
            "shared_secret": secret,
            "advertise_base": "http://10.8.8.12:9",
        })
        .to_string();
        let (st, body) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &old_cfg).await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let old_peer_manifest = json!({
            "version": 2,
            "group_id": "1516",
            "location": "site-a",
            "project_code": "SCB",
            "location_dbs": [1112],
            "file_server_host": "http://10.8.8.10:9/api/v1/collab/archives",
            "relay_version": "0.1",
            "generated_at": "2026-11-29T12:54:30Z",
            "owned": [],
            "held": [],
            "sig": ""
        })
        .to_string();
        {
            let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
            conn.execute(
                "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, 'ok', NULL, '2026-11-29T12:54:30Z')",
                rusqlite::params!["site-a", old_peer_manifest],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO e3d_sync_ledger (id, msg_id, direction, location, file_name, sesno_to, verify_status, created_at)
                 VALUES ('led-old-1', 'hist-old-1', 'inbound', 'site-a', 'ams1112_0001', 5, 'ok', '2026-11-29T12:50:00Z')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO relay_inbox (id, msg_id, location, file_name, dbnum, url, state, attempts, next_retry_at, created_at, updated_at)
                 VALUES ('inb-old-1', 'hist-old-1', 'site-a', 'ams1112_0001', 1112, 'http://10.8.8.10:9/a.cba', 'done', 1, '2026-11-29T12:50:00Z', '2026-11-29T12:50:00Z', '2026-11-29T12:50:00Z')",
                [],
            )
            .unwrap();
        }

        // 2. 调 DELETE /api/v1/collab/config 退出协同：peers.items 必须为空，台账和收件箱历史必须保留。
        let (st, deleted) = call(app(ctx.clone(), "127.0.0.1:9"), "DELETE", "/api/v1/collab/config", "").await;
        assert_eq!(st, StatusCode::OK, "{deleted}");
        assert_eq!(deleted["removed"], true);

        let (st, peers_after_del) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/peers", "").await;
        assert_eq!(st, StatusCode::OK, "{peers_after_del}");
        assert_eq!(peers_after_del["total"], 0, "{peers_after_del}");
        assert!(peers_after_del["items"].as_array().unwrap().is_empty());
        assert!(peers_after_del["warnings"].as_array().unwrap().is_empty());

        let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
        let ledger_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM e3d_sync_ledger WHERE id = 'led-old-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ledger_count, 1, "退出协同不得删除台账历史记录");
        let inbox_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM relay_inbox WHERE id = 'inb-old-1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(inbox_count, 1, "退出协同不得删除收件箱历史记录");
        drop(conn);

        // 3. 切新组 ams-1516（site-c 拥有 1112）；同时模拟升级前磁盘已残留旧组 1516 的 site-a 行 + 新组健康的 site-b 行。
        let new_cfg = json!({
            "group_id": "ams-1516",
            "project_code": "SCB",
            "location": "site-c",
            "location_dbs": [1112],
            "broker": {"host": "127.0.0.1", "port": 1, "username": "collab-ams-1516", "password": "pw"},
            "shared_secret": secret,
            "advertise_base": "http://10.8.8.12:9",
        })
        .to_string();
        let (st, body) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &new_cfg).await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let fresh_ts = chrono::Utc::now().to_rfc3339();
        let new_peer_manifest = json!({
            "version": 2,
            "group_id": "ams-1516",
            "location": "site-b",
            "project_code": "SCB",
            "location_dbs": [],
            "file_server_host": "http://10.8.8.11:9/api/v1/collab/archives",
            "relay_version": "0.1",
            "generated_at": fresh_ts,
            "owned": [],
            "held": [],
            "sig": ""
        })
        .to_string();
        {
            let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
            conn.execute(
                "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, 'ok', NULL, '2026-11-29T12:54:30Z')",
                rusqlite::params!["site-a", old_peer_manifest],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, 'ok', NULL, ?3)",
                rusqlite::params!["site-b", new_peer_manifest, fresh_ts],
            )
            .unwrap();
        }

        let (st, peers_new) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/peers", "").await;
        assert_eq!(st, StatusCode::OK, "{peers_new}");
        assert_eq!(peers_new["total"], 1, "只应计入同组 site-b：{peers_new}");
        assert_eq!(peers_new["items"][0]["location"], "site-b");
        assert!(
            peers_new["warnings"].as_array().unwrap().is_empty(),
            "旧组 site-a 不得触发 dbnums_overlap：{peers_new}"
        );

        let (st, doc) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/doctor", "").await;
        assert_eq!(st, StatusCode::OK, "{doc}");
        let find_check = |doc: &Value, id: &str| {
            doc["checks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["id"] == id)
                .unwrap()["status"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(find_check(&doc, "peers.conflicts"), "ok", "{doc}");
        assert_eq!(find_check(&doc, "peers.signature"), "ok", "{doc}");
        assert_eq!(find_check(&doc, "peers.stale"), "ok", "{doc}");

        // 4. 同组内共享密钥不一致时，peers.signature 仍必须报 fail。
        {
            let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
            conn.execute(
                "UPDATE relay_peers SET outcome = 'rejected', detail = 'rejected: 清单签名校验不通过' WHERE location = 'site-b'",
                [],
            )
            .unwrap();
        }
        let (st, doc_bad_sig) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/doctor", "").await;
        assert_eq!(st, StatusCode::OK, "{doc_bad_sig}");
        assert_eq!(find_check(&doc_bad_sig, "peers.signature"), "fail", "{doc_bad_sig}");

        // 5. 同组轮换 shared_secret（如移出成员后轮换全组密钥 #447）后，清空旧密钥时期的 relay_peers（含被移出的同组成员），保留台账与收件箱。
        let rotated_cfg = json!({
            "group_id": "ams-1516",
            "project_code": "SCB",
            "location": "site-c",
            "location_dbs": [],
            "broker": { "host": "127.0.0.1", "port": 1884, "username": "u", "password": "p" },
            "shared_secret": "b".repeat(64),
            "advertise_base": "http://10.8.8.12:9",
        })
        .to_string();
        let (st, body) = call(app(ctx.clone(), "127.0.0.1:9"), "PUT", "/api/v1/collab/config", &rotated_cfg).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let (st, peers_rotated) = call(app(ctx.clone(), "127.0.0.1:9"), "GET", "/api/v1/collab/peers", "").await;
        assert_eq!(st, StatusCode::OK, "{peers_rotated}");
        assert_eq!(peers_rotated["total"], 0, "轮换密钥后同组旧对端行应清空：{peers_rotated}");
        {
            let conn = rusqlite::Connection::open(&ctx.paths.sqlite).unwrap();
            let ledger_count: i64 = conn
                .query_row("SELECT COUNT(*) FROM e3d_sync_ledger", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ledger_count, 1, "轮换密钥不得清空历史同步台账");
        }
    }
}
