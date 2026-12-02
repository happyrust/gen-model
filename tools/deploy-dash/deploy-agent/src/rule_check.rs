//! `GET /v1/rule-check/overview`：只读汇聚当前站点的规范校验引擎目录（4 条后端目录接口）、
//! `rule_check.toml` 外置规则配置发现与解析状态，以及后端/配置就绪度。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use deploy_dash_proto as proto;
use proto::{
    ErrorBody, RuleCheckCandidatePath, RuleCheckCatalogRow, RuleCheckConfigState, RuleCheckConfigSummary, RuleCheckEngineKind, RuleCheckEngineState, RuleCheckEngineStatus,
    RuleCheckOverviewReply, RuleCheckRelation, RuleCheckRoomsConfigSummary, RuleCheckScopeNamingSummary, SvcName, error_code as code,
};
use serde::Deserialize;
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

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    match segs {
        ["v1", "rule-check", "overview"] => Some("GET"),
        _ => None,
    }
}

pub(crate) async fn handle(_sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", ["v1", "rule-check", "overview"]) => {
            if site.mock {
                json(200, &mock_overview())
            } else {
                json(200, &real_overview(site).await)
            }
        }
        (_, s) => match method_allow(s) {
            Some(allow) => err(405, code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
            None => err(404, code::NOT_FOUND, "没有这个端点"),
        },
    }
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

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawRoomsToml {
    electrical_room_numbers: Vec<String>,
    electrical_room_keywords: Vec<String>,
    cabinet_name_suffixes: Vec<String>,
    battery_name_keywords: Vec<String>,
    transformer_name_suffixes: Vec<String>,
    cabinet_row_gap_max_mm: Option<f64>,
    exit_min_spacing_mm: Option<f64>,
    exit_2_room_len_mm: Option<f64>,
    exit_3_room_len_mm: Option<f64>,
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
            exit_min_spacing_mm: r.exit_min_spacing_mm,
            exit_2_room_len_mm: r.exit_2_room_len_mm,
            exit_3_room_len_mm: r.exit_3_room_len_mm,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawScopeNamingToml {
    instrument_site_keywords: Vec<String>,
    instrument_tubing_zone_keywords: Vec<String>,
    instrument_device_zone_keywords: Vec<String>,
    electrical_site_keywords: Vec<String>,
    small_box_zone_keywords: Vec<String>,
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
struct BackendTarget {
    enabled: bool,
    port: Option<u16>,
}

fn resolve_backend_target(site: &Site) -> BackendTarget {
    if let Some(stack) = site.stack()
        && let Some(svc) = stack.services.iter().find(|s| s.svc == SvcName::Backend)
    {
        return BackendTarget {
            enabled: svc.enabled,
            port: svc.enabled.then(|| if svc.port > 0 { svc.port } else { stackcfg::DEFAULT_PORTS[1] }),
        };
    }
    let toml_path = site_paths::stack_toml(site.root());
    if let Some(tbl) = stackcfg::read_toml_file(&toml_path) {
        let sec = tbl.get("backend").and_then(|v| v.as_table());
        let explicit_off = sec.and_then(|s| s.get("enabled")).and_then(|v| v.as_bool()) == Some(false);
        let enabled = !explicit_off;
        let port = if enabled {
            let p = sec
                .and_then(|s| s.get("port"))
                .and_then(|v| v.as_integer())
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p > 0)
                .unwrap_or(stackcfg::DEFAULT_PORTS[1]);
            Some(p)
        } else {
            None
        };
        return BackendTarget { enabled, port };
    }
    BackendTarget {
        enabled: true,
        port: Some(stackcfg::DEFAULT_PORTS[1]),
    }
}

fn read_backend_work_and_env(root: &Path) -> (PathBuf, Option<String>, Option<String>) {
    let stack_toml = site_paths::stack_toml(root);
    let Some(tbl) = stackcfg::read_toml_file(&stack_toml) else {
        let env_cfg = std::env::var("RULE_CHECK_CONFIG").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let env_db = std::env::var("DB_OPTION_FILE").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        return (root.join("work").join("backend"), env_cfg, env_db);
    };
    let backend = tbl.get("backend").and_then(|v| v.as_table());
    let work_dir = backend
        .map(|b| stackcfg::text(b.get("work_dir")))
        .filter(|s| !s.trim().is_empty())
        .map(|s| stackcfg::resolve_cfg_path(root, s.trim()))
        .unwrap_or_else(|| root.join("work").join("backend"));
    let env_tbl = backend.and_then(|b| b.get("env")).and_then(|v| v.as_table());
    // 只读 RULE_CHECK_CONFIG 与 DB_OPTION_FILE 两个路径键；不读取或暴露其他环境变量。
    let stack_cfg = env_tbl
        .map(|e| stackcfg::text(e.get("RULE_CHECK_CONFIG")))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let stack_db = env_tbl
        .map(|e| stackcfg::text(e.get("DB_OPTION_FILE")))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let explicit_cfg = stack_cfg.or_else(|| std::env::var("RULE_CHECK_CONFIG").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    let db_opt = stack_db.or_else(|| std::env::var("DB_OPTION_FILE").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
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

    if let Some(exp) = explicit_env.map(str::trim).filter(|s| !s.is_empty()) {
        let p = stackcfg::resolve_cfg_path(work_dir, exp);
        push_unique_candidate(&mut raw_candidates, &mut seen, "RULE_CHECK_CONFIG", p.clone());
        let exists = p.is_file();
        let candidates = vec![RuleCheckCandidatePath {
            source: "RULE_CHECK_CONFIG".into(),
            path: p.display().to_string(),
            exists,
            active: true,
        }];
        if !exists {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::MissingExplicit,
                explicit: true,
                active_path: Some(p.display().to_string()),
                candidates,
                warning: Some(format!("显式指定的 RULE_CHECK_CONFIG 文件不存在：{}", p.display())),
                ..Default::default()
            };
        }
        return parse_rule_check_toml(&p, true, candidates);
    }

    if let Some(raw_db) = db_option_file.map(str::trim).filter(|s| !s.is_empty()) {
        let db_path = stackcfg::resolve_cfg_path(work_dir, raw_db);
        if let Some(dir) = db_path.parent().filter(|d| !d.as_os_str().is_empty()) {
            push_unique_candidate(&mut raw_candidates, &mut seen, "dirname(DB_OPTION_FILE)", dir.join("rule_check.toml"));
        }
    } else {
        let default_db = work_dir.join("DbOption.toml");
        if default_db.is_file() {
            push_unique_candidate(&mut raw_candidates, &mut seen, "work_dir(DbOption.toml)", work_dir.join("rule_check.toml"));
        }
    }
    push_unique_candidate(&mut raw_candidates, &mut seen, "backend_work_dir", work_dir.join("rule_check.toml"));
    push_unique_candidate(&mut raw_candidates, &mut seen, "backend_resource", work_dir.join("resource").join("rule_check.toml"));

    let mut active_idx: Option<usize> = None;
    let mut candidates: Vec<RuleCheckCandidatePath> = raw_candidates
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
        // 只保留候选列表，不再重复改 active
        return parse_rule_check_toml(&active_path, false, std::mem::take(&mut candidates));
    }

    RuleCheckConfigSummary {
        state: RuleCheckConfigState::DefaultOnly,
        explicit: false,
        active_path: None,
        candidates,
        sections: Vec::new(),
        warning: None,
        rooms_configured: false,
        rooms_summary: None,
        scope_naming_configured: false,
        scope_naming_summary: None,
    }
}

fn parse_rule_check_toml(path: &Path, explicit: bool, candidates: Vec<RuleCheckCandidatePath>) -> RuleCheckConfigSummary {
    let active_display = path.display().to_string();
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                explicit,
                active_path: Some(active_display),
                candidates,
                warning: Some(format!("读取配置文件元数据失败：{e}")),
                ..Default::default()
            };
        }
    };
    if meta.len() > MAX_TOML_BYTES {
        return RuleCheckConfigSummary {
            state: RuleCheckConfigState::ParseError,
            explicit,
            active_path: Some(active_display),
            candidates,
            warning: Some(format!("rule_check.toml 超过 {} KiB 上限（当前 {} 字节）", MAX_TOML_BYTES / 1024, meta.len())),
            ..Default::default()
        };
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            return RuleCheckConfigSummary {
                state: RuleCheckConfigState::ParseError,
                explicit,
                active_path: Some(active_display),
                candidates,
                warning: Some(format!("读取 rule_check.toml 失败：{e}")),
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
                active_path: Some(active_display),
                candidates,
                warning: Some(format!("rule_check.toml TOML 解析失败：{e}")),
                ..Default::default()
            };
        }
    };

    let mut sections: Vec<String> = table.keys().cloned().collect();
    sections.sort();

    let rooms_val = table.get("rooms").cloned();
    let rooms_configured = rooms_val.is_some();
    let mut warnings: Vec<String> = Vec::new();
    let rooms_summary = rooms_val.and_then(|v| match v.try_into::<RawRoomsToml>() {
        Ok(parsed) => Some(RuleCheckRoomsConfigSummary::from(parsed)),
        Err(e) => {
            warnings.push(format!("[rooms] 解析失败：{e}"));
            None
        }
    });

    let scope_val = table.get("scope_naming").cloned();
    let scope_naming_configured = scope_val.is_some();
    let scope_naming_summary = scope_val.and_then(|v| match v.try_into::<RawScopeNamingToml>() {
        Ok(parsed) => Some(RuleCheckScopeNamingSummary::from(parsed)),
        Err(e) => {
            warnings.push(format!("[scope_naming] 解析失败：{e}"));
            None
        }
    });

    let state = if warnings.is_empty() { RuleCheckConfigState::Loaded } else { RuleCheckConfigState::ParseError };
    let warning = if warnings.is_empty() { None } else { Some(warnings.join("；")) };

    RuleCheckConfigSummary {
        state,
        explicit,
        active_path: Some(active_display),
        candidates,
        sections,
        warning,
        rooms_configured,
        rooms_summary,
        scope_naming_configured,
        scope_naming_summary,
    }
}

async fn real_overview(site: &Arc<Site>) -> RuleCheckOverviewReply {
    let target = resolve_backend_target(site);
    let root = site.root().to_path_buf();

    let config_fut = tokio::task::spawn_blocking(move || {
        let (work_dir, explicit_cfg, db_opt) = read_backend_work_and_env(&root);
        inspect_rule_check_config(&work_dir, explicit_cfg.as_deref(), db_opt.as_deref())
    });

    let engines_fut = async {
        if !target.enabled {
            return disabled_engines("后端服务已禁用");
        }
        let Some(port) = target.port else {
            return disabled_engines("后端服务未配置端口");
        };
        let (spatial, bran, rooms, attrs) = tokio::join!(
            fetch_engine(RuleCheckEngineKind::Spatial, port),
            fetch_engine(RuleCheckEngineKind::Bran, port),
            fetch_engine(RuleCheckEngineKind::Rooms, port),
            fetch_engine(RuleCheckEngineKind::Attrs, port),
        );
        vec![spatial, bran, rooms, attrs]
    };

    let (config_res, results) = tokio::join!(config_fut, engines_fut);
    let config = config_res.unwrap_or_else(|e| RuleCheckConfigSummary {
        state: RuleCheckConfigState::ParseError,
        warning: Some(format!("读取 rule_check.toml 任务异常：{e}")),
        ..Default::default()
    });

    build_overview_reply(target, results, config)
}

fn disabled_engines(reason: &str) -> Vec<(RuleCheckEngineStatus, Vec<RuleCheckCatalogRow>)> {
    RuleCheckEngineKind::ALL
        .into_iter()
        .map(|engine| {
            (
                RuleCheckEngineStatus {
                    engine,
                    label: engine.label().into(),
                    endpoint: engine.endpoint().into(),
                    state: RuleCheckEngineState::Disabled,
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
    target: BackendTarget,
    results: Vec<(RuleCheckEngineStatus, Vec<RuleCheckCatalogRow>)>,
    config: RuleCheckConfigSummary,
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
    RuleCheckOverviewReply {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        at: timefmt::now_iso(),
        backend_enabled: target.enabled,
        backend_port: target.port,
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
                    error: Some(format!("规则目录 JSON 解析失败：{e}")),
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn fetch_backend_json(port: u16, path: &str) -> Result<(u16, Vec<u8>), FetchFailure> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(&addr))
        .await
        .map_err(|_| FetchFailure::Offline(format!("连接后端 {addr} 超时")))?
        .map_err(|e| FetchFailure::Offline(format!("后端未运行或无法连接 ({addr})：{e}")))?;

    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n");
    tokio::time::timeout(WRITE_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| FetchFailure::Error { status: None, message: "向后端发送请求超时".into() })?
        .map_err(|e| FetchFailure::Error { status: None, message: format!("向后端发送请求失败：{e}") })?;

    let mut raw = Vec::with_capacity(4096);
    tokio::time::timeout(READ_TIMEOUT, (&mut stream).take((MAX_HTTP_BYTES + 1) as u64).read_to_end(&mut raw))
        .await
        .map_err(|_| FetchFailure::Error { status: None, message: "等待后端规则目录响应超时".into() })?
        .map_err(|e| FetchFailure::Error { status: None, message: format!("读取后端响应失败：{e}") })?;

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
        if input.len() < len + 2 {
            return Err("truncated chunk payload");
        }
        if out.len().saturating_add(len) > MAX_HTTP_BYTES {
            return Err("chunked payload too large");
        }
        out.extend_from_slice(&input[..len]);
        if &input[len..len + 2] != b"\r\n" {
            return Err("missing chunk terminator CRLF");
        }
        input = &input[len + 2..];
    }
    Ok(out)
}

pub(crate) fn mock_overview() -> RuleCheckOverviewReply {
    let rules = vec![
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Spatial,
            id: "layout-001".into(),
            issue: 201,
            discipline: "布置".into(),
            title: "安全通道净高".into(),
            requirement: "主通道上方结构或管线最低净高应 ≥ 2200 mm".into(),
            unit: "mm".into(),
            threshold_mm: Some(2200.0),
            precise_refinable: Some(true),
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Spatial,
            id: "layout-022".into(),
            issue: 222,
            discipline: "布置".into(),
            title: "双金属温度计操作空间".into(),
            requirement: "仪表表头前方及周围留出维护操作净距 ≥ 300 mm".into(),
            unit: "mm".into(),
            threshold_mm: Some(300.0),
            precise_refinable: Some(true),
            relation: Some(RuleCheckRelation {
                kind: "exact".into(),
                peer_id: "layout-023".into(),
                is_secondary: false,
                note: "与 layout-023 执行器口径完全等价".into(),
            }),
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Spatial,
            id: "hvac-004".into(),
            issue: 288,
            discipline: "暖通".into(),
            title: "风管穿防火分区墙封堵间距".into(),
            requirement: "风管与防火分隔墙开洞周边净距应符合封堵最小尺寸 ≥ 100 mm".into(),
            unit: "mm".into(),
            threshold_mm: Some(100.0),
            precise_refinable: Some(false),
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Bran,
            id: "hyd-007".into(),
            issue: 320,
            discipline: "水工艺".into(),
            title: "阀门前后最小直管段".into(),
            requirement: "调节阀及止回阀上游直管段长度须满足工艺最小倍径要求".into(),
            unit: "mm".into(),
            threshold_mm: None,
            precise_refinable: None,
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Bran,
            id: "inst-024".into(),
            issue: 314,
            discipline: "仪控".into(),
            title: "仪表引压管最小坡度".into(),
            requirement: "仪表引压管段倾斜坡度应满足排液或排气要求（% 坡度）".into(),
            unit: "%".into(),
            threshold_mm: None,
            precise_refinable: None,
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Rooms,
            id: "elec-b22".into(),
            issue: 402,
            discipline: "电气".into(),
            title: "配电室单排柜前操作通道".into(),
            requirement: "低压配电柜单排布置柜前操作通道净宽应 ≥ 1500 mm".into(),
            unit: "mm".into(),
            threshold_mm: Some(1500.0),
            precise_refinable: None,
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Rooms,
            id: "elec-033".into(),
            issue: 415,
            discipline: "电气".into(),
            title: "配电室安全出口数量".into(),
            requirement: "配电室长度 ≥ 7 m 须不少于 2 个出口，≥ 60 m 须不少于 3 个出口".into(),
            unit: "个".into(),
            threshold_mm: None,
            precise_refinable: None,
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Attrs,
            id: "elec-042".into(),
            issue: 442,
            discipline: "电气".into(),
            title: "桥架层序排列规范".into(),
            requirement: "多层桥架自上而下按 MV -> LV -> C -> M 层序布置".into(),
            unit: "mm".into(),
            threshold_mm: None,
            precise_refinable: None,
            relation: None,
        },
        RuleCheckCatalogRow {
            engine: RuleCheckEngineKind::Attrs,
            id: "fire-282".into(),
            issue: 282,
            discipline: "火灾".into(),
            title: "弥散火灾区桥架安全列车隔离".into(),
            requirement: "同一防火分区的冗余安全列车桥架须满足水平或垂直防蔓延间距".into(),
            unit: "mm".into(),
            threshold_mm: None,
            precise_refinable: None,
            relation: None,
        },
    ];

    let engines = vec![
        RuleCheckEngineStatus {
            engine: RuleCheckEngineKind::Spatial,
            label: RuleCheckEngineKind::Spatial.label().into(),
            endpoint: RuleCheckEngineKind::Spatial.endpoint().into(),
            state: RuleCheckEngineState::Ok,
            rule_count: 3,
            http_status: Some(200),
            error: None,
        },
        RuleCheckEngineStatus {
            engine: RuleCheckEngineKind::Bran,
            label: RuleCheckEngineKind::Bran.label().into(),
            endpoint: RuleCheckEngineKind::Bran.endpoint().into(),
            state: RuleCheckEngineState::Ok,
            rule_count: 2,
            http_status: Some(200),
            error: None,
        },
        RuleCheckEngineStatus {
            engine: RuleCheckEngineKind::Rooms,
            label: RuleCheckEngineKind::Rooms.label().into(),
            endpoint: RuleCheckEngineKind::Rooms.endpoint().into(),
            state: RuleCheckEngineState::Ok,
            rule_count: 2,
            http_status: Some(200),
            error: None,
        },
        RuleCheckEngineStatus {
            engine: RuleCheckEngineKind::Attrs,
            label: RuleCheckEngineKind::Attrs.label().into(),
            endpoint: RuleCheckEngineKind::Attrs.endpoint().into(),
            state: RuleCheckEngineState::Ok,
            rule_count: 2,
            http_status: Some(200),
            error: None,
        },
    ];

    RuleCheckOverviewReply {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        at: timefmt::now_iso(),
        backend_enabled: true,
        backend_port: Some(8022),
        backend_reachable: true,
        total_rules: rules.len(),
        ready_engines: 4,
        total_engines: 4,
        engines,
        rules,
        config: RuleCheckConfigSummary {
            state: RuleCheckConfigState::Loaded,
            explicit: false,
            active_path: Some("work/backend/rule_check.toml".into()),
            candidates: vec![
                RuleCheckCandidatePath {
                    source: "dirname(DB_OPTION_FILE)".into(),
                    path: "work/backend/rule_check.toml".into(),
                    exists: true,
                    active: true,
                },
                RuleCheckCandidatePath {
                    source: "backend_resource".into(),
                    path: "work/backend/resource/rule_check.toml".into(),
                    exists: false,
                    active: false,
                },
            ],
            sections: vec!["rooms".into(), "scope_naming".into()],
            warning: None,
            rooms_configured: true,
            rooms_summary: Some(RuleCheckRoomsConfigSummary {
                electrical_room_numbers: vec!["R512".into(), "1N0304".into()],
                electrical_room_keywords: vec!["配电室".into(), "ELEC".into()],
                cabinet_name_suffixes: vec!["RD".into(), "DL".into(), "TB".into()],
                battery_name_keywords: vec!["BT".into()],
                transformer_name_suffixes: vec!["TR".into()],
                cabinet_row_gap_max_mm: Some(200.0),
                exit_min_spacing_mm: Some(6000.0),
                exit_2_room_len_mm: Some(7000.0),
                exit_3_room_len_mm: Some(60000.0),
            }),
            scope_naming_configured: true,
            scope_naming_summary: Some(RuleCheckScopeNamingSummary {
                instrument_site_keywords: vec!["INSTHB".into(), "INST".into()],
                instrument_tubing_zone_keywords: vec!["ITUB".into(), "YK-TUBE".into()],
                instrument_device_zone_keywords: vec!["INST".into(), "仪表".into()],
                electrical_site_keywords: vec!["ELECHB".into(), "ELEC".into()],
                small_box_zone_keywords: vec!["YK".into(), "JBOX".into()],
            }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
                            r#"[{"id":"layout-001","issue":201,"discipline":"布置","title":"净高","requirement":">=2200","threshold_mm":2200.0,"unit":"mm","precise_refinable":true,"relation":{"kind":"exact","peer_id":"layout-002","is_secondary":false,"note":"等价"}}]"#,
                            false,
                        ),
                        ("all_ok", "/api/v1/rule-check/bran/rules") => (
                            200,
                            r#"[{"id":"hyd-007","issue":320,"discipline":"水工艺","title":"直管段","requirement":">=3D","unit":"mm"}]"#,
                            true,
                        ),
                        ("all_ok", "/api/v1/rule-check/rooms/rules") => (
                            200,
                            r#"[{"id":"elec-b22","issue":402,"discipline":"电气","title":"通道","requirement":">=1500","unit":"mm"}]"#,
                            false,
                        ),
                        ("all_ok", "/api/v1/rule-check/attrs/rules") => (
                            200,
                            r#"[{"id":"elec-042","issue":442,"discipline":"电气","title":"层序","requirement":"MV>LV","unit":"mm"}]"#,
                            false,
                        ),
                        ("partial", "/api/v1/rule-check/rules") => (
                            200,
                            r#"[{"id":"layout-001","issue":201,"discipline":"布置","title":"净高","requirement":">=2200","threshold_mm":2200.0,"unit":"mm","precise_refinable":true}]"#,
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
        let target = BackendTarget { enabled: true, port: Some(port) };
        let results = vec![
            fetch_engine(RuleCheckEngineKind::Spatial, port).await,
            fetch_engine(RuleCheckEngineKind::Bran, port).await,
            fetch_engine(RuleCheckEngineKind::Rooms, port).await,
            fetch_engine(RuleCheckEngineKind::Attrs, port).await,
        ];
        let reply = build_overview_reply(target, results, RuleCheckConfigSummary::default());
        handle.abort();

        assert_eq!(reply.ready_engines, 4);
        assert_eq!(reply.total_rules, 4);
        assert!(reply.backend_reachable);
        assert_eq!(reply.rules[0].threshold_mm, Some(2200.0));
        assert_eq!(reply.rules[0].precise_refinable, Some(true));
        assert_eq!(reply.rules[0].relation.as_ref().map(|r| r.peer_id.as_str()), Some("layout-002"));
        assert_eq!(reply.rules[1].engine, RuleCheckEngineKind::Bran);
    }

    #[tokio::test]
    async fn partial_legacy_backend_marks_404_as_unsupported() {
        let (port, handle) = spawn_mock_backend("partial").await;
        let target = BackendTarget { enabled: true, port: Some(port) };
        let results = vec![
            fetch_engine(RuleCheckEngineKind::Spatial, port).await,
            fetch_engine(RuleCheckEngineKind::Bran, port).await,
            fetch_engine(RuleCheckEngineKind::Rooms, port).await,
            fetch_engine(RuleCheckEngineKind::Attrs, port).await,
        ];
        let reply = build_overview_reply(target, results, RuleCheckConfigSummary::default());
        handle.abort();

        assert_eq!(reply.ready_engines, 3);
        assert_eq!(reply.total_rules, 1);
        assert!(reply.backend_reachable);
        assert_eq!(reply.engines[3].state, RuleCheckEngineState::Unsupported);
        assert_eq!(reply.engines[3].http_status, Some(404));
    }

    #[tokio::test]
    async fn offline_port_reports_offline_and_preserves_config() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_port = listener.local_addr().unwrap().port();
        drop(listener);

        let target = BackendTarget { enabled: true, port: Some(unused_port) };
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
        let reply = build_overview_reply(target, results, cfg);
        assert_eq!(reply.ready_engines, 0);
        assert!(!reply.backend_reachable);
        assert!(reply.engines.iter().all(|e| e.state == RuleCheckEngineState::Offline));
        assert_eq!(reply.config.state, RuleCheckConfigState::DefaultOnly);
    }

    #[test]
    fn rule_check_config_precedence_and_parse_errors() {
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

        std::fs::write(res_dir.join("rule_check.toml"), "[scope_naming]\nelectrical_site_keywords = [\"ELEC\"]\n").unwrap();
        let from_res = inspect_rule_check_config(&work, None, None);
        assert_eq!(from_res.state, RuleCheckConfigState::Loaded);
        assert!(from_res.active_path.as_deref().unwrap().ends_with("resource\\rule_check.toml") || from_res.active_path.as_deref().unwrap().ends_with("resource/rule_check.toml"));

        std::fs::write(work.join("rule_check.toml"), "[rooms]\nelectrical_room_numbers = [\"R512\"]\n").unwrap();
        let from_work = inspect_rule_check_config(&work, None, None);
        assert_eq!(from_work.rooms_summary.as_ref().unwrap().electrical_room_numbers, vec!["R512"]);

        let db_opt = db_dir.join("DbOption.toml");
        std::fs::write(db_dir.join("rule_check.toml"), "[rooms]\nelectrical_room_numbers = [\"R999\"]\n").unwrap();
        let from_db = inspect_rule_check_config(&work, None, Some(db_opt.to_str().unwrap()));
        assert_eq!(from_db.rooms_summary.as_ref().unwrap().electrical_room_numbers, vec!["R999"]);

        let missing = inspect_rule_check_config(&work, Some("does_not_exist.toml"), Some(db_opt.to_str().unwrap()));
        assert_eq!(missing.state, RuleCheckConfigState::MissingExplicit);
        assert!(missing.explicit);

        let bad_toml = root.join("bad.toml");
        std::fs::write(&bad_toml, "broken = [").unwrap();
        let parse_err = inspect_rule_check_config(&work, Some(bad_toml.to_str().unwrap()), None);
        assert_eq!(parse_err.state, RuleCheckConfigState::ParseError);
        assert!(parse_err.warning.is_some());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn route_method_allow_checks() {
        assert_eq!(method_allow(&["v1", "rule-check", "overview"]), Some("GET"));
        assert_eq!(method_allow(&["v1", "rule-check", "other"]), None);
    }
}
