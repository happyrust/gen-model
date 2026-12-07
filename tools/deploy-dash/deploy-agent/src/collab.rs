//! 异地协同的代理侧（规范 046 第 8.3.2、8.3.3 节）。
//!
//! `/v1/collab/*` 转给本机后端的 `/api/v1/collab/*`（只连 127.0.0.1，端口用快照里的）。
//! `/v1/collab/group` 只读写这个站点的 `run/gui/collab.json`，不碰后端，文件里不存密钥。
//! 模拟站点用内存里的一份假实现答同一组路由，走查不依赖真后端。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Value, json};

use crate::config::site_paths;
use crate::http::{Request, Response};
use crate::server::{Shared, Site};
use crate::timefmt;
use crate::{AGENT_VERSION, proto};

const BODY_LIMIT: usize = 64 * 1024;

fn group_lock() -> std::sync::MutexGuard<'static, ()> {
    static G: OnceLock<Mutex<()>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(())).lock().unwrap_or_else(|e| e.into_inner())
}

/// 模拟站点上的协同状态。秘密只记「有没有」，不留值。
#[derive(Clone, Debug)]
pub struct MockState {
    config: Option<Value>,
    password_set: bool,
    secret_set: bool,
    active: bool,
    intent: String,
    activated_at: Option<String>,
    intent_at: Option<String>,
}

impl Default for MockState {
    fn default() -> Self {
        Self { config: None, password_set: false, secret_set: false, active: false, intent: "never".into(), activated_at: None, intent_at: None }
    }
}

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    Some(match segs {
        ["v1", "collab", "status"] | ["v1", "collab", "peers"] | ["v1", "collab", "doctor"] | ["v1", "collab", "inbox"] | ["v1", "collab", "activity"] | ["v1", "collab", "events"] => "GET",
        ["v1", "collab", "config"] => "GET, PUT, DELETE",
        ["v1", "collab", "activate"]
        | ["v1", "collab", "stop"]
        | ["v1", "collab", "test-broker"]
        | ["v1", "collab", "push"]
        | ["v1", "collab", "pull"] => "POST",
        ["v1", "collab", "inbox", _, "retry"] => "POST",
        ["v1", "collab", "group"] => "GET, PUT, DELETE",
        _ => return None,
    })
}

struct Fwd {
    method: &'static str,
    path: String,
    timeout: Duration,
    audit: Option<&'static str>,
    busy: bool,
    pass_query: bool,
}

fn classify(method: &str, segs: &[&str]) -> Option<Fwd> {
    let fwd = |method: &'static str, tail: &str, secs: u64, audit: Option<&'static str>, busy: bool, pass_query: bool| Fwd {
        method,
        path: format!("/api/v1/collab/{tail}"),
        timeout: Duration::from_secs(secs),
        audit,
        busy,
        pass_query,
    };
    Some(match (method, segs) {
        ("GET", ["v1", "collab", "status"]) => fwd("GET", "status", 10, None, false, false),
        ("GET", ["v1", "collab", "config"]) => fwd("GET", "config", 10, None, false, false),
        ("PUT", ["v1", "collab", "config"]) => fwd("PUT", "config", 10, Some("collab.config"), true, false),
        ("DELETE", ["v1", "collab", "config"]) => fwd("DELETE", "config", 30, Some("collab.leave"), true, false),
        ("POST", ["v1", "collab", "activate"]) => fwd("POST", "activate", 120, Some("collab.activate"), true, false),
        ("POST", ["v1", "collab", "stop"]) => fwd("POST", "stop", 30, Some("collab.stop"), true, false),
        ("GET", ["v1", "collab", "peers"]) => fwd("GET", "peers", 10, None, false, false),
        ("GET", ["v1", "collab", "doctor"]) => fwd("GET", "doctor", 30, None, false, false),
        ("POST", ["v1", "collab", "test-broker"]) => fwd("POST", "test-broker", 15, None, false, false),
        ("GET", ["v1", "collab", "inbox"]) => fwd("GET", "inbox", 10, None, false, true),
        ("GET", ["v1", "collab", "activity"]) => fwd("GET", "activity", 10, None, false, true),
        ("GET", ["v1", "collab", "events"]) => fwd("GET", "events", 10, None, false, true),
        ("POST", ["v1", "collab", "push"]) => fwd("POST", "push", 10, Some("collab.push"), false, false),
        ("POST", ["v1", "collab", "pull"]) => fwd("POST", "pull", 30, Some("collab.pull"), false, false),
        ("POST", ["v1", "collab", "inbox", id, "retry"]) if safe_id(id) => {
            fwd("POST", &format!("inbox/{id}/retry"), 10, Some("collab.inbox_retry"), false, false)
        }
        _ => return None,
    })
}

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub(crate) async fn handle(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request, site_label: &str) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let method = req.method.as_str();
    if method == "POST" && matches!(segs.as_slice(), ["v1", "collab", "inbox", _, "retry"]) && !safe_id(segs[3]) {
        return err(400, proto::error_code::BAD_REQUEST, "收件箱编号只许字母、数字、横线和下划线");
    }
    match (method, segs.as_slice()) {
        ("GET", ["v1", "collab", "group"]) => group_get(site, site_label).await,
        ("PUT", ["v1", "collab", "group"]) => group_put(sh, site, req, site_label).await,
        ("DELETE", ["v1", "collab", "group"]) => group_delete(sh, site, req).await,
        _ => {
            if let Some(fwd) = classify(method, &segs) {
                forward(sh, site, req, site_label, fwd).await
            } else {
                match method_allow(&segs) {
                    Some(allow) => err(405, proto::error_code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
                    None => err(404, proto::error_code::NOT_FOUND, "没有这个端点"),
                }
            }
        }
    }
}

async fn forward(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request, site_label: &str, fwd: Fwd) -> Response {
    let body = match body_text(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let parsed = serde_json::from_str::<Value>(&body).ok();
    let check_only = parsed.as_ref().and_then(|v| v.get("check_only")).and_then(|v| v.as_bool()).unwrap_or(false);
    let args = audit_args(fwd.audit, parsed.as_ref(), &fwd.path);
    let skip_audit = fwd.audit == Some("collab.config") && check_only;

    if fwd.busy && let Some(id) = site.active_job_id() {
        return finish(sh, req, fwd.audit, skip_audit, args, busy(id));
    }
    let resp = if site.mock {
        mock_call(site, req, site_label, &fwd, parsed.as_ref())
    } else {
        real_call(site, site_label, &fwd, req, &body).await
    };
    finish(sh, req, fwd.audit, skip_audit, args, resp)
}

fn audit_args(action: Option<&str>, body: Option<&Value>, path: &str) -> Value {
    match action {
        Some("collab.config") => body.map(config_audit).unwrap_or_else(|| json!({})),
        Some("collab.inbox_retry") => json!({ "id": path.rsplit('/').nth(1).unwrap_or("") }),
        _ => json!({}),
    }
}

fn config_audit(body: &Value) -> Value {
    let broker = body.get("broker");
    json!({
        "group_id": body.get("group_id").cloned().unwrap_or(Value::Null),
        "location": body.get("location").cloned().unwrap_or(Value::Null),
        "location_dbs": body.get("location_dbs").cloned().unwrap_or(Value::Null),
        "broker_host": broker.and_then(|b| b.get("host")).cloned().unwrap_or(Value::Null),
        "broker_port": broker.and_then(|b| b.get("port")).cloned().unwrap_or(Value::Null),
        "password_set": text_set(broker.and_then(|b| b.get("password"))),
        "shared_secret_set": text_set(body.get("shared_secret")),
        "check_only": body.get("check_only").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

fn text_set(v: Option<&Value>) -> bool {
    v.and_then(|p| p.as_str()).is_some_and(|s| !s.is_empty())
}

fn finish(sh: &Shared, req: &Request, action: Option<&str>, skip: bool, args: Value, resp: Response) -> Response {
    if let Some(action) = action
        && !skip
    {
        sh.audit(req, action, args, None, None, &result_code(&resp));
    }
    resp
}

fn result_code(resp: &Response) -> String {
    if (200..300).contains(&resp.status) {
        return "ok".into();
    }
    serde_json::from_slice::<Value>(&resp.body).ok().and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string)).unwrap_or_else(|| "internal".into())
}

async fn real_call(site: &Site, site_label: &str, fwd: &Fwd, req: &Request, body: &str) -> Response {
    let port = match backend_port(site) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let path = if fwd.pass_query { format!("{}{}", fwd.path, query_string(req)) } else { fwd.path.clone() };
    let method = fwd.method;
    let timeout = fwd.timeout;
    let call = tokio::time::timeout(timeout, crate::server::send_backend_json(method, port, &path, body, timeout)).await;
    match call {
        Err(_) => err(502, proto::error_code::INTERNAL, "等待后端响应超时"),
        Ok(Err(e)) => err(502, proto::error_code::INTERNAL, e),
        Ok(Ok((status, text))) => map_backend(status, &text, site_label),
    }
}

fn backend_port(site: &Site) -> Result<u16, Response> {
    let Some(stack) = site.stack() else {
        return Err(err(409, proto::error_code::BACKEND_DOWN, "后端未运行"));
    };
    if !stack.backend_ok() {
        return Err(err(409, proto::error_code::BACKEND_DOWN, "后端未运行"));
    }
    stack
        .services
        .iter()
        .find(|s| s.svc == proto::SvcName::Backend)
        .map(|s| s.port)
        .filter(|p| *p > 0)
        .ok_or_else(|| err(409, proto::error_code::BACKEND_DOWN, "后端未运行"))
}

fn map_backend(status: u16, text: &str, site: &str) -> Response {
    let parsed = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok();
    if (200..300).contains(&status) {
        let Some(data) = parsed else {
            return err(502, proto::error_code::INTERNAL, "后端返回的不是 JSON");
        };
        // 老后端或设置向导回落会用 200 `{"mode":"setup"}` 冒充成功。没有协同业务字段时不当成转发成功。
        if setup_mode_fallback(&data) {
            return err(409, "backend_setup_mode", "后端处于设置模式，协同服务未就绪");
        }
        return envelope(site, &data);
    }
    let code = parsed.as_ref().and_then(|v| v.get("code")).and_then(|c| c.as_str()).unwrap_or("");
    let message = parsed.as_ref().and_then(|v| v.get("message")).and_then(|c| c.as_str()).unwrap_or("");
    let detail = parsed.as_ref().and_then(|v| v.get("detail"));
    if status == 404 && !code.starts_with("collab.") {
        return err(501, proto::error_code::COLLAB_UNSUPPORTED, "后端版本不支持异地协同");
    }
    if status >= 500 {
        let msg = if message.is_empty() { format!("后端返回 HTTP {status}") } else { clip(message, 300) };
        return err(502, proto::error_code::INTERNAL, msg);
    }
    let code = if code.is_empty() { proto::error_code::BAD_REQUEST } else { code };
    let message = if message.is_empty() { format!("后端返回 HTTP {status}") } else { message.to_string() };
    err(status, code, with_detail(&message, detail))
}

pub fn with_detail(message: &str, detail: Option<&Value>) -> String {
    let Some(detail) = detail.filter(|d| !d.is_null()) else {
        return message.to_string();
    };
    let extra = if let Some(field) = detail.get("field").and_then(|v| v.as_str()) {
        let reason = detail.get("reason").and_then(|v| v.as_str()).unwrap_or("");
        format!("（字段 {field}：{reason}）")
    } else if let Some(param) = detail.get("param").and_then(|v| v.as_str()) {
        format!("（参数 {param}）")
    } else {
        format!("（{detail}）")
    };
    format!("{message}{extra}")
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 顶层是设置模式、且没有协同应答字段。`{"mode":"setup","http":...}` 是健康检查回落，不是协同结果。
fn setup_mode_fallback(data: &Value) -> bool {
    let Some(obj) = data.as_object() else { return false };
    if obj.get("mode").and_then(Value::as_str) != Some("setup") {
        return false;
    }
    const BUSINESS: &[&str] = &[
        "configured", "active", "intent", "group_id", "location", "location_dbs", "project_code", "publisher", "subscriber", "watch", "subscription", "manifest", "inbox", "resume", "conflicts", "checks", "summary", "saved", "config", "removed", "was_active", "pending_activation", "reachable", "items", "counts", "requested", "queued", "peers", "activated_at", "auth", "connack", "subscribe_ok", "backend_version", "in_flight", "published", "landed", "events", "oldest_id",
    ];
    !obj.keys().any(|k| BUSINESS.contains(&k.as_str()))
}

fn archives_url(advertise: &str) -> String {
    format!("{}/api/v1/collab/archives", advertise.trim_end_matches('/'))
}

fn query_string(req: &Request) -> String {
    if req.query.is_empty() {
        return String::new();
    }
    let mut s = String::from("?");
    for (i, (k, v)) in req.query.iter().enumerate() {
        if i > 0 {
            s.push('&');
        }
        s.push_str(&encode_component(k));
        s.push('=');
        s.push_str(&encode_component(v));
    }
    s
}

fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn body_text(req: &Request) -> Result<String, Response> {
    if req.body.len() > BODY_LIMIT {
        return Err(err(400, proto::error_code::BAD_REQUEST, "请求体不能超过 64 KiB"));
    }
    String::from_utf8(req.body.clone()).map_err(|_| err(400, proto::error_code::BAD_REQUEST, "请求体不是 UTF-8"))
}

// ───────────────────────── 组定义 ─────────────────────────

async fn group_get(site: &Site, site_label: &str) -> Response {
    let path = site_paths::collab_json(site.root());
    let loaded = tokio::task::spawn_blocking(move || read_group(&path)).await;
    match loaded {
        Ok(Ok(ReadGroup::Missing)) => group_body(site_label, Value::Null, None),
        Ok(Ok(ReadGroup::Parsed(g))) => group_body(site_label, serde_json::to_value(&g).unwrap_or(Value::Null), None),
        Ok(Ok(ReadGroup::Broken(msg))) => group_body(site_label, Value::Null, Some(msg)),
        Ok(Err(msg)) => err(500, proto::error_code::INTERNAL, msg),
        Err(e) => err(500, proto::error_code::INTERNAL, format!("读组定义异常：{e}")),
    }
}

async fn group_put(sh: &Arc<Shared>, site: &Site, req: &Request, site_label: &str) -> Response {
    let text = match body_text(req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let raw = match serde_json::from_str::<Value>(&text) {
        Ok(v) => v,
        Err(e) => {
            sh.audit(req, "collab.group", json!({}), None, None, "bad_request");
            return err(400, proto::error_code::BAD_REQUEST, format!("请求体认不出来：{e}"));
        }
    };
    if has_secret_key(&raw) {
        sh.audit(req, "collab.group", json!({}), None, None, "bad_request");
        return err(400, proto::error_code::BAD_REQUEST, "组定义不能带 password、shared_secret、token");
    }
    let put: proto::PutGroupRequest = match serde_json::from_value(raw) {
        Ok(v) => v,
        Err(e) => {
            sh.audit(req, "collab.group", json!({}), None, None, "bad_request");
            return err(400, proto::error_code::BAD_REQUEST, format!("组定义认不出来：{e}"));
        }
    };
    if let Err(msg) = validate_group(&put.group) {
        sh.audit(req, "collab.group", json!({ "group_id": put.group.group_id, "rev": put.group.rev }), None, None, "bad_request");
        return err(400, proto::error_code::BAD_REQUEST, msg);
    }
    let path = site_paths::collab_json(site.root());
    let expect = put.expect_rev;
    let group = put.group.clone();
    let saved = tokio::task::spawn_blocking(move || write_group(&path, &group, expect)).await;
    match saved {
        Ok(Ok(stored)) => {
            sh.audit(
                req,
                "collab.group",
                json!({ "group_id": stored.group_id, "rev": stored.rev, "members": stored.members.len() }),
                None,
                None,
                "ok",
            );
            group_body(site_label, serde_json::to_value(&stored).unwrap_or(Value::Null), None)
        }
        Ok(Err(WriteErr::Conflict { message, .. })) => {
            sh.audit(req, "collab.group", json!({ "group_id": put.group.group_id, "rev": put.group.rev, "expect_rev": put.expect_rev }), None, None, "rejected");
            err(409, proto::error_code::REJECTED, message)
        }
        Ok(Err(WriteErr::ErrWrite(msg))) => err(500, proto::error_code::INTERNAL, msg),
        Err(e) => err(500, proto::error_code::INTERNAL, format!("写组定义异常：{e}")),
    }
}

#[derive(Debug)]
enum WriteErr {
    Conflict {
        #[allow(dead_code)]
        rev: Option<u64>,
        message: String,
    },
    ErrWrite(String),
}

async fn group_delete(sh: &Arc<Shared>, site: &Site, req: &Request) -> Response {
    let path = site_paths::collab_json(site.root());
    let removed = tokio::task::spawn_blocking(move || {
        let _g = group_lock();
        if !path.exists() {
            return Ok(false);
        }
        std::fs::remove_file(&path).map(|()| true).map_err(|e| format!("删不掉 {}：{e}", path.display()))
    })
    .await;
    match removed {
        Ok(Ok(removed)) => {
            sh.audit(req, "collab.group_delete", json!({ "removed": removed }), None, None, "ok");
            json_status(200, &json!({ "removed": removed }))
        }
        Ok(Err(msg)) => {
            sh.audit(req, "collab.group_delete", json!({}), None, None, "internal");
            err(500, proto::error_code::INTERNAL, msg)
        }
        Err(e) => err(500, proto::error_code::INTERNAL, format!("删组定义异常：{e}")),
    }
}

enum ReadGroup {
    Missing,
    Parsed(proto::CollabGroup),
    Broken(String),
}

fn read_group(path: &Path) -> Result<ReadGroup, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ReadGroup::Missing),
        Err(e) => return Err(format!("读不了 {}：{e}", path.display())),
    };
    match serde_json::from_str::<proto::CollabGroup>(text.trim_start_matches('\u{feff}')) {
        Ok(g) => Ok(ReadGroup::Parsed(g)),
        Err(e) => Ok(ReadGroup::Broken(format!("组定义读不懂：{e}"))),
    }
}

fn write_group(path: &Path, group: &proto::CollabGroup, expect_rev: Option<u64>) -> Result<proto::CollabGroup, WriteErr> {
    let _g = group_lock();
    if let Some(expect) = expect_rev {
        match read_group(path) {
            Ok(ReadGroup::Parsed(old)) if old.rev != expect => {
                return Err(WriteErr::Conflict { rev: Some(old.rev), message: format!("组定义刚被别人改过（现有 rev 是 {}），重新读再提交", old.rev) });
            }
            Ok(ReadGroup::Missing) => {
                return Err(WriteErr::Conflict { rev: None, message: format!("组定义刚被别人改过（现有没有组定义，请求里的 expect_rev 是 {expect}），重新读再提交") });
            }
            Ok(ReadGroup::Broken(_)) => {
                return Err(WriteErr::Conflict { rev: None, message: "现有组定义读不懂，没法核对版本".into() });
            }
            Ok(ReadGroup::Parsed(_)) => {}
            Err(msg) => return Err(WriteErr::ErrWrite(msg)),
        }
    }
    let text = serde_json::to_string_pretty(group).map_err(|e| WriteErr::ErrWrite(format!("生成不了组定义：{e}")))?;
    write_atomic(path, text.as_bytes()).map_err(WriteErr::ErrWrite)?;
    Ok(group.clone())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建不了目录 {}：{e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("写不进 {}：{e}", path.display())
    })
}

fn group_body(site: &str, group: Value, parse_error: Option<String>) -> Response {
    let mut body = json!({ "schema": proto::SCHEMA, "agent_version": AGENT_VERSION, "site": site, "group": group });
    if let Some(msg) = parse_error {
        body["parse_error"] = Value::String(msg);
    }
    json_status(200, &body)
}

pub fn has_secret_key(v: &Value) -> bool {
    match v {
        Value::Object(map) => map.iter().any(|(k, child)| matches!(k.as_str(), "password" | "shared_secret" | "token") || has_secret_key(child)),
        Value::Array(items) => items.iter().any(has_secret_key),
        _ => false,
    }
}

pub fn validate_group(group: &proto::CollabGroup) -> Result<(), String> {
    if group.schema != 1 {
        return Err("schema 只认 1".into());
    }
    if !proto::is_ident(&group.group_id) {
        return Err("group_id 只能是字母或数字开头，后面可加字母、数字、_、-，最长 32 个字符".into());
    }
    if group.project_code.trim().is_empty() {
        return Err("工程代号不能空".into());
    }
    if group.broker.host.trim().is_empty() || group.broker.host.contains("://") || group.broker.host.chars().any(|c| c.is_whitespace() || c == '/') {
        return Err("broker.host 要是主机名或 IP，不能带 ://、斜杠或空白".into());
    }
    if group.broker.port == 0 {
        return Err("broker.port 要在 1–65535".into());
    }
    if group.broker.username.trim().is_empty() {
        return Err("broker.username 不能空".into());
    }
    if group.members.is_empty() {
        return Err("至少要有一个成员".into());
    }
    let mut seen_loc: Vec<&str> = Vec::new();
    let mut seen_db: HashMap<u32, &str> = HashMap::new();
    for m in &group.members {
        if !proto::is_ident(&m.location) {
            return Err(format!("location「{}」只能是字母或数字开头，后面可加字母、数字、_、-，最长 32 个字符", m.location));
        }
        if seen_loc.iter().any(|l| l.eq_ignore_ascii_case(&m.location)) {
            return Err(format!("location「{}」重复了（不分大小写）", m.location));
        }
        seen_loc.push(&m.location);
        let mut local = Vec::new();
        for db in &m.location_dbs {
            if *db == 0 || *db > 2_147_483_647 {
                return Err(format!("库号 {db} 要在 1–2147483647"));
            }
            if local.contains(db) {
                return Err(format!("成员 {} 的库号 {db} 重复了", m.location));
            }
            local.push(*db);
            if let Some(other) = seen_db.insert(*db, &m.location) {
                return Err(format!("库号 {db} 同时分给了 {other} 和 {}", m.location));
            }
        }
    }
    Ok(())
}

// ───────────────────────── 模拟后端 ─────────────────────────

fn mock_call(site: &Site, req: &Request, site_label: &str, fwd: &Fwd, body: Option<&Value>) -> Response {
    let scene = req.query("mock").unwrap_or("");
    let tail = fwd.path.trim_start_matches("/api/v1/collab/");
    let mut st = site.collab_mock.lock().unwrap_or_else(|e| e.into_inner());
    let result = match (fwd.method, tail) {
        ("GET", "status") => Ok(mock_status(&st, scene)),
        ("GET", "config") => Ok(mock_config(site, &st)),
        ("PUT", "config") => mock_put_config(site, &mut st, body),
        ("DELETE", "config") => mock_delete_config(&mut st),
        ("POST", "activate") => mock_activate(&mut st),
        ("POST", "stop") => Ok(mock_stop(&mut st)),
        ("GET", "peers") => Ok(mock_peers(site, &st, scene)),
        ("GET", "doctor") => Ok(mock_doctor(&st, scene)),
        ("POST", "test-broker") => mock_test_broker(&st, body),
        ("GET", "inbox") => Ok(mock_inbox()),
        ("GET", "events") => Ok(json!({ "events": [], "oldest_id": null, "limit": 100 })),
        ("GET", "activity") => Ok(mock_activity_for(site, &st, unix_now(), activity_recent(req))),
        ("POST", "push") => mock_push_pull(&st, true),
        ("POST", "pull") => mock_push_pull(&st, false),
        ("POST", _) if tail.starts_with("inbox/") => Err(err(404, "collab.inbox_not_found", "收件箱里没有这一行")),
        _ => Err(err(404, proto::error_code::NOT_FOUND, "没有这个端点")),
    };
    drop(st);
    match result {
        Ok(data) => envelope(site_label, &data),
        Err(r) => r,
    }
}

fn mock_status(st: &MockState, scene: &str) -> Value {
    let cfg = st.config.as_ref();
    let connected = st.active && scene != "disconnected";
    let conn = |name_ok: bool| {
        if !st.active {
            return Value::Null;
        }
        if name_ok {
            json!({ "state": "connected", "state_changed_at": st.activated_at, "last_error": null, "last_error_at": null })
        } else {
            json!({ "state": "disconnected", "state_changed_at": st.intent_at, "last_error": "连不上 broker", "last_error_at": st.intent_at })
        }
    };
    let conflicts = if scene == "conflict" { json!([{ "kind": "duplicate_location", "location": "peer-b" }]) } else { json!([]) };
    json!({
        "configured": cfg.is_some(),
        "active": st.active,
        "intent": st.intent,
        "intent_changed_at": st.intent_at,
        "group_id": cfg.and_then(|c| c.get("group_id")).cloned().unwrap_or(Value::Null),
        "location": cfg.and_then(|c| c.get("location")).cloned().unwrap_or(Value::Null),
        "project_code": cfg.and_then(|c| c.get("project_code")).cloned().unwrap_or(Value::Null),
        "location_dbs": cfg.and_then(|c| c.get("location_dbs")).cloned().unwrap_or(Value::Null),
        "activated_at": st.activated_at,
        "publisher": conn(connected),
        "subscriber": conn(connected),
        "watch": if st.active { json!({ "running": true, "last_round_at": st.activated_at, "interval_secs": 30 }) } else { Value::Null },
        "subscription": if st.active { json!({ "running": true, "last_message_at": st.activated_at }) } else { Value::Null },
        "manifest": if st.active { json!({ "last_published_at": st.activated_at, "last_error": null, "owned_count": 0 }) } else { Value::Null },
        "inbox": { "pending": 0, "running": 0, "retrying": 0, "dead": 0, "done": 0 },
        "resume": { "state": "idle", "attempts": 0, "reason": null, "last_error": null, "updated_at": null },
        "conflicts": conflicts,
        "backend_version": AGENT_VERSION,
    })
}

fn mock_config(site: &Site, st: &MockState) -> Value {
    let (code, name) = project_pair(site);
    json!({
        "configured": st.config.is_some(),
        "config_path": site_paths::collab_json(site.root()).display().to_string(),
        "backend_project_code": code,
        "backend_project_name": name,
        "config": st.config,
    })
}

fn mock_put_config(site: &Site, st: &mut MockState, body: Option<&Value>) -> Result<Value, Response> {
    let body = body.ok_or_else(|| err(400, "collab.invalid_config", "请求体认不出来（字段 body：不是 JSON）"))?;
    let group_id = required_str(body, "group_id")?;
    if !proto::is_ident(&group_id) {
        return Err(invalid("group_id", "只能是字母或数字开头，后面可加字母、数字、_、-，最长 32 个字符"));
    }
    let project_code = required_str(body, "project_code")?;
    let (backend_code, _) = project_pair(site);
    if !backend_code.is_empty() && !backend_code.eq_ignore_ascii_case(&project_code) {
        return Err(err(409, "collab.project_mismatch", "工程代号和本站点不一致"));
    }
    let location = required_str(body, "location")?;
    if !proto::is_ident(&location) {
        return Err(invalid("location", "只能是字母或数字开头，后面可加字母、数字、_、-，最长 32 个字符"));
    }
    let broker = body.get("broker").ok_or_else(|| invalid("broker", "要给 broker"))?;
    let host = required_str(broker, "host")?;
    if host.contains("://") || host.chars().any(|c| c.is_whitespace() || c == '/') {
        return Err(invalid("broker.host", "要是主机名或 IP，不能带 ://、斜杠或空白"));
    }
    let username = required_str(broker, "username")?;
    let port = broker.get("port").and_then(|v| v.as_u64()).unwrap_or(1883);
    if !(1..=65535).contains(&port) {
        return Err(invalid("broker.port", "要在 1–65535"));
    }
    let advertise = required_str(body, "advertise_base")?;
    if !(advertise.starts_with("http://") || advertise.starts_with("https://")) {
        return Err(invalid("advertise_base", "要以 http:// 或 https:// 开头"));
    }
    let dbs = body.get("location_dbs").cloned().unwrap_or_else(|| json!([]));
    let db_list = dbs.as_array().ok_or_else(|| invalid("location_dbs", "要是整数数组"))?;
    let mut seen = Vec::new();
    for db in db_list {
        let n = db.as_u64().ok_or_else(|| invalid("location_dbs", "每一项要是整数"))?;
        if n == 0 || n > 2_147_483_647 {
            return Err(invalid("location_dbs", "每一项要在 1–2147483647"));
        }
        if seen.contains(&n) {
            return Err(invalid("location_dbs", "有重复的库号"));
        }
        seen.push(n);
    }
    apply_secret(&mut st.password_set, broker.get("password"), "broker.password")?;
    apply_secret_len(&mut st.secret_set, body.get("shared_secret"), "shared_secret", 32)?;
    let check_only = body.get("check_only").and_then(|v| v.as_bool()).unwrap_or(false);
    let public = json!({
        "group_id": group_id,
        "project_code": project_code,
        "location": location,
        "location_dbs": dbs,
        "broker": { "host": host, "port": port, "username": username, "password_set": st.password_set },
        "shared_secret_set": st.secret_set,
        "advertise_base": advertise,
        "archives_url": archives_url(&advertise),
        "manifest_interval_secs": body.get("manifest_interval_secs").and_then(|v| v.as_u64()).unwrap_or(300),
        "detect_interval_secs": body.get("detect_interval_secs").and_then(|v| v.as_u64()).unwrap_or(30),
        "require_signature": body.get("require_signature").and_then(|v| v.as_bool()).unwrap_or(true),
        "readonly_copies": body.get("readonly_copies").and_then(|v| v.as_bool()).unwrap_or(true),
        "backup_keep": body.get("backup_keep").and_then(|v| v.as_u64()).unwrap_or(2),
        "inbox_max_attempts": body.get("inbox_max_attempts").and_then(|v| v.as_u64()).unwrap_or(12),
        "updated_at": timefmt::now_iso(),
    });
    let saved = !check_only;
    if saved {
        st.config = Some(public.clone());
    } else if st.config.is_none() {
        // 只校验、不落盘：不能把「这次带了秘密」留在内存里，否则下一次不带也会被当成已经有了。
        st.password_set = false;
        st.secret_set = false;
    }
    let shown = if saved { st.config.clone().unwrap_or(public) } else { public };
    Ok(json!({
        "saved": saved,
        "active": st.active,
        "pending_activation": saved && st.active,
        "config": shown,
    }))
}

fn apply_secret(slot: &mut bool, value: Option<&Value>, field: &str) -> Result<(), Response> {
    match value {
        None | Some(Value::Null) => {
            if !*slot {
                return Err(err(400, "collab.secret_required", format!("{field} 第一次要给")));
            }
            Ok(())
        }
        Some(Value::String(s)) if s.is_empty() => Err(err(400, "collab.secret_required", format!("{field} 不能是空串"))),
        Some(Value::String(_)) => {
            *slot = true;
            Ok(())
        }
        Some(_) => Err(invalid(field, "要是字符串")),
    }
}

fn apply_secret_len(slot: &mut bool, value: Option<&Value>, field: &str, min: usize) -> Result<(), Response> {
    match value {
        None | Some(Value::Null) => {
            if !*slot {
                return Err(err(400, "collab.secret_required", format!("{field} 第一次要给")));
            }
            Ok(())
        }
        Some(Value::String(s)) if s.is_empty() => Err(err(400, "collab.secret_required", format!("{field} 不能是空串"))),
        Some(Value::String(s)) if s.chars().count() < min => Err(invalid(field, &format!("至少 {min} 个字符"))),
        Some(Value::String(_)) => {
            *slot = true;
            Ok(())
        }
        Some(_) => Err(invalid(field, "要是字符串")),
    }
}

fn required_str(v: &Value, key: &str) -> Result<String, Response> {
    match v.get(key).and_then(|x| x.as_str()) {
        Some(s) if !s.trim().is_empty() => Ok(s.to_string()),
        _ => Err(invalid(key, "不能空")),
    }
}

fn invalid(field: &str, reason: &str) -> Response {
    err(400, "collab.invalid_config", format!("配置不合法（字段 {field}：{reason}）"))
}

fn mock_delete_config(st: &mut MockState) -> Result<Value, Response> {
    if st.config.is_none() {
        return Err(err(404, "collab.not_configured", "还没有协同配置"));
    }
    let was = st.active;
    *st = MockState::default();
    Ok(json!({ "removed": true, "was_active": was }))
}

fn mock_activate(st: &mut MockState) -> Result<Value, Response> {
    if st.config.is_none() {
        return Err(err(404, "collab.not_configured", "还没有协同配置"));
    }
    let reused = st.active;
    let now = timefmt::now_iso();
    st.active = true;
    st.intent = "active".into();
    st.intent_at = Some(now.clone());
    if st.activated_at.is_none() {
        st.activated_at = Some(now.clone());
    }
    let status = mock_status(st, "");
    Ok(json!({ "active": true, "activated_at": st.activated_at, "reused_subscriber": reused, "status": status }))
}

fn mock_stop(st: &mut MockState) -> Value {
    let now = timefmt::now_iso();
    st.active = false;
    if st.intent != "never" || st.config.is_some() {
        st.intent = "stopped".into();
        st.intent_at = Some(now.clone());
    }
    json!({ "active": false, "stopped_at": now })
}

fn mock_peers(site: &Site, st: &MockState, scene: &str) -> Value {
    let own_loc = st.config.as_ref().and_then(|c| c.get("location")).and_then(|v| v.as_str()).unwrap_or("");
    let own_dbs = st.config.as_ref().and_then(|c| c.get("location_dbs")).cloned().unwrap_or_else(|| json!([]));
    let mut items = Vec::new();
    if let Ok(ReadGroup::Parsed(g)) = read_group(&site_paths::collab_json(site.root())) {
        for m in g.members {
            if m.location.eq_ignore_ascii_case(own_loc) {
                continue;
            }
            items.push(json!({
                "location": m.location,
                "project_code": g.project_code,
                "group_id": g.group_id,
                "location_dbs": m.location_dbs,
                "outcome": "ok",
                "detail": null,
                "stale": false,
                "age_secs": 1,
                "behind_count": 0,
                "lag": [],
            }));
        }
    }
    if scene == "peer" && items.is_empty() {
        items.push(json!({
            "location": "peer-b", "project_code": "", "group_id": "", "location_dbs": [],
            "outcome": "ok", "detail": null, "stale": false, "age_secs": 1, "behind_count": 0, "lag": [],
        }));
    }
    let warnings = if scene == "conflict" { json!([{ "kind": "duplicate_location", "location": "peer-b" }]) } else { json!([]) };
    let total = items.len();
    json!({
        "own": { "location": own_loc, "location_dbs": own_dbs },
        "relay_active": st.active,
        "items": items,
        "total": total,
        "warnings": warnings,
        "generated_at": timefmt::now_iso(),
    })
}

fn mock_doctor(st: &MockState, scene: &str) -> Value {
    let ids = [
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
    let configured = st.config.is_some();
    let checks: Vec<Value> = ids
        .iter()
        .map(|id| {
            let (status, message) = doctor_one(*id, configured, st.active, &st.intent, scene);
            json!({ "id": id, "status": status, "message": message, "fix": Value::Null })
        })
        .collect();
    let mut summary = json!({ "ok": 0, "warn": 0, "fail": 0, "skip": 0 });
    for c in &checks {
        if let Some(s) = c.get("status").and_then(|v| v.as_str())
            && let Some(n) = summary.get_mut(s).and_then(|v| v.as_u64())
        {
            summary[s] = json!(n + 1);
        }
    }
    json!({ "checks": checks, "summary": summary, "latency_ms": 1 })
}

fn doctor_one(id: &str, configured: bool, active: bool, intent: &str, scene: &str) -> (&'static str, &'static str) {
    if id == "config.file" && !configured {
        return ("fail", "还没有协同配置");
    }
    if !configured && id != "config.file" {
        return ("skip", "还没配置");
    }
    match (id, scene) {
        ("broker.connect", "disconnected") => ("fail", "连不上 broker"),
        ("peers.conflicts", "conflict") => ("fail", "有成员 location 重名"),
        ("mqtt.publisher" | "mqtt.subscriber", _) if !active => ("skip", "没在跑"),
        ("mqtt.publisher" | "mqtt.subscriber", "disconnected") => ("fail", "没连上"),
        ("relay.active", _) if intent == "never" => ("skip", "还没激活过"),
        ("relay.active", _) if intent == "stopped" => ("warn", "已停止"),
        ("relay.active", _) if intent == "active" && !active => ("fail", "意图是激活但没在跑"),
        ("config.location_dbs", _) => ("ok", "已分配自有库"),
        _ => ("ok", "正常"),
    }
}

fn mock_test_broker(st: &MockState, body: Option<&Value>) -> Result<Value, Response> {
    let host = body.and_then(|b| b.get("host")).and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(str::to_string).or_else(|| {
        st.config.as_ref().and_then(|c| c.get("broker")).and_then(|b| b.get("host")).and_then(|v| v.as_str()).map(str::to_string)
    });
    let Some(host) = host else {
        return Err(err(400, "collab.invalid_param", "没有 broker 主机（参数 host）"));
    };
    if host.contains("://") || host.chars().any(|c| c.is_whitespace()) {
        return Err(err(400, "collab.invalid_param", "host 不合法（参数 host）"));
    }
    Ok(json!({ "reachable": true, "auth": "password", "connack": 0, "subscribe_ok": true, "message": "已连接", "latency_ms": 1 }))
}

fn mock_inbox() -> Value {
    json!({
        "items": [],
        "counts": { "pending": 0, "running": 0, "retrying": 0, "dead": 0, "done": 0 },
        "limit": 100,
    })
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn activity_recent(req: &Request) -> usize {
    req.query("recent").and_then(|s| s.parse().ok()).map(|n: usize| n.clamp(1, 50)).unwrap_or(20)
}

fn iso_unix(secs: u64) -> String {
    timefmt::iso(UNIX_EPOCH + Duration::from_secs(secs))
}

fn mock_activity_for(site: &Site, st: &MockState, unix_secs: u64, recent: usize) -> Value {
    let mut val = mock_activity(unix_secs, recent);
    let Some(own_loc) = st.config.as_ref().and_then(|c| c.get("location")).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return val;
    };
    val["location"] = json!(own_loc);
    if let Ok(ReadGroup::Parsed(g)) = read_group(&site_paths::collab_json(site.root()))
        && let Some(peer) = g.members.iter().find(|m| !m.location.eq_ignore_ascii_case(own_loc))
    {
        let peer_loc = peer.location.clone();
        let peer_db = peer.location_dbs.first().copied().unwrap_or(6000);
        if let Some(flight) = val.get_mut("in_flight").and_then(|v| v.as_object_mut()) {
            flight.insert("from".into(), json!(peer_loc));
            flight.insert("dbnum".into(), json!(peer_db));
            flight.insert("file_name".into(), json!(format!("db{peer_db}_0001")));
        }
        if let Some(landed) = val.get_mut("landed").and_then(|v| v.as_array_mut()) {
            for item in landed {
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("from".into(), json!(peer_loc));
                    obj.insert("dbnum".into(), json!(peer_db));
                    obj.insert("file_name".into(), json!(format!("db{peer_db}_0001")));
                }
            }
        }
    }
    val
}

/// 模拟实况。12 秒一圈、每 2 秒一拍：`judge` → `download` 25% → 62% → 95% → `verify` → `swap`。
/// 上一笔落盘的 `increment.state` 在同一圈里走 `queued`（0–4 秒）、`running`（4–8 秒）、`done`（8–12 秒）；
/// 圈一结束，刚换完的那一笔出现在 `landed` 顶部，增量从 `queued` 再走一遍。
fn mock_activity(unix_secs: u64, recent: usize) -> Value {
    let recent = recent.clamp(1, 50);
    let cycle = unix_secs / 12;
    let phase = ((unix_secs % 12) / 2) as usize;
    let total = 4_200_000u64;
    let sesno = 113 + cycle;
    let (stage, done, bytes_total): (&str, u64, Value) = match phase {
        0 => ("judge", 0, Value::Null),
        1 => ("download", total * 25 / 100, json!(total)),
        2 => ("download", total * 62 / 100, json!(total)),
        3 => ("download", total * 95 / 100, json!(total)),
        4 => ("verify", total, json!(total)),
        _ => ("swap", total, json!(total)),
    };
    let inc = match (unix_secs % 12) / 4 {
        0 => "queued",
        1 => "running",
        _ => "done",
    };
    let cycle_start = cycle * 12;
    let prev = sesno - 1;
    let mut published = vec![
        json!({
            "at": iso_unix(cycle_start),
            "file_name": "scb6000_0001",
            "dbnum": 6000,
            "sesno_from": prev.saturating_sub(1),
            "sesno_to": prev,
            "cba_bytes": total,
            "diff": { "inserted": 3, "deleted": 0, "modified": 12 },
            "status": "ok"
        }),
        json!({
            "at": iso_unix(cycle_start.saturating_sub(48)),
            "file_name": "scb7999_0004",
            "dbnum": 7999,
            "sesno_from": 20,
            "sesno_to": 21,
            "cba_bytes": 1_800_000,
            "diff": { "inserted": 1, "deleted": 2, "modified": 4 },
            "status": "ok"
        }),
    ];
    let mut landed = vec![
        json!({
            "inbox_id": format!("mock-{prev:04}-landed"),
            "from": "yi-scb",
            "file_name": "scb6000_0001",
            "dbnum": 6000,
            "sesno": prev,
            "received_at": iso_unix(cycle_start.saturating_sub(12)),
            "finished_at": iso_unix(cycle_start),
            "outcome": "landed",
            "error": null,
            "next_retry_at": null,
            "increment": { "state": inc, "task_id": format!("t-{prev}") }
        }),
        json!({
            "inbox_id": format!("mock-{:04}-done", prev.saturating_sub(1)),
            "from": "yi-scb",
            "file_name": "scb6000_0001",
            "dbnum": 6000,
            "sesno": prev.saturating_sub(1),
            "received_at": iso_unix(cycle_start.saturating_sub(40)),
            "finished_at": iso_unix(cycle_start.saturating_sub(30)),
            "outcome": "landed",
            "error": null,
            "next_retry_at": null,
            "increment": { "state": "done", "task_id": format!("t-{}", prev.saturating_sub(1)) }
        }),
        json!({
            "inbox_id": "mock-6001-skipped",
            "from": "yi-scb",
            "file_name": "scb6001_0002",
            "dbnum": 6001,
            "sesno": 40,
            "received_at": iso_unix(cycle_start.saturating_sub(90)),
            "finished_at": iso_unix(cycle_start.saturating_sub(80)),
            "outcome": "skipped",
            "error": null,
            "next_retry_at": null,
            "increment": null
        }),
    ];
    published.truncate(recent);
    landed.truncate(recent);
    json!({
        "generated_at": iso_unix(unix_secs),
        "location": "ding-scb",
        "queued": if phase < 4 { 1 } else { 0 },
        "in_flight": {
            "inbox_id": format!("mock-{sesno:04}-in"),
            "from": "yi-scb",
            "file_name": "scb6000_0001",
            "dbnum": 6000,
            "sesno": sesno,
            "stage": stage,
            "started_at": iso_unix(cycle_start),
            "attempt": 1,
            "bytes_done": done,
            "bytes_total": bytes_total
        },
        "published": published,
        "landed": landed
    })
}

fn mock_push_pull(st: &MockState, push: bool) -> Result<Value, Response> {
    if !st.active {
        return Err(err(409, "collab.not_active", "中继没在跑"));
    }
    if push { Ok(json!({ "requested": true })) } else { Ok(json!({ "peers": 0, "queued": 0 })) }
}

fn project_pair(site: &Site) -> (String, String) {
    site.stack().and_then(|s| s.project).map(|p| (p.code, p.name)).unwrap_or_default()
}

fn envelope(site: &str, data: &Value) -> Response {
    json_status(200, &json!({ "schema": proto::SCHEMA, "agent_version": AGENT_VERSION, "site": site, "data": data }))
}

fn err(status: u16, code: &str, message: impl Into<String>) -> Response {
    json_status(status, &proto::ErrorBody { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), error: code.into(), message: message.into(), busy_job_id: None })
}

fn busy(id: u64) -> Response {
    json_status(
        409,
        &proto::ErrorBody {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            error: proto::error_code::BUSY.into(),
            message: format!("另一个任务（{id}）在跑，等它结束再操作"),
            busy_job_id: Some(id),
        },
    )
}

fn json_status<T: Serialize>(status: u16, v: &T) -> Response {
    Response::json(status, proto::encode(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_group() -> proto::CollabGroup {
        proto::CollabGroup {
            schema: 1,
            group_id: "scb-main".into(),
            project_code: "SCB".into(),
            rev: 1,
            broker: proto::CollabGroupBroker { server: "a".into(), host: "broker.example".into(), port: 1883, username: "collab-scb-main".into() },
            members: vec![
                proto::CollabGroupMember { server: "a".into(), site: "SCB".into(), location: "site-a".into(), location_dbs: vec![6000], broker_host: "127.0.0.1".into(), advertise_base: "http://a.example:8022".into(), ..Default::default() },
                proto::CollabGroupMember { server: "b".into(), site: "SCB".into(), location: "site-b".into(), location_dbs: vec![7000], broker_host: "broker.example".into(), advertise_base: "http://b.example:8022".into(), ..Default::default() },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn a_valid_group_passes_and_overlaps_or_secrets_do_not() {
        assert!(validate_group(&sample_group()).is_ok());
        let mut g = sample_group();
        g.members[1].location = "SITE-A".into();
        assert!(validate_group(&g).unwrap_err().contains("重复"));
        let mut g = sample_group();
        g.members[1].location_dbs = vec![6000];
        assert!(validate_group(&g).unwrap_err().contains("6000"));
        let mut g = sample_group();
        g.members.clear();
        assert!(validate_group(&g).unwrap_err().contains("成员"));
        let mut g = sample_group();
        g.group_id = "has space".into();
        assert!(validate_group(&g).is_err());
        assert!(has_secret_key(&json!({"broker": {"password": "x"}})));
        assert!(has_secret_key(&json!({"members": [{"token": "x"}]})));
        assert!(!has_secret_key(&json!({"group_id": "scb-main", "note": "token-like"})));
    }

    #[test]
    fn archives_url_drops_trailing_slashes() {
        assert_eq!(archives_url("http://a.example:8022"), "http://a.example:8022/api/v1/collab/archives");
        assert_eq!(archives_url("http://a.example:8022/"), "http://a.example:8022/api/v1/collab/archives");
        assert_eq!(archives_url("http://a.example:8022///"), "http://a.example:8022/api/v1/collab/archives");
    }

    #[test]
    fn setup_mode_without_collab_fields_is_not_a_collab_payload() {
        assert!(setup_mode_fallback(&json!({"mode": "setup", "http": {"bind_addr": "0.0.0.0:8022"}})));
        assert!(!setup_mode_fallback(&json!({"mode": "setup", "configured": false})));
        assert!(!setup_mode_fallback(&json!({"mode": "setup", "in_flight": null, "published": [], "landed": []})));
        assert!(!setup_mode_fallback(&json!({"echo": true})));
        assert!(!setup_mode_fallback(&json!("setup")));
    }

    #[test]
    fn mock_activity_walks_a_twelve_second_cycle() {
        let at = |secs| mock_activity(secs, 20);
        let stage = |secs: u64| at(secs)["in_flight"]["stage"].as_str().unwrap().to_string();
        assert_eq!(stage(0), "judge");
        assert!(at(0)["in_flight"]["bytes_total"].is_null());
        assert_eq!(at(1)["in_flight"]["stage"].as_str(), Some("judge"), "两秒一拍");
        assert_eq!(stage(2), "download");
        assert_eq!(at(2)["in_flight"]["bytes_done"].as_u64(), Some(1_050_000));
        assert_eq!(at(4)["in_flight"]["bytes_done"].as_u64(), Some(2_604_000));
        assert_eq!(at(6)["in_flight"]["bytes_done"].as_u64(), Some(3_990_000));
        assert_eq!(stage(8), "verify");
        assert_eq!(stage(10), "swap");
        assert_eq!(stage(12), "judge");
        assert_ne!(at(0)["in_flight"]["sesno"].as_u64(), at(12)["in_flight"]["sesno"].as_u64());
        let inc = |secs: u64| at(secs)["landed"][0]["increment"]["state"].as_str().unwrap().to_string();
        assert_eq!((inc(0), inc(4), inc(8), inc(12)), ("queued".to_string(), "running".into(), "done".into(), "queued".into()));
        assert_eq!(at(12)["landed"][0]["sesno"].as_u64(), at(0)["in_flight"]["sesno"].as_u64(), "换完的那一笔下一圈出现在落盘顶部");
        let published = at(0)["published"].as_array().unwrap().clone();
        assert_eq!(published.len(), 2);
        assert!(published.iter().all(|p| p["diff"]["inserted"].is_number() && p["diff"]["modified"].is_number()));
        assert!(at(0)["landed"].as_array().is_some_and(|rows| rows.len() >= 3));
        assert_eq!(at(0)["location"].as_str(), Some("ding-scb"));
        let short = mock_activity(0, 1);
        assert_eq!((short["published"].as_array().unwrap().len(), short["landed"].as_array().unwrap().len()), (1, 1));
    }

    #[test]
    fn backend_detail_is_appended_in_the_agreed_shape() {
        let detail = json!({"field": "broker.port", "reason": "要在 1–65535"});
        assert_eq!(with_detail("端口不对", Some(&detail)), "端口不对（字段 broker.port：要在 1–65535）");
        assert_eq!(with_detail("参数不对", Some(&json!({"param": "limit"}))), "参数不对（参数 limit）");
        assert_eq!(with_detail("好", None), "好");
    }

    #[test]
    fn expect_rev_conflict_keeps_the_old_file() {
        let dir = std::env::temp_dir().join(format!("collab-group-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = site_paths::collab_json(&dir);
        let group = sample_group();
        write_group(&path, &group, None).unwrap();
        let mut next = group.clone();
        next.rev = 2;
        let err = write_group(&path, &next, Some(9)).unwrap_err();
        match err {
            WriteErr::Conflict { rev, message } => {
                assert_eq!(rev, Some(1));
                assert!(message.contains("1"), "{message}");
            }
            WriteErr::ErrWrite(msg) => panic!("{msg}"),
        }
        let ReadGroup::Parsed(kept) = read_group(&path).unwrap() else { panic!("文件丢了") };
        assert_eq!(kept.rev, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
