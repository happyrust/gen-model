//! `GET /v1/rule-check/overview`：只读汇聚当前站点的规范校验引擎目录（4 条后端目录接口）、
//! `rule_check.toml` 外置规则配置发现与解析状态，以及后端/配置就绪度。

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use deploy_dash_proto as proto;
use proto::{
    ErrorBody, RollbackRuleCheckPackRequest, RuleCheckCandidatePath, RuleCheckCatalogRow,
    RuleCheckConfigState, RuleCheckConfigSummary, RuleCheckEngineKind, RuleCheckEngineState,
    RuleCheckEngineStatus, RuleCheckOverviewReply, RuleCheckPackRecord,
    RuleCheckPackReply, RuleCheckPackRevisionsReply, RuleCheckRelation,
    RuleCheckRoomsConfigSummary, RuleCheckScopeNamingSummary, SaveRuleCheckPackRequest, SvcName,
    error_code as code,
};
use serde::{Deserialize, Deserializer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::site_paths;
use crate::http::{Request, Response};
use crate::server::{Shared, Site};
use crate::{AGENT_VERSION, stackcfg, timefmt};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HTTP_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOML_BYTES: u64 = 256 * 1024;
const MAX_RELAY_MSG_CHARS: usize = 300;

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    match segs {
        ["v1", "rule-check", "overview"] => Some("GET"),
        ["v1", "rule-check", "rule-pack"] => Some("GET, PUT"),
        ["v1", "rule-check", "rule-pack", "revisions"] => Some("GET"),
        ["v1", "rule-check", "rule-pack", "rollback"] => Some("POST"),
        _ => None,
    }
}

/// 模拟站点内存态规则包状态（CAS + 回滚，供 mock 模式与单元测试验证）。
#[derive(Debug, Default)]
pub(crate) struct MockRulePackState {
    revisions: Vec<RuleCheckPackRecord>,
}

impl MockRulePackState {
    fn active_pack(&self) -> RuleCheckPackRecord {
        self.revisions
            .last()
            .cloned()
            .unwrap_or_else(|| RuleCheckPackRecord {
                project: "MOCK".into(),
                revision: 0,
                checksum: "sha256:0000000000000000000000000000000000000000000000000000000000000000".into(),
                active: true,
                overrides: BTreeMap::new(),
                actor: "builtin".into(),
                comment: "builtin defaults".into(),
                rollback_from_revision: None,
                created_at: String::new(),
            })
    }

    fn save(&mut self, req: SaveRuleCheckPackRequest) -> Result<RuleCheckPackRecord, (u16, String)> {
        let cur = self.active_pack().revision;
        if req.expected_revision != cur {
            return Err((
                409,
                format!("规则包版本冲突：期望 revision={}，当前 revision={cur}", req.expected_revision),
            ));
        }
        for (id, ov) in &req.overrides {
            if let Some(th) = ov.threshold_mm
                && (!th.is_finite() || !(0.0..=1_000_000.0).contains(&th))
            {
                return Err((400, format!("规则 {id} 阈值 {th} 非法")));
            }
        }
        let next = cur + 1;
        for r in &mut self.revisions {
            r.active = false;
        }
        let rec = RuleCheckPackRecord {
            project: "MOCK".into(),
            revision: next,
            checksum: format!("sha256:mockrev{next:057}"),
            active: true,
            overrides: req.overrides,
            actor: req.actor.unwrap_or_else(|| "deploy-dash".into()),
            comment: req.comment,
            rollback_from_revision: None,
            created_at: timefmt::now_iso(),
        };
        self.revisions.push(rec.clone());
        Ok(rec)
    }

    fn rollback(&mut self, req: RollbackRuleCheckPackRequest) -> Result<RuleCheckPackRecord, (u16, String)> {
        let cur = self.active_pack().revision;
        if req.expected_revision != cur {
            return Err((
                409,
                format!("规则包版本冲突：期望 revision={}，当前 revision={cur}", req.expected_revision),
            ));
        }
        let overrides = if req.target_revision == 0 {
            BTreeMap::new()
        } else {
            let Some(found) = self.revisions.iter().find(|r| r.revision == req.target_revision) else {
                return Err((404, format!("不存在修订 revision={}", req.target_revision)));
            };
            found.overrides.clone()
        };
        let next = cur + 1;
        for r in &mut self.revisions {
            r.active = false;
        }
        let rec = RuleCheckPackRecord {
            project: "MOCK".into(),
            revision: next,
            checksum: format!("sha256:mockrev{next:057}"),
            active: true,
            overrides,
            actor: req.actor.unwrap_or_else(|| "deploy-dash".into()),
            comment: if req.comment.trim().is_empty() {
                format!("rollback to revision {}", req.target_revision)
            } else {
                req.comment
            },
            rollback_from_revision: Some(req.target_revision),
            created_at: timefmt::now_iso(),
        };
        self.revisions.push(rec.clone());
        Ok(rec)
    }
}

pub(crate) async fn handle(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", ["v1", "rule-check", "overview"]) => {
            if site.mock {
                json(200, &mock_overview(site))
            } else {
                json(200, &real_overview(site).await)
            }
        }
        ("GET", ["v1", "rule-check", "rule-pack"]) => handle_get_rule_pack(site).await,
        ("PUT", ["v1", "rule-check", "rule-pack"]) => handle_save_rule_pack(sh, site, req).await,
        ("GET", ["v1", "rule-check", "rule-pack", "revisions"]) => handle_list_revisions(site, req).await,
        ("POST", ["v1", "rule-check", "rule-pack", "rollback"]) => handle_rollback_rule_pack(sh, site, req).await,
        (_, s) => match method_allow(s) {
            Some(allow) => err(405, code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
            None => err(404, code::NOT_FOUND, "没有这个端点"),
        },
    }
}

fn actor_from_request(req: &Request) -> String {
    let cleaned = crate::audit::clean_client(req.header(proto::HEADER_CLIENT));
    if cleaned.is_empty() {
        "deploy-dash".to_string()
    } else {
        cleaned
    }
}

fn response_result_code(resp: &Response) -> String {
    if (200..=299).contains(&resp.status) {
        "ok".to_string()
    } else {
        format!("http_{}", resp.status)
    }
}

async fn resolve_ready_backend_port(site: &Arc<Site>) -> Result<u16, Response> {
    let root = site.root().to_path_buf();
    let stack_snap = site.stack();
    let snap_for_block = stack_snap.clone();
    let target = tokio::task::spawn_blocking(move || {
        let stack_toml_path = site_paths::stack_toml(&root);
        let stack_tbl = stackcfg::read_toml_file(&stack_toml_path);
        resolve_backend_target_from_toml(stack_tbl.as_ref(), snap_for_block.as_ref())
    })
    .await
    .unwrap_or_else(|_| resolve_backend_target_from_snapshot(stack_snap.as_ref(), "读取站点配置异常"));
    match target {
        BackendProbeTarget::Ready { port } => Ok(port),
        BackendProbeTarget::Disabled { reason } => Err(err(503, "backend_disabled", reason)),
        BackendProbeTarget::Offline { reason, .. } => Err(err(503, "backend_offline", reason)),
    }
}

async fn handle_get_rule_pack(site: &Arc<Site>) -> Response {
    if site.mock {
        let mut guard = site.rule_pack_mock.lock().unwrap();
        let st = guard.get_or_insert_with(MockRulePackState::default);
        return json(
            200,
            &RuleCheckPackReply {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                at: timefmt::now_iso(),
                pack: st.active_pack(),
            },
        );
    }
    let port = match resolve_ready_backend_port(site).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    match fetch_backend_request(port, "GET", "/api/v1/rule-check/rule-pack", None).await {
        Ok((200..=299, body)) => match serde_json::from_slice::<RuleCheckPackRecord>(&body) {
            Ok(pack) => json(
                200,
                &RuleCheckPackReply {
                    schema: proto::SCHEMA,
                    agent_version: AGENT_VERSION.into(),
                    at: timefmt::now_iso(),
                    pack,
                },
            ),
            Err(e) => err(502, "bad_backend_json", format!("规则包 JSON 解析失败：{e}")),
        },
        Ok((status, body)) => {
            let msg = extract_backend_error(&body).unwrap_or_else(|| format!("后端返回 HTTP {status}"));
            err(status, "backend_error", msg)
        }
        Err(FetchFailure::Offline(msg)) => err(503, "backend_offline", msg),
        Err(FetchFailure::Error { status, message }) => err(status.unwrap_or(502), "backend_error", message),
    }
}

async fn handle_list_revisions(site: &Arc<Site>, req: &Request) -> Response {
    let limit = req
        .query("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.clamp(1, 500))
        .unwrap_or(50);
    let offset = req
        .query("offset")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if site.mock {
        let mut guard = site.rule_pack_mock.lock().unwrap();
        let st = guard.get_or_insert_with(MockRulePackState::default);
        let mut all = st.revisions.clone();
        all.reverse();
        let total = all.len();
        let items: Vec<RuleCheckPackRecord> = all.into_iter().skip(offset).take(limit).collect();
        return json(
            200,
            &RuleCheckPackRevisionsReply {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                at: timefmt::now_iso(),
                project: "MOCK".into(),
                total,
                limit,
                offset,
                items,
            },
        );
    }
    let port = match resolve_ready_backend_port(site).await {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    #[derive(Deserialize)]
    struct BackendRevPage {
        #[serde(default)]
        project: String,
        #[serde(default)]
        total: usize,
        #[serde(default)]
        limit: usize,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        items: Vec<RuleCheckPackRecord>,
    }
    let path = format!("/api/v1/rule-check/rule-pack/revisions?limit={limit}&offset={offset}");
    match fetch_backend_request(port, "GET", &path, None).await {
        Ok((200..=299, body)) => match serde_json::from_slice::<BackendRevPage>(&body) {
            Ok(page) => json(
                200,
                &RuleCheckPackRevisionsReply {
                    schema: proto::SCHEMA,
                    agent_version: AGENT_VERSION.into(),
                    at: timefmt::now_iso(),
                    project: page.project,
                    total: page.total,
                    limit: page.limit,
                    offset: page.offset,
                    items: page.items,
                },
            ),
            Err(e) => err(502, "bad_backend_json", format!("修订历史 JSON 解析失败：{e}")),
        },
        Ok((status, body)) => {
            let msg = extract_backend_error(&body).unwrap_or_else(|| format!("后端返回 HTTP {status}"));
            err(status, "backend_error", msg)
        }
        Err(FetchFailure::Offline(msg)) => err(503, "backend_offline", msg),
        Err(FetchFailure::Error { status, message }) => err(status.unwrap_or(502), "backend_error", message),
    }
}

async fn handle_save_rule_pack(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    if site.read_only {
        return err(501, code::NOT_SUPPORTED, "只读站点禁止修改项目规则包");
    }
    let mut payload: SaveRuleCheckPackRequest = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return err(400, code::BAD_REQUEST, format!("请求 JSON 不合法：{e}")),
    };
    // 操作人身份由已鉴权代理请求头派生，忽略客户端 JSON 自报 actor（P1-6）
    payload.actor = Some(actor_from_request(req));
    let args = serde_json::json!({
        "expected_revision": payload.expected_revision,
        "overrides_count": payload.overrides.len(),
    });
    let resp = if site.mock {
        let mut guard = site.rule_pack_mock.lock().unwrap();
        let st = guard.get_or_insert_with(MockRulePackState::default);
        match st.save(payload) {
            Ok(pack) => json(
                200,
                &RuleCheckPackReply {
                    schema: proto::SCHEMA,
                    agent_version: AGENT_VERSION.into(),
                    at: timefmt::now_iso(),
                    pack,
                },
            ),
            Err((status, msg)) => err(status, if status == 409 { "conflict" } else { code::BAD_REQUEST }, msg),
        }
    } else {
        match resolve_ready_backend_port(site).await {
            Err(r) => r,
            Ok(port) => {
                let body = serde_json::to_vec(&payload).unwrap_or_default();
                match fetch_backend_request(port, "PUT", "/api/v1/rule-check/rule-pack", Some(&body)).await {
                    Ok((200..=299, resp_body)) => match serde_json::from_slice::<RuleCheckPackRecord>(&resp_body) {
                        Ok(pack) => json(
                            200,
                            &RuleCheckPackReply {
                                schema: proto::SCHEMA,
                                agent_version: AGENT_VERSION.into(),
                                at: timefmt::now_iso(),
                                pack,
                            },
                        ),
                        Err(e) => err(502, "bad_backend_json", format!("保存应答 JSON 解析失败：{e}")),
                    },
                    Ok((status, resp_body)) => {
                        let msg = extract_backend_error(&resp_body).unwrap_or_else(|| format!("后端返回 HTTP {status}"));
                        err(status, if status == 409 { "conflict" } else { "backend_error" }, msg)
                    }
                    Err(FetchFailure::Offline(msg)) => err(503, "backend_offline", msg),
                    Err(FetchFailure::Error { status, message }) => err(status.unwrap_or(502), "backend_error", message),
                }
            }
        }
    };
    sh.audit(req, "rule_check.pack.save", args, None, None, &response_result_code(&resp));
    resp
}

async fn handle_rollback_rule_pack(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    if site.read_only {
        return err(501, code::NOT_SUPPORTED, "只读站点禁止回滚项目规则包");
    }
    let mut payload: RollbackRuleCheckPackRequest = match serde_json::from_slice(&req.body) {
        Ok(p) => p,
        Err(e) => return err(400, code::BAD_REQUEST, format!("请求 JSON 不合法：{e}")),
    };
    payload.actor = Some(actor_from_request(req));
    let args = serde_json::json!({
        "expected_revision": payload.expected_revision,
        "target_revision": payload.target_revision,
    });
    let resp = if site.mock {
        let mut guard = site.rule_pack_mock.lock().unwrap();
        let st = guard.get_or_insert_with(MockRulePackState::default);
        match st.rollback(payload) {
            Ok(pack) => json(
                200,
                &RuleCheckPackReply {
                    schema: proto::SCHEMA,
                    agent_version: AGENT_VERSION.into(),
                    at: timefmt::now_iso(),
                    pack,
                },
            ),
            Err((status, msg)) => err(status, if status == 409 { "conflict" } else { "not_found" }, msg),
        }
    } else {
        match resolve_ready_backend_port(site).await {
            Err(r) => r,
            Ok(port) => {
                let body = serde_json::to_vec(&payload).unwrap_or_default();
                match fetch_backend_request(port, "POST", "/api/v1/rule-check/rule-pack/rollback", Some(&body)).await {
                    Ok((200..=299, resp_body)) => match serde_json::from_slice::<RuleCheckPackRecord>(&resp_body) {
                        Ok(pack) => json(
                            200,
                            &RuleCheckPackReply {
                                schema: proto::SCHEMA,
                                agent_version: AGENT_VERSION.into(),
                                at: timefmt::now_iso(),
                                pack,
                            },
                        ),
                        Err(e) => err(502, "bad_backend_json", format!("回滚应答 JSON 解析失败：{e}")),
                    },
                    Ok((status, resp_body)) => {
                        let msg = extract_backend_error(&resp_body).unwrap_or_else(|| format!("后端返回 HTTP {status}"));
                        err(status, if status == 409 { "conflict" } else { "backend_error" }, msg)
                    }
                    Err(FetchFailure::Offline(msg)) => err(503, "backend_offline", msg),
                    Err(FetchFailure::Error { status, message }) => err(status.unwrap_or(502), "backend_error", message),
                }
            }
        }
    };
    sh.audit(req, "rule_check.pack.rollback", args, None, None, &response_result_code(&resp));
    resp
}

fn json<T: serde::Serialize>(status: u16, value: &T) -> Response {
    Response::json(status, proto::encode(value))
}

fn err(status: u16, c: &str, message: impl Into<String>) -> Response {
    Response::json(
        status,
        proto::encode(&ErrorBody {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            error: c.into(),
            message: message.into(),
            busy_job_id: None,
        }),
    )
}

fn sanitize_relay_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_RELAY_MSG_CHARS {
        return trimmed.to_string();
    }
    let truncated: String = trimmed.chars().take(MAX_RELAY_MSG_CHARS).collect();
    format!("{truncated}…")
}

#[derive(Debug, Clone, Deserialize)]
struct BackendCatalogItemRaw {
    #[serde(default)]
    id: String,
    #[serde(default)]
    issue: u32,
    #[serde(default)]
    discipline: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    requirement: String,
    #[serde(default)]
    unit: String,
    #[serde(default)]
    threshold_mm: Option<f64>,
    #[serde(default)]
    precise_refinable: Option<bool>,
    #[serde(default)]
    relation: Option<RuleCheckRelation>,
}

/// 兼容 `gen-model` (`config 0.14`) 的标量/数组宽松强转（整数/浮点/布尔转字符串），避免合法配置被误判 `parse_error`。
fn coerce_scalar_to_string(v: &toml::Value) -> Result<String, String> {
    match v {
        toml::Value::String(s) => Ok(s.clone()),
        toml::Value::Integer(i) => Ok(i.to_string()),
        toml::Value::Float(f) => Ok(f.to_string()),
        toml::Value::Boolean(b) => Ok(b.to_string()),
        other => Err(format!("无法转换为字符串的配置值类型：{other}")),
    }
}

fn deserialize_opt_string_vec<'de, D>(de: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<Vec<toml::Value>>::deserialize(de)?;
    match opt {
        None => Ok(None),
        Some(arr) => arr
            .iter()
            .map(coerce_scalar_to_string)
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

fn deserialize_opt_f64_lenient<'de, D>(de: D) -> Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<toml::Value>::deserialize(de)?;
    let Some(val) = opt else {
        return Ok(None);
    };
    match val {
        toml::Value::Integer(i) => Ok(Some(i as f64)),
        toml::Value::Float(f) => Ok(Some(f)),
        toml::Value::String(s) => s
            .parse::<f64>()
            .map(Some)
            .map_err(|_| serde::de::Error::custom(format!("无法将「{s}」解析为数值"))),
        other => Err(serde::de::Error::custom(format!("数值字段类型不合法：{other}"))),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawRoomsToml {
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    electrical_room_numbers: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    electrical_room_keywords: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    cabinet_name_suffixes: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    battery_name_keywords: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    transformer_name_suffixes: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_f64_lenient")]
    cabinet_row_gap_max_mm: Option<f64>,
    #[serde(deserialize_with = "deserialize_opt_f64_lenient")]
    cabinet_row_depth_tol_mm: Option<f64>,
    #[serde(deserialize_with = "deserialize_opt_f64_lenient")]
    exit_min_spacing_mm: Option<f64>,
    #[serde(deserialize_with = "deserialize_opt_f64_lenient")]
    exit_2_room_len_mm: Option<f64>,
    #[serde(deserialize_with = "deserialize_opt_f64_lenient")]
    exit_3_room_len_mm: Option<f64>,
    #[serde(deserialize_with = "deserialize_opt_f64_lenient")]
    door_search_margin_mm: Option<f64>,
}

impl From<RawRoomsToml> for RuleCheckRoomsConfigSummary {
    fn from(r: RawRoomsToml) -> Self {
        Self {
            electrical_room_numbers: r.electrical_room_numbers,
            electrical_room_keywords: r.electrical_room_keywords,
            cabinet_name_suffixes: r.cabinet_name_suffixes,
            battery_name_keywords: r.battery_name_keywords,
            transformer_name_suffixes: r.transformer_name_suffixes,
            cabinet_row_gap_max_mm: r.cabinet_row_gap_max_mm,
            cabinet_row_depth_tol_mm: r.cabinet_row_depth_tol_mm,
            exit_min_spacing_mm: r.exit_min_spacing_mm,
            exit_2_room_len_mm: r.exit_2_room_len_mm,
            exit_3_room_len_mm: r.exit_3_room_len_mm,
            door_search_margin_mm: r.door_search_margin_mm,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawScopeNamingToml {
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    instrument_site_keywords: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    instrument_tubing_zone_keywords: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    instrument_device_zone_keywords: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    electrical_site_keywords: Option<Vec<String>>,
    #[serde(deserialize_with = "deserialize_opt_string_vec")]
    small_box_zone_keywords: Option<Vec<String>>,
}

impl From<RawScopeNamingToml> for RuleCheckScopeNamingSummary {
    fn from(s: RawScopeNamingToml) -> Self {
        Self {
            instrument_site_keywords: s.instrument_site_keywords,
            instrument_tubing_zone_keywords: s.instrument_tubing_zone_keywords,
            instrument_device_zone_keywords: s.instrument_device_zone_keywords,
            electrical_site_keywords: s.electrical_site_keywords,
            small_box_zone_keywords: s.small_box_zone_keywords,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BackendProbeTarget {
    Disabled { reason: String },
    Offline { port: Option<u16>, reason: String },
    Ready { port: u16 },
}

impl BackendProbeTarget {
    fn enabled(&self) -> bool {
        !matches!(self, Self::Disabled { .. })
    }

    fn port(&self) -> Option<u16> {
        match self {
            Self::Disabled { .. } => None,
            Self::Offline { port, .. } => *port,
            Self::Ready { port } => Some(*port),
        }
    }
}

fn resolve_backend_target_from_toml(stack_tbl: Option<&toml::Table>, stack_snap: Option<&crate::backend::StackState>) -> BackendProbeTarget {
    let Some(tbl) = stack_tbl else {
        // 未写入 stack.toml 的未配置站点绝不盲探 8022。
        return BackendProbeTarget::Disabled { reason: "站点尚未配置，规则目录不可用".into() };
    };
    if stack_snap.is_some_and(|s| s.first_run) {
        // 真实驱动在 first_run=true 时也会填充默认服务行，此时视为未配置。
        return BackendProbeTarget::Disabled { reason: "站点尚未配置，规则目录不可用".into() };
    }
    let Some(sec) = tbl.get("backend").and_then(|v| v.as_table()) else {
        return BackendProbeTarget::Disabled { reason: "后端服务未配置，规则目录不可用".into() };
    };
    let snap_svc = stack_snap.and_then(|s| s.services.iter().find(|svc| svc.svc == SvcName::Backend));
    let explicit_off = sec.get("enabled").and_then(|v| v.as_bool()) == Some(false);
    if explicit_off || snap_svc.is_some_and(|svc| !svc.enabled) {
        return BackendProbeTarget::Disabled { reason: "后端服务已禁用，规则目录不可用".into() };
    }
    let toml_port = sec
        .get("port")
        .and_then(|v| v.as_integer())
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
        .unwrap_or(stackcfg::DEFAULT_PORTS[1]);
    let port = snap_svc.map(|s| s.port).filter(|&p| p > 0).unwrap_or(toml_port);

    let Some(snap) = stack_snap else {
        return BackendProbeTarget::Offline {
            port: Some(port),
            reason: "正在等待首个状态快照".into(),
        };
    };
    if snap.backend_ok() {
        BackendProbeTarget::Ready { port }
    } else {
        let reason = snap_svc
            .map(|s| sanitize_relay_text(&s.reason))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "后端未运行或未就绪".into());
        BackendProbeTarget::Offline { port: Some(port), reason }
    }
}

fn resolve_backend_target_from_snapshot(stack_snap: Option<&crate::backend::StackState>, fallback_reason: &str) -> BackendProbeTarget {
    if stack_snap.is_some_and(|s| s.first_run) {
        return BackendProbeTarget::Disabled { reason: "站点尚未配置，规则目录不可用".into() };
    }
    let snap_svc = stack_snap.and_then(|s| s.services.iter().find(|svc| svc.svc == SvcName::Backend));
    if snap_svc.is_some_and(|svc| !svc.enabled) {
        return BackendProbeTarget::Disabled { reason: "后端服务已禁用，规则目录不可用".into() };
    }
    BackendProbeTarget::Offline {
        port: snap_svc.map(|s| s.port).filter(|&p| p > 0),
        reason: fallback_reason.into(),
    }
}

/// 仅从 `stack.toml` 的 `[backend]` 与 `[backend.env]` 提取后端工作目录、显式 `RULE_CHECK_CONFIG` 与 `DB_OPTION_FILE`。
///
/// 不回退读取代理自身进程的 `std::env::var`（`stack.ps1` / `stack.sh` 均使用隔离环境并设置 `DB_OPTION_FILE=<work_dir>/DbOption.toml`）；
/// Windows 下键名大小写不敏感、非 Windows 精确匹配，值保留原始空白口径（空串视为未设置）。
pub(crate) fn read_backend_work_and_env_from_table(root: &Path, stack_tbl: Option<&toml::Table>) -> (PathBuf, Option<String>, Option<String>) {
    let default_work = root.join("work").join("backend");
    let Some(tbl) = stack_tbl else {
        let default_db = default_work.join("DbOption.toml").display().to_string();
        return (default_work, None, Some(default_db));
    };
    let backend = tbl.get("backend").and_then(|v| v.as_table());
    let work_dir = backend
        .map(|b| stackcfg::text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| stackcfg::resolve_cfg_path(root, s.trim()))
        .unwrap_or(default_work);
    let env_tbl = backend.and_then(|b| b.get("env")).and_then(|v| v.as_table());
    let env_val = |target_key: &str| -> Option<String> {
        let val = env_tbl?
            .iter()
            .find(|(k, _)| if cfg!(windows) { k.eq_ignore_ascii_case(target_key) } else { k.as_str() == target_key })
            .map(|(_, v)| stackcfg::text(Some(v)))?;
        (!val.is_empty()).then_some(val)
    };
    // 只读 RULE_CHECK_CONFIG 与 DB_OPTION_FILE 两个路径键；其余 [backend.env] 字段一概不读取也不暴露。
    let explicit_cfg = env_val("RULE_CHECK_CONFIG");
    let db_opt = env_val("DB_OPTION_FILE").or_else(|| Some(work_dir.join("DbOption.toml").display().to_string()));
    (work_dir, explicit_cfg, db_opt)
}

fn push_unique_candidate(out: &mut Vec<(String, PathBuf)>, seen: &mut HashSet<PathBuf>, source: &str, path: PathBuf) {
    if seen.insert(path.clone()) {
        out.push((source.to_string(), path));
    }
}

pub(crate) fn inspect_rule_check_config(work_dir: &Path, explicit_env: Option<&str>, db_option_file: Option<&str>) -> RuleCheckConfigSummary {
    let mut raw_candidates: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    if let Some(exp) = explicit_env.filter(|s| !s.is_empty()) {
        let p = stackcfg::resolve_cfg_path(work_dir, exp);
        let exists = p.is_file();
        let candidates = vec![RuleCheckCandidatePath {
            source: "RULE_CHECK_CONFIG".into(),
            path: p.display().to_string(),
            exists,
            active: exists,
        }];
        if !exists {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::MissingExplicit,
                explicit: true,
                active_path: None,
                candidates,
                warning: Some(format!("显式指定的 RULE_CHECK_CONFIG 文件不存在：{}", p.display())),
                ..Default::default()
            };
        }
        return parse_rule_check_toml(&p, true, candidates);
    }

    if let Some(raw_db) = db_option_file.filter(|s| !s.is_empty()) {
        let db_path = stackcfg::resolve_cfg_path(work_dir, raw_db);
        if let Some(dir) = db_path.parent().filter(|d| !d.as_os_str().is_empty()) {
            push_unique_candidate(&mut raw_candidates, &mut seen, "dirname(DB_OPTION_FILE)", dir.join("rule_check.toml"));
        }
    }
    push_unique_candidate(&mut raw_candidates, &mut seen, "backend_work_dir", work_dir.join("rule_check.toml"));
    push_unique_candidate(&mut raw_candidates, &mut seen, "backend_resource", work_dir.join("resource").join("rule_check.toml"));

    let mut active_idx: Option<usize> = None;
    let candidates: Vec<RuleCheckCandidatePath> = raw_candidates
        .iter()
        .enumerate()
        .map(|(idx, (source, path))| {
            let exists = path.is_file();
            if exists && active_idx.is_none() {
                active_idx = Some(idx);
            }
            RuleCheckCandidatePath {
                source: source.clone(),
                path: path.display().to_string(),
                exists,
                active: active_idx == Some(idx),
            }
        })
        .collect();

    if let Some(idx) = active_idx {
        let active_path = raw_candidates[idx].1.clone();
        return parse_rule_check_toml(&active_path, false, candidates);
    }

    RuleCheckConfigSummary {
        state: RuleCheckConfigState::DefaultOnly,
        explicit: false,
        active_path: None,
        backend_supports_config: None,
        candidates,
        sections: Vec::new(),
        warning: None,
        rooms_configured: false,
        rooms_summary: None,
        scope_naming_configured: false,
        scope_naming_summary: None,
    }
}

fn format_toml_parse_error(path: &str, e: &toml::de::Error) -> String {
    if let Some(span) = e.span() {
        format!("{} 解析失败（字节偏移 {}..{}）：{}", path, span.start, span.end, sanitize_relay_text(e.message()))
    } else {
        format!("{} 解析失败：{}", path, sanitize_relay_text(e.message()))
    }
}

fn clear_active_flags(mut candidates: Vec<RuleCheckCandidatePath>) -> Vec<RuleCheckCandidatePath> {
    for c in &mut candidates {
        c.active = false;
    }
    candidates
}

fn parse_rule_check_toml(path: &Path, explicit: bool, candidates: Vec<RuleCheckCandidatePath>) -> RuleCheckConfigSummary {
    let active_display = path.display().to_string();
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                explicit,
                active_path: None,
                candidates: clear_active_flags(candidates),
                warning: Some(format!("读取 {active_display} 元数据失败：{}", sanitize_relay_text(&e.to_string()))),
                ..Default::default()
            };
        }
    };
    if meta.len() > MAX_TOML_BYTES {
        return RuleCheckConfigSummary {
            state: RuleCheckConfigState::ParseError,
            explicit,
            active_path: None,
            candidates: clear_active_flags(candidates),
            warning: Some(format!("{active_display} 超过 {} KiB 上限（当前 {} 字节）", MAX_TOML_BYTES / 1024, meta.len())),
            ..Default::default()
        };
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                explicit,
                active_path: None,
                candidates: clear_active_flags(candidates),
                warning: Some(format!("读取 {active_display} 失败：{}", sanitize_relay_text(&e.to_string()))),
                ..Default::default()
            };
        }
    };
    let table: toml::Table = match text.trim_start_matches('\u{feff}').parse() {
        Ok(t) => t,
        Err(e) => {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                explicit,
                active_path: None,
                candidates: clear_active_flags(candidates),
                warning: Some(format_toml_parse_error(&active_display, &e)),
                ..Default::default()
            };
        }
    };

    // 免令牌模式下仅列出可识别的规范配置节名，不回传无关顶级键。
    let sections: Vec<String> = ["rooms", "scope_naming"]
        .into_iter()
        .filter(|key| table.contains_key(*key))
        .map(str::to_string)
        .collect();

    let rooms_val = table.get("rooms").cloned();
    let rooms_configured = rooms_val.is_some();
    let mut warnings: Vec<String> = Vec::new();
    let rooms_summary = rooms_val.and_then(|v| match v.try_into::<RawRoomsToml>() {
        Ok(parsed) => Some(RuleCheckRoomsConfigSummary::from(parsed)),
        Err(e) => {
            warnings.push(format!("{active_display} [rooms] 解析失败：{}", sanitize_relay_text(e.message())));
            None
        }
    });

    let scope_val = table.get("scope_naming").cloned();
    let scope_naming_configured = scope_val.is_some();
    let scope_naming_summary = scope_val.and_then(|v| match v.try_into::<RawScopeNamingToml>() {
        Ok(parsed) => Some(RuleCheckScopeNamingSummary::from(parsed)),
        Err(e) => {
            warnings.push(format!("{active_display} [scope_naming] 解析失败：{}", sanitize_relay_text(e.message())));
            None
        }
    });

    let has_err = !warnings.is_empty();
    let state = if has_err { RuleCheckConfigState::ParseError } else { RuleCheckConfigState::Loaded };
    let warning = if warnings.is_empty() { None } else { Some(warnings.join("；")) };

    RuleCheckConfigSummary {
        state,
        explicit,
        active_path: (!has_err).then_some(active_display),
        backend_supports_config: None,
        candidates: if has_err { clear_active_flags(candidates) } else { candidates },
        sections,
        warning,
        rooms_configured,
        rooms_summary,
        scope_naming_configured,
        scope_naming_summary,
    }
}

async fn real_overview(site: &Arc<Site>) -> RuleCheckOverviewReply {
    let root = site.root().to_path_buf();
    let stack_snap = site.stack();
    let snap_for_block = stack_snap.clone();

    let disk_fut = tokio::task::spawn_blocking(move || {
        let stack_toml_path = site_paths::stack_toml(&root);
        let stack_tbl = stackcfg::read_toml_file(&stack_toml_path);
        let target = resolve_backend_target_from_toml(stack_tbl.as_ref(), snap_for_block.as_ref());
        let (work_dir, explicit_cfg, db_opt) = read_backend_work_and_env_from_table(&root, stack_tbl.as_ref());
        let config = inspect_rule_check_config(&work_dir, explicit_cfg.as_deref(), db_opt.as_deref());
        (target, config)
    });

    let (target, config) = match tokio::time::timeout(Duration::from_secs(3), disk_fut).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => (
            resolve_backend_target_from_snapshot(stack_snap.as_ref(), "读取站点配置任务异常"),
            RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                warning: Some(format!("读取 rule_check.toml 任务异常：{}", sanitize_relay_text(&e.to_string()))),
                ..Default::default()
            },
        ),
        Err(_) => (
            resolve_backend_target_from_snapshot(stack_snap.as_ref(), "读取站点配置超时（路径可能不可达）"),
            RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                warning: Some("读取 rule_check.toml 超时（路径可能不可达）".into()),
                ..Default::default()
            },
        ),
    };

    let results = match &target {
        BackendProbeTarget::Disabled { reason } => synth_engines(RuleCheckEngineState::Disabled, reason),
        BackendProbeTarget::Offline { reason, .. } => synth_engines(RuleCheckEngineState::Offline, reason),
        BackendProbeTarget::Ready { port } => {
            let p = *port;
            let (spatial, bran, rooms, attrs) = tokio::join!(
                fetch_engine(RuleCheckEngineKind::Spatial, p),
                fetch_engine(RuleCheckEngineKind::Bran, p),
                fetch_engine(RuleCheckEngineKind::Rooms, p),
                fetch_engine(RuleCheckEngineKind::Attrs, p),
            );
            vec![spatial, bran, rooms, attrs]
        }
    };

    build_overview_reply(&target, results, config)
}

fn synth_engines(state: RuleCheckEngineState, reason: &str) -> Vec<(RuleCheckEngineStatus, Vec<RuleCheckCatalogRow>)> {
    RuleCheckEngineKind::ALL
        .into_iter()
        .map(|engine| {
            (
                RuleCheckEngineStatus {
                    engine,
                    label: engine.label().into(),
                    endpoint: engine.endpoint().into(),
                    state,
                    rule_count: 0,
                    http_status: None,
                    error: Some(reason.into()),
                },
                Vec::new(),
            )
        })
        .collect()
}

fn build_overview_reply(
    target: &BackendProbeTarget,
    results: Vec<(RuleCheckEngineStatus, Vec<RuleCheckCatalogRow>)>,
    mut config: RuleCheckConfigSummary,
) -> RuleCheckOverviewReply {
    let mut engines = Vec::with_capacity(results.len());
    let mut rules = Vec::new();
    for (status, rows) in results {
        engines.push(status);
        rules.extend(rows);
    }
    let ready_engines = engines.iter().filter(|e| e.state == RuleCheckEngineState::Ok).count();
    let backend_reachable = engines
        .iter()
        .any(|e| matches!(e.state, RuleCheckEngineState::Ok | RuleCheckEngineState::Unsupported | RuleCheckEngineState::Error));
    let spatial_status = engines.iter().find(|e| e.engine == RuleCheckEngineKind::Spatial);
    let spatial_ok = spatial_status.is_some_and(|e| e.state == RuleCheckEngineState::Ok);
    let spatial_unsupported = spatial_status.is_some_and(|e| e.state == RuleCheckEngineState::Unsupported);
    let mut saw_spatial = false;
    let mut supports_cfg = false;
    for r in &rules {
        if r.engine == RuleCheckEngineKind::Spatial {
            saw_spatial = true;
            if r.precise_refinable.is_some() || r.relation.is_some() {
                supports_cfg = true;
                break;
            }
        }
    }
    config.backend_supports_config = if spatial_unsupported {
        Some(false)
    } else if spatial_ok && saw_spatial {
        Some(supports_cfg)
    } else {
        None
    };
    RuleCheckOverviewReply {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        at: timefmt::now_iso(),
        backend_enabled: target.enabled(),
        backend_port: target.port(),
        backend_reachable,
        total_rules: rules.len(),
        ready_engines,
        total_engines: RuleCheckEngineKind::ALL.len(),
        engines,
        rules,
        config,
    }
}

#[derive(Debug)]
enum FetchFailure {
    Offline(String),
    Error { status: Option<u16>, message: String },
}

async fn fetch_engine(engine: RuleCheckEngineKind, port: u16) -> (RuleCheckEngineStatus, Vec<RuleCheckCatalogRow>) {
    let endpoint = engine.endpoint();
    match fetch_backend_json(port, endpoint).await {
        Ok((status @ 200..=299, body)) => match serde_json::from_slice::<Vec<BackendCatalogItemRaw>>(&body) {
            Ok(raw_rows) => {
                let rows: Vec<RuleCheckCatalogRow> = raw_rows
                    .into_iter()
                    .map(|r| RuleCheckCatalogRow {
                        engine,
                        id: r.id,
                        issue: r.issue,
                        discipline: r.discipline,
                        title: r.title,
                        requirement: r.requirement,
                        unit: r.unit,
                        threshold_mm: r.threshold_mm,
                        precise_refinable: r.precise_refinable,
                        relation: r.relation,
                    })
                    .collect();
                let count = rows.len();
                (
                    RuleCheckEngineStatus {
                        engine,
                        label: engine.label().into(),
                        endpoint: endpoint.into(),
                        state: RuleCheckEngineState::Ok,
                        rule_count: count,
                        http_status: Some(status),
                        error: None,
                    },
                    rows,
                )
            }
            Err(e) => (
                RuleCheckEngineStatus {
                    engine,
                    label: engine.label().into(),
                    endpoint: endpoint.into(),
                    state: RuleCheckEngineState::Error,
                    rule_count: 0,
                    http_status: Some(status),
                    error: Some(format!("规则目录 JSON 解析失败：{}", sanitize_relay_text(&e.to_string()))),
                },
                Vec::new(),
            ),
        },
        Ok((status @ (404 | 405 | 501), _)) => (
            RuleCheckEngineStatus {
                engine,
                label: engine.label().into(),
                endpoint: endpoint.into(),
                state: RuleCheckEngineState::Unsupported,
                rule_count: 0,
                http_status: Some(status),
                error: Some(format!("后端暂未开放该目录接口（HTTP {status}）")),
            },
            Vec::new(),
        ),
        Ok((status, body)) => {
            let msg = extract_backend_error(&body).unwrap_or_else(|| format!("后端返回 HTTP {status}"));
            (
                RuleCheckEngineStatus {
                    engine,
                    label: engine.label().into(),
                    endpoint: endpoint.into(),
                    state: RuleCheckEngineState::Error,
                    rule_count: 0,
                    http_status: Some(status),
                    error: Some(msg),
                },
                Vec::new(),
            )
        }
        Err(FetchFailure::Offline(msg)) => (
            RuleCheckEngineStatus {
                engine,
                label: engine.label().into(),
                endpoint: endpoint.into(),
                state: RuleCheckEngineState::Offline,
                rule_count: 0,
                http_status: None,
                error: Some(msg),
            },
            Vec::new(),
        ),
        Err(FetchFailure::Error { status, message }) => (
            RuleCheckEngineStatus {
                engine,
                label: engine.label().into(),
                endpoint: endpoint.into(),
                state: RuleCheckEngineState::Error,
                rule_count: 0,
                http_status: status,
                error: Some(message),
            },
            Vec::new(),
        ),
    }
}

fn extract_backend_error(body: &[u8]) -> Option<String> {
    let val = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    val.get("message")
        .and_then(|v| v.as_str())
        .map(sanitize_relay_text)
        .filter(|s| !s.is_empty())
}

async fn fetch_backend_json(port: u16, path: &str) -> Result<(u16, Vec<u8>), FetchFailure> {
    fetch_backend_request(port, "GET", path, None).await
}

async fn fetch_backend_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>), FetchFailure> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(&addr))
        .await
        .map_err(|_| FetchFailure::Offline(format!("连接后端 {addr} 超时")))?
        .map_err(|e| FetchFailure::Offline(format!("后端未运行或无法连接 ({addr})：{}", sanitize_relay_text(&e.to_string()))))?;

    let mut req_bytes = Vec::with_capacity(256 + body.map_or(0, <[u8]>::len));
    if let Some(payload) = body {
        req_bytes.extend_from_slice(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .as_bytes(),
        );
        req_bytes.extend_from_slice(payload);
    } else {
        req_bytes.extend_from_slice(
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n").as_bytes(),
        );
    }
    tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(&req_bytes))
        .await
        .map_err(|_| FetchFailure::Error { status: None, message: "向后端发送请求超时".into() })?
        .map_err(|e| FetchFailure::Error { status: None, message: format!("向后端发送请求失败：{}", sanitize_relay_text(&e.to_string())) })?;

    let mut raw = Vec::with_capacity(4096);
    tokio::time::timeout(READ_TIMEOUT, (&mut stream).take((MAX_HTTP_BYTES + 1) as u64).read_to_end(&mut raw))
        .await
        .map_err(|_| FetchFailure::Error { status: None, message: "等待后端规则目录响应超时".into() })?
        .map_err(|e| FetchFailure::Error { status: None, message: format!("读取后端响应失败：{}", sanitize_relay_text(&e.to_string())) })?;

    if raw.len() > MAX_HTTP_BYTES {
        return Err(FetchFailure::Error {
            status: None,
            message: format!("后端规则目录响应超过 {} MiB 上限", MAX_HTTP_BYTES / (1024 * 1024)),
        });
    }

    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut parsed = httparse::Response::new(&mut headers);
    let body_start = match parsed.parse(&raw) {
        Ok(httparse::Status::Complete(n)) => n,
        _ => {
            return Err(FetchFailure::Error {
                status: None,
                message: "后端返回了无法解析的 HTTP 响应".into(),
            });
        }
    };
    let status = parsed.code.unwrap_or(500);
    let is_chunked = parsed
        .headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding") && String::from_utf8_lossy(h.value).to_ascii_lowercase().contains("chunked"));
    let slice = &raw[body_start..];
    let decoded = if is_chunked {
        decode_chunked(slice).map_err(|e| FetchFailure::Error {
            status: Some(status),
            message: format!("解码后端分块响应失败：{e}"),
        })?
    } else {
        slice.to_vec()
    };
    Ok((status, decoded))
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err("missing chunk size CRLF");
        };
        let size_line = std::str::from_utf8(&input[..pos]).map_err(|_| "invalid chunk header utf8")?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let len = usize::from_str_radix(size_hex, 16).map_err(|_| "invalid chunk size hex")?;
        input = &input[pos + 2..];
        if len == 0 {
            break;
        }
        if out.len().checked_add(len).is_none_or(|n| n > MAX_HTTP_BYTES) {
            return Err("chunked payload too large");
        }
        let need = len.checked_add(2).ok_or("chunk size overflow")?;
        if input.len() < need {
            return Err("truncated chunk payload");
        }
        out.extend_from_slice(&input[..len]);
        if &input[len..len + 2] != b"\r\n" {
            return Err("missing chunk terminator CRLF");
        }
        input = &input[need..];
    }
    Ok(out)
}

pub(crate) fn mock_overview(site: &Site) -> RuleCheckOverviewReply {
    if let Some(snap) = site.stack() {
        if snap.first_run {
            let target = BackendProbeTarget::Disabled { reason: "站点尚未配置，规则目录不可用".into() };
            return build_overview_reply(
                &target,
                synth_engines(RuleCheckEngineState::Disabled, "站点尚未配置，规则目录不可用"),
                RuleCheckConfigSummary::default(),
            );
        }
        let svc = snap.services.iter().find(|s| s.svc == SvcName::Backend);
        if svc.is_some_and(|s| !s.enabled) {
            let target = BackendProbeTarget::Disabled { reason: "后端服务已禁用，规则目录不可用".into() };
            return build_overview_reply(
                &target,
                synth_engines(RuleCheckEngineState::Disabled, "后端服务已禁用，规则目录不可用"),
                RuleCheckConfigSummary::default(),
            );
        }
        if !snap.backend_ok() {
            let port = svc.map(|s| s.port).filter(|&p| p > 0).or(Some(stackcfg::DEFAULT_PORTS[1]));
            let reason = svc
                .map(|s| sanitize_relay_text(&s.reason))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "后端未运行".into());
            let target = BackendProbeTarget::Offline { port, reason: reason.clone() };
            return build_overview_reply(&target, synth_engines(RuleCheckEngineState::Offline, &reason), RuleCheckConfigSummary::default());
        }
    }
    let mut reply: RuleCheckOverviewReply = serde_json::from_str(proto::fixtures::RULE_CHECK_OVERVIEW).unwrap_or_default();
    reply.schema = proto::SCHEMA;
    reply.agent_version = AGENT_VERSION.into();
    reply.at = timefmt::now_iso();
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{ServiceState, StackState};
    use proto::{ReasonCode, SvcState, Urls};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deploy-agent-rule-check-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn spawn_mock_backend(mode: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                    let (status, body, chunked) = match (mode, path) {
                        ("all_ok", "/api/v1/rule-check/rules") => (
                            200,
                            r#"[{"id":"layout-001","issue":178,"discipline":"布置","title":"净距","requirement":">=100","threshold_mm":100.0,"unit":"mm","precise_refinable":true,"relation":{"kind":"exact","peer_id":"layout-002","is_secondary":false,"note":"等价"}}]"#,
                            false,
                        ),
                        ("all_ok", "/api/v1/rule-check/bran/rules") => (
                            200,
                            r#"[{"id":"hyd-007","issue":320,"discipline":"水工","title":"直管段","requirement":"按外径对照表","unit":"mm"}]"#,
                            true,
                        ),
                        ("all_ok", "/api/v1/rule-check/rooms/rules") => (
                            200,
                            r#"[{"id":"elec-b22","issue":250,"discipline":"电气","title":"通道","requirement":">=2300","unit":"mm"}]"#,
                            false,
                        ),
                        ("all_ok", "/api/v1/rule-check/attrs/rules") => (
                            200,
                            r#"[{"id":"elec-042","issue":282,"discipline":"电气","title":"火灾分区","requirement":"红色高亮","unit":"mm"}]"#,
                            false,
                        ),
                        ("partial", "/api/v1/rule-check/rules") => (
                            200,
                            r#"[{"id":"layout-001","issue":178,"discipline":"布置","title":"净距","requirement":">=100","threshold_mm":100.0,"unit":"mm","precise_refinable":true}]"#,
                            false,
                        ),
                        ("partial", "/api/v1/rule-check/attrs/rules") => (404, r#"{"error":"not_found","message":"missing"}"#, false),
                        ("partial", _) => (200, "[]", false),
                        _ => (404, "{}", false),
                    };
                    let resp = if chunked {
                        let chunk = format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len());
                        format!("HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{chunk}")
                    } else {
                        format!("HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (port, handle)
    }

    #[tokio::test]
    async fn fetch_all_four_engines_and_normalize_fields() {
        let (port, handle) = spawn_mock_backend("all_ok").await;
        let target = BackendProbeTarget::Ready { port };
        let results = vec![
            fetch_engine(RuleCheckEngineKind::Spatial, port).await,
            fetch_engine(RuleCheckEngineKind::Bran, port).await,
            fetch_engine(RuleCheckEngineKind::Rooms, port).await,
            fetch_engine(RuleCheckEngineKind::Attrs, port).await,
        ];
        let reply = build_overview_reply(&target, results, RuleCheckConfigSummary::default());
        handle.abort();

        assert_eq!(reply.ready_engines, 4);
        assert_eq!(reply.total_rules, 4);
        assert!(reply.backend_reachable);
        assert_eq!(reply.config.backend_supports_config, Some(true));
        assert_eq!(reply.rules[0].threshold_mm, Some(100.0));
        assert_eq!(reply.rules[0].precise_refinable, Some(true));
        assert_eq!(reply.engines[0].http_status, Some(200));
        assert_eq!(reply.rules[0].relation.as_ref().map(|r| r.peer_id.as_str()), Some("layout-002"));
        assert_eq!(reply.rules[1].engine, RuleCheckEngineKind::Bran);
    }

    #[tokio::test]
    async fn partial_legacy_backend_marks_404_as_unsupported_and_detects_missing_config_support() {
        let (port, handle) = spawn_mock_backend("partial").await;
        let target = BackendProbeTarget::Ready { port };
        let results = vec![
            fetch_engine(RuleCheckEngineKind::Spatial, port).await,
            fetch_engine(RuleCheckEngineKind::Bran, port).await,
            fetch_engine(RuleCheckEngineKind::Rooms, port).await,
            fetch_engine(RuleCheckEngineKind::Attrs, port).await,
        ];
        let reply = build_overview_reply(&target, results, RuleCheckConfigSummary::default());
        handle.abort();

        assert_eq!(reply.ready_engines, 3);
        assert_eq!(reply.total_rules, 1);
        assert!(reply.backend_reachable);
        assert_eq!(reply.config.backend_supports_config, Some(true));
        assert_eq!(reply.engines[3].state, RuleCheckEngineState::Unsupported);
        assert_eq!(reply.engines[3].http_status, Some(404));

        // 模拟老版 gen-model（无 precise_refinable 与 relation 字段）
        let legacy_rows = vec![RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Spatial,
            id: "layout-001".into(),
            issue: 178,
            discipline: "布置".into(),
            title: "净距".into(),
            requirement: ">=100".into(),
            unit: "mm".into(),
            threshold_mm: Some(100.0),
            precise_refinable: None,
            relation: None,
        }];
        let legacy_status = RuleCheckEngineStatus {
            engine: RuleCheckEngineKind::Spatial,
            label: "空间净距".into(),
            endpoint: "/api/v1/rule-check/rules".into(),
            state: RuleCheckEngineState::Ok,
            rule_count: 1,
            http_status: Some(200),
            error: None,
        };
        let legacy_reply = build_overview_reply(&target, vec![(legacy_status, legacy_rows)], RuleCheckConfigSummary::default());
        assert_eq!(legacy_reply.config.backend_supports_config, Some(false));
    }

    #[tokio::test]
    async fn offline_port_reports_offline_and_preserves_config() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_port = listener.local_addr().unwrap().port();
        drop(listener);

        let target = BackendProbeTarget::Offline {
            port: Some(unused_port),
            reason: "未连接".into(),
        };
        let cfg = RuleCheckConfigSummary {
            state: RuleCheckConfigState::DefaultOnly,
            ..Default::default()
        };
        let results = vec![
            fetch_engine(RuleCheckEngineKind::Spatial, unused_port).await,
            fetch_engine(RuleCheckEngineKind::Bran, unused_port).await,
            fetch_engine(RuleCheckEngineKind::Rooms, unused_port).await,
            fetch_engine(RuleCheckEngineKind::Attrs, unused_port).await,
        ];
        let reply = build_overview_reply(&target, results, cfg);
        assert_eq!(reply.ready_engines, 0);
        assert!(!reply.backend_reachable);
        assert!(reply.config.backend_supports_config.is_none());
        assert!(reply.engines.iter().all(|e| e.state == RuleCheckEngineState::Offline));
        assert_eq!(reply.config.state, RuleCheckConfigState::DefaultOnly);
    }

    #[test]
    fn rule_check_config_precedence_coercion_and_sanitized_errors() {
        let root = temp_dir("cfg");
        let work = root.join("work").join("backend");
        let db_dir = root.join("custom_db");
        let res_dir = work.join("resource");
        std::fs::create_dir_all(&db_dir).unwrap();
        std::fs::create_dir_all(&res_dir).unwrap();

        std::fs::write(root.join("rule_check.toml"), "[rooms]\nelectrical_room_numbers = [\"WRONG\"]\n").unwrap();
        let empty = inspect_rule_check_config(&work, None, None);
        assert_eq!(empty.state, RuleCheckConfigState::DefaultOnly);
        assert!(empty.active_path.is_none());

        std::fs::write(res_dir.join("rule_check.toml"), "[scope_naming]\nelectrical_site_keywords = []\n[unrelated_secret_section]\nfoo = 1\n").unwrap();
        let from_res = inspect_rule_check_config(&work, None, None);
        assert_eq!(from_res.state, RuleCheckConfigState::Loaded);
        assert_eq!(from_res.sections, vec!["scope_naming".to_string()], "只列出规范配置节，不泄漏无关段名");
        assert_eq!(
            from_res.scope_naming_summary.as_ref().unwrap().electrical_site_keywords,
            Some(Vec::<String>::new()),
            "显式空数组应区别于 None（未配置）"
        );
        assert!(from_res.scope_naming_summary.as_ref().unwrap().instrument_site_keywords.is_none());

        // 宽松强转（数字 / 数字字符串）与全部 11 个 [rooms] + 5 个 [scope_naming] 键覆盖校验
        std::fs::write(
            work.join("rule_check.toml"),
            r#"
[rooms]
cabinet_row_gap_max_mm = "250"
cabinet_row_depth_tol_mm = 420
electrical_room_numbers = [512, "1N0304"]
electrical_room_keywords = ["配电室"]
cabinet_name_suffixes = ["RD"]
battery_name_keywords = ["BT"]
transformer_name_suffixes = ["TR"]
exit_min_spacing_mm = 6500
exit_2_room_len_mm = 7500
exit_3_room_len_mm = 65000
door_search_margin_mm = "550"

[scope_naming]
instrument_site_keywords = ["INSTHB"]
instrument_tubing_zone_keywords = ["ITUB"]
instrument_device_zone_keywords = ["INST"]
electrical_site_keywords = ["ELECHB"]
small_box_zone_keywords = ["YK"]
"#,
        )
        .unwrap();
        let from_work = inspect_rule_check_config(&work, None, None);
        assert_eq!(from_work.state, RuleCheckConfigState::Loaded);
        let rs = from_work.rooms_summary.as_ref().unwrap();
        assert_eq!(rs.electrical_room_numbers, Some(vec!["512".into(), "1N0304".into()]));
        assert_eq!(rs.cabinet_row_gap_max_mm, Some(250.0));
        assert_eq!(rs.cabinet_row_depth_tol_mm, Some(420.0));
        assert_eq!(rs.exit_min_spacing_mm, Some(6500.0));
        assert_eq!(rs.exit_2_room_len_mm, Some(7500.0));
        assert_eq!(rs.exit_3_room_len_mm, Some(65000.0));
        assert_eq!(rs.door_search_margin_mm, Some(550.0));
        let rs_val = serde_json::to_value(rs).unwrap();
        for (k, v) in rs_val.as_object().unwrap() {
            assert!(!v.is_null(), "[rooms].{k} 应全量解析非空");
        }
        let sn = from_work.scope_naming_summary.as_ref().unwrap();
        assert_eq!(sn.small_box_zone_keywords, Some(vec!["YK".into()]));
        let sn_val = serde_json::to_value(sn).unwrap();
        for (k, v) in sn_val.as_object().unwrap() {
            assert!(!v.is_null(), "[scope_naming].{k} 应全量解析非空");
        }

        let db_opt = db_dir.join("DbOption.toml");
        std::fs::write(db_dir.join("rule_check.toml"), "[rooms]\nelectrical_room_numbers = [\"R999\"]\n").unwrap();
        let from_db = inspect_rule_check_config(&work, None, Some(db_opt.to_str().unwrap()));
        assert_eq!(from_db.rooms_summary.as_ref().unwrap().electrical_room_numbers, Some(vec!["R999".into()]));

        let missing = inspect_rule_check_config(&work, Some("does_not_exist.toml"), Some(db_opt.to_str().unwrap()));
        assert_eq!(missing.state, RuleCheckConfigState::MissingExplicit);
        assert!(missing.explicit);
        assert!(missing.active_path.is_none());
        assert!(!missing.candidates[0].active, "不存在的文件不得标为生效");

        let bad_toml = root.join("bad.toml");
        std::fs::write(&bad_toml, "secret_line = \"DO_NOT_ECHO\"\nbroken = [").unwrap();
        let parse_err = inspect_rule_check_config(&work, Some(bad_toml.to_str().unwrap()), None);
        assert_eq!(parse_err.state, RuleCheckConfigState::ParseError);
        assert!(parse_err.active_path.is_none());
        assert!(!parse_err.candidates[0].active);
        let warn = parse_err.warning.unwrap();
        assert!(warn.contains("bad.toml"), "失败告警应指明出错文件路径：{warn}");
        assert!(!warn.contains("DO_NOT_ECHO") && !warn.contains("broken = ["), "错误摘要不回传源码原文：{warn}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_backend_work_and_env_ignores_host_env_and_respects_platform_case_policy() {
        let root = temp_dir("env-tbl");
        let (default_work, exp_none, db_none) = read_backend_work_and_env_from_table(&root, None);
        assert_eq!(default_work, root.join("work").join("backend"));
        assert!(exp_none.is_none());
        assert_eq!(db_none.unwrap(), root.join("work").join("backend").join("DbOption.toml").display().to_string());

        let tbl: toml::Table = r#"
[backend]
work_dir = "custom_be"
[backend.env]
RULE_CHECK_CONFIG = "custom/rules.toml"
DB_OPTION_FILE = "D:/cfg/DbOption.toml"
SECRET_API_KEY = "must_not_leak"
"#
        .parse()
        .unwrap();
        let (work, exp, db) = read_backend_work_and_env_from_table(&root, Some(&tbl));
        assert_eq!(work, root.join("custom_be"));
        assert_eq!(exp.as_deref(), Some("custom/rules.toml"));
        assert_eq!(db.as_deref(), Some("D:/cfg/DbOption.toml"));

        let lower_tbl: toml::Table = r#"
[backend]
[backend.env]
rule_check_config = "lower/rules.toml"
"#
        .parse()
        .unwrap();
        let (_, lower_exp, _) = read_backend_work_and_env_from_table(&root, Some(&lower_tbl));
        if cfg!(windows) {
            assert_eq!(lower_exp.as_deref(), Some("lower/rules.toml"));
        } else {
            assert!(lower_exp.is_none());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_backend_target_avoids_blind_8022_and_foreign_listeners() {
        assert!(matches!(resolve_backend_target_from_toml(None, None), BackendProbeTarget::Disabled { .. }));

        let no_be: toml::Table = "[project]\nname = \"A\"\n".parse().unwrap();
        assert!(matches!(resolve_backend_target_from_toml(Some(&no_be), None), BackendProbeTarget::Disabled { .. }));

        let be_default_port: toml::Table = "[backend]\nwork_dir = \"work/backend\"\n".parse().unwrap();
        assert!(matches!(
            resolve_backend_target_from_toml(Some(&be_default_port), None),
            BackendProbeTarget::Offline { port: Some(8022), .. }
        ));

        let be_off: toml::Table = "[backend]\nenabled = false\nport = 8025\n".parse().unwrap();
        assert!(matches!(resolve_backend_target_from_toml(Some(&be_off), None), BackendProbeTarget::Disabled { .. }));

        let make_snap = |first_run: bool, enabled: bool, state: SvcState, port: u16, ours: bool| StackState {
            generated_at: std::time::SystemTime::now(),
            elapsed_ms: 0,
            stack_version: String::new(),
            first_run,
            name: String::new(),
            root: String::new(),
            project: None,
            urls: Urls { frontend: String::new(), backend: String::new(), ops: String::new(), rs_server: String::new() },
            lock: Default::default(),
            backend: None,
            backend_config_generated: !first_run,
            drift: Vec::new(),
            guard: Default::default(),
            backend_exe_note: String::new(),
            services: vec![ServiceState {
                svc: SvcName::Backend,
                enabled,
                state,
                reason_code: ReasonCode::None,
                reason: if state == SvcState::Ok { String::new() } else { "未启动或被占用".into() },
                checked: String::new(),
                next: String::new(),
                port,
                pid: if state == SvcState::Ok { 1 } else { 0 },
                ours,
                started_at: None,
                version: String::new(),
                log: String::new(),
            }],
        };

        // 关键 P2-1：真实驱动即使在 first_run=true 时也会塞入 port=8022 / enabled=true 的后端服务行，此时必须按未配置 Disabled 处理。
        let first_run_snap = make_snap(true, true, SvcState::Stopped, 8022, false);
        assert!(matches!(
            resolve_backend_target_from_toml(None, Some(&first_run_snap)),
            BackendProbeTarget::Disabled { .. }
        ));
        assert!(matches!(
            resolve_backend_target_from_toml(Some(&be_default_port), Some(&first_run_snap)),
            BackendProbeTarget::Disabled { .. }
        ));

        // 端口被外部程序占用（PortTaken / Stopped）：不探测端口，直接 Offline
        let port_taken_snap = make_snap(false, true, SvcState::Bad, 18022, false);
        assert!(matches!(
            resolve_backend_target_from_toml(Some(&be_default_port), Some(&port_taken_snap)),
            BackendProbeTarget::Offline { port: Some(18022), .. }
        ));

        let ok_snap = make_snap(false, true, SvcState::Ok, 18022, true);
        assert_eq!(
            resolve_backend_target_from_toml(Some(&be_default_port), Some(&ok_snap)),
            BackendProbeTarget::Ready { port: 18022 }
        );
    }

    #[test]
    fn decode_chunked_rejects_malformed_truncated_and_overflow() {
        assert_eq!(decode_chunked(b"5\r\nhello\r\n0\r\n\r\n").unwrap(), b"hello");
        assert_eq!(decode_chunked(b"ffffffffffffffff\r\n"), Err("chunked payload too large"));
        assert_eq!(decode_chunked(b"zzzz\r\n"), Err("invalid chunk size hex"));
        assert_eq!(decode_chunked(b"5\r\nhel"), Err("truncated chunk payload"));
        assert_eq!(decode_chunked(b"5\r\nhelloXX"), Err("missing chunk terminator CRLF"));
    }

    #[test]
    fn route_method_allow_checks() {
        assert_eq!(method_allow(&["v1", "rule-check", "overview"]), Some("GET"));
        assert_eq!(method_allow(&["v1", "rule-check", "other"]), None);
    }

    #[test]
    fn resolve_backend_target_from_snapshot_preserves_port_on_timeout_unless_disabled() {
        let make_snap = |first_run: bool, enabled: bool, state: SvcState, port: u16| StackState {
            generated_at: std::time::SystemTime::now(),
            elapsed_ms: 0,
            stack_version: String::new(),
            first_run,
            name: String::new(),
            root: String::new(),
            project: None,
            urls: Urls { frontend: String::new(), backend: String::new(), ops: String::new(), rs_server: String::new() },
            lock: Default::default(),
            backend: None,
            backend_config_generated: !first_run,
            drift: Vec::new(),
            guard: Default::default(),
            backend_exe_note: String::new(),
            services: vec![ServiceState {
                svc: SvcName::Backend,
                enabled,
                state,
                reason_code: ReasonCode::None,
                reason: String::new(),
                checked: String::new(),
                next: String::new(),
                port,
                pid: 1,
                ours: true,
                started_at: None,
                version: String::new(),
                log: String::new(),
            }],
        };

        let ok_snap = make_snap(false, true, SvcState::Ok, 18022);
        assert_eq!(
            resolve_backend_target_from_snapshot(Some(&ok_snap), "读取站点配置超时（路径可能不可达）"),
            BackendProbeTarget::Offline {
                port: Some(18022),
                reason: "读取站点配置超时（路径可能不可达）".into(),
            }
        );
        let first_run_snap = make_snap(true, true, SvcState::Ok, 8022);
        assert!(matches!(
            resolve_backend_target_from_snapshot(Some(&first_run_snap), "timeout"),
            BackendProbeTarget::Disabled { .. }
        ));
        let disabled_snap = make_snap(false, false, SvcState::Stopped, 8022);
        assert!(matches!(
            resolve_backend_target_from_snapshot(Some(&disabled_snap), "timeout"),
            BackendProbeTarget::Disabled { .. }
        ));
    }

    #[test]
    fn build_overview_reply_marks_unsupported_spatial_as_legacy_backend() {
        let target = BackendProbeTarget::Ready { port: 8022 };
        let results = vec![
            (
                RuleCheckEngineStatus {
                    engine: RuleCheckEngineKind::Spatial,
                    label: "空间净距".into(),
                    endpoint: "/api/v1/rule-check/rules".into(),
                    state: RuleCheckEngineState::Unsupported,
                    rule_count: 0,
                    http_status: Some(404),
                    error: Some("HTTP 404".into()),
                },
                Vec::new(),
            ),
            (
                RuleCheckEngineStatus {
                    engine: RuleCheckEngineKind::Bran,
                    label: "BRAN 拓扑".into(),
                    endpoint: "/api/v1/rule-check/bran/rules".into(),
                    state: RuleCheckEngineState::Ok,
                    rule_count: 0,
                    http_status: Some(200),
                    error: None,
                },
                Vec::new(),
            ),
        ];
        let reply = build_overview_reply(&target, results, RuleCheckConfigSummary::default());
        assert_eq!(reply.config.backend_supports_config, Some(false));
    }
}
