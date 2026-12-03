//! `/v1/meta-rules/*`：元数据规则库管理代理层与模拟站点实现。
//!
//! - 真站点转发到所属站点 `127.0.0.1:<rs_server_port>/api/v1/meta-rules/...`，自动附加每站点内部令牌
//!   （`<site_root>/run/gui/rs_rules.token` -> `X-Internal-Rules-Token`）与操作人头（`X-Operator`）。
//! - 模拟站点使用每站点独立的内存状态（`Site::meta_rules_mock`）完整模拟增删改、乐观锁、导入预览/应用、
//!   包导出/导入与版本回滚，供离线走查与 `webcheck` 验证。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use deploy_dash_proto as proto;
use proto::{
    ClassListReply, ClassWithAttrsItem, CodebookAttrRule, CodebookClassRule, DqMaterialListReply, DqMaterialRule, ErrorBody, IdePreSymPolicy, ImportIssueKind, ImportPreviewReport,
    ImportRowIssue, ImportStrategy, MetaRulesStateReply, NominalDiameterListReply, NominalDiameterRule, RuleBundle, RuleRevisionSummary, RuleSetMeta, RuleSetStatus, RuleSetSummary,
    RuleSourceKind, SiteRuleBinding, SvcName, error_code as code,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::AGENT_VERSION;
use crate::config::site_paths;
use crate::http::{self, Request, Response};
use crate::server::{Shared, Site};
use crate::timefmt;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const IMPORT_TIMEOUT: Duration = Duration::from_secs(30);

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    Some(match segs {
        ["v1", "meta-rules", "state"] => "GET",
        ["v1", "meta-rules", "sets"] => "POST",
        ["v1", "meta-rules", "sets", "import-bundle"] => "POST",
        ["v1", "meta-rules", "sets", _] => "PATCH, DELETE",
        ["v1", "meta-rules", "binding"] => "PUT",
        ["v1", "meta-rules", "sets", _, "classes"] => "GET",
        ["v1", "meta-rules", "sets", _, "classes", _] => "PUT, DELETE",
        ["v1", "meta-rules", "sets", _, "classes", _, "attrs", _] => "PUT, DELETE",
        ["v1", "meta-rules", "sets", _, "nominal-diameters"] => "GET, PUT, DELETE",
        ["v1", "meta-rules", "sets", _, "dq-materials"] => "GET",
        ["v1", "meta-rules", "sets", _, "dq-materials", _] => "PUT, DELETE",
        ["v1", "meta-rules", "sets", _, "import-excel"] => "PUT",
        ["v1", "meta-rules", "sets", _, "import-dn"] => "PUT",
        ["v1", "meta-rules", "sets", _, "import-dq-material"] => "PUT",
        ["v1", "meta-rules", "sets", _, "export-bundle"] => "GET",
        ["v1", "meta-rules", "sets", _, "revisions"] => "GET",
        ["v1", "meta-rules", "sets", _, "rollback"] => "POST",
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum RouteKind {
    GetState,
    CreateSet,
    ImportBundle,
    UpdateSet,
    DeleteSet,
    BindSet,
    ListClasses,
    UpsertClass,
    DeleteClass,
    UpsertAttr,
    DeleteAttr,
    ListDns,
    UpsertDn,
    DeleteDn,
    ListDqMaterials,
    UpsertDqMaterial,
    DeleteDqMaterial,
    ImportExcel,
    ImportDn,
    ImportDqMaterial,
    ExportBundle,
    ListRevisions,
    Rollback,
}

struct MatchedRoute<'a> {
    kind: RouteKind,
    timeout: Duration,
    audit_action: Option<&'static str>,
    set_id: Option<&'a str>,
    class_code: Option<&'a str>,
    attr_code: Option<&'a str>,
    item_id: Option<&'a str>,
}

fn match_route<'a>(method: &str, segs: &[&'a str]) -> Option<MatchedRoute<'a>> {
    use RouteKind::*;
    let m = |kind: RouteKind,
             timeout: Duration,
             audit_action: Option<&'static str>,
             set_id: Option<&'a str>,
             class_code: Option<&'a str>,
             attr_code: Option<&'a str>,
             item_id: Option<&'a str>| MatchedRoute {
        kind,
        timeout,
        audit_action,
        set_id,
        class_code,
        attr_code,
        item_id,
    };
    Some(match (method, segs) {
        ("GET", ["v1", "meta-rules", "state"]) => m(GetState, DEFAULT_TIMEOUT, None, None, None, None, None),
        ("POST", ["v1", "meta-rules", "sets"]) => m(CreateSet, DEFAULT_TIMEOUT, Some("meta_rules.set_create"), None, None, None, None),
        ("POST", ["v1", "meta-rules", "sets", "import-bundle"]) => m(ImportBundle, IMPORT_TIMEOUT, Some("meta_rules.bundle_import"), None, None, None, None),
        ("PATCH", ["v1", "meta-rules", "sets", id]) => m(UpdateSet, DEFAULT_TIMEOUT, Some("meta_rules.set_update"), Some(*id), None, None, None),
        ("DELETE", ["v1", "meta-rules", "sets", id]) => m(DeleteSet, DEFAULT_TIMEOUT, Some("meta_rules.set_delete"), Some(*id), None, None, None),
        ("PUT", ["v1", "meta-rules", "binding"]) => m(BindSet, DEFAULT_TIMEOUT, Some("meta_rules.bind"), None, None, None, None),
        ("GET", ["v1", "meta-rules", "sets", id, "classes"]) => m(ListClasses, DEFAULT_TIMEOUT, None, Some(*id), None, None, None),
        ("PUT", ["v1", "meta-rules", "sets", id, "classes", cls]) => m(UpsertClass, DEFAULT_TIMEOUT, Some("meta_rules.class_upsert"), Some(*id), Some(*cls), None, None),
        ("DELETE", ["v1", "meta-rules", "sets", id, "classes", cls]) => m(DeleteClass, DEFAULT_TIMEOUT, Some("meta_rules.class_delete"), Some(*id), Some(*cls), None, None),
        ("PUT", ["v1", "meta-rules", "sets", id, "classes", cls, "attrs", attr]) => m(UpsertAttr, DEFAULT_TIMEOUT, Some("meta_rules.attr_upsert"), Some(*id), Some(*cls), Some(*attr), None),
        ("DELETE", ["v1", "meta-rules", "sets", id, "classes", cls, "attrs", attr]) => m(DeleteAttr, DEFAULT_TIMEOUT, Some("meta_rules.attr_delete"), Some(*id), Some(*cls), Some(*attr), None),
        ("GET", ["v1", "meta-rules", "sets", id, "nominal-diameters"]) => m(ListDns, DEFAULT_TIMEOUT, None, Some(*id), None, None, None),
        ("PUT", ["v1", "meta-rules", "sets", id, "nominal-diameters"]) => m(UpsertDn, DEFAULT_TIMEOUT, Some("meta_rules.dn_upsert"), Some(*id), None, None, None),
        ("DELETE", ["v1", "meta-rules", "sets", id, "nominal-diameters"]) => m(DeleteDn, DEFAULT_TIMEOUT, Some("meta_rules.dn_delete"), Some(*id), None, None, None),
        ("GET", ["v1", "meta-rules", "sets", id, "dq-materials"]) => m(ListDqMaterials, DEFAULT_TIMEOUT, None, Some(*id), None, None, None),
        ("PUT", ["v1", "meta-rules", "sets", id, "dq-materials", item_id]) => m(UpsertDqMaterial, DEFAULT_TIMEOUT, Some("meta_rules.dq_upsert"), Some(*id), None, None, Some(*item_id)),
        ("DELETE", ["v1", "meta-rules", "sets", id, "dq-materials", item_id]) => m(DeleteDqMaterial, DEFAULT_TIMEOUT, Some("meta_rules.dq_delete"), Some(*id), None, None, Some(*item_id)),
        ("PUT", ["v1", "meta-rules", "sets", id, "import-excel"]) => m(ImportExcel, IMPORT_TIMEOUT, Some("meta_rules.import_excel"), Some(*id), None, None, None),
        ("PUT", ["v1", "meta-rules", "sets", id, "import-dn"]) => m(ImportDn, IMPORT_TIMEOUT, Some("meta_rules.import_dn"), Some(*id), None, None, None),
        ("PUT", ["v1", "meta-rules", "sets", id, "import-dq-material"]) => m(ImportDqMaterial, IMPORT_TIMEOUT, Some("meta_rules.import_dq_material"), Some(*id), None, None, None),
        ("GET", ["v1", "meta-rules", "sets", id, "export-bundle"]) => m(ExportBundle, DEFAULT_TIMEOUT, None, Some(*id), None, None, None),
        ("GET", ["v1", "meta-rules", "sets", id, "revisions"]) => m(ListRevisions, DEFAULT_TIMEOUT, None, Some(*id), None, None, None),
        ("POST", ["v1", "meta-rules", "sets", id, "rollback"]) => m(Rollback, DEFAULT_TIMEOUT, Some("meta_rules.rollback"), Some(*id), None, None, None),
        _ => return None,
    })
}

pub(crate) async fn handle(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let method = req.method.as_str();
    let Some(route) = match_route(method, &segs) else {
        return match method_allow(&segs) {
            Some(allow) => err(405, code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
            None => err(404, code::NOT_FOUND, "没有这个端点"),
        };
    };

    if matches!(route.kind, RouteKind::UpdateSet | RouteKind::DeleteSet) && route.set_id == Some("import-bundle") {
        return err(405, code::METHOD_NOT_ALLOWED, "这个端点只认 POST").with_header("Allow", "POST");
    }

    let skip_audit = if matches!(route.kind, RouteKind::ImportExcel | RouteKind::ImportDn | RouteKind::ImportDqMaterial) {
        let mode = match validated_import_mode(req) {
            Ok(m) => m,
            Err(r) => return r,
        };
        mode == "preview"
    } else {
        false
    };
    let args = audit_args(&route, req);

    let resp = if site.mock {
        mock_handle(site, req, &route)
    } else {
        real_forward(site, req, route.timeout).await
    };

    if let Some(action) = route.audit_action
        && !skip_audit
    {
        sh.audit(req, action, args, None, None, &result_code(&resp));
    }
    resp
}

fn validated_import_mode(req: &Request) -> Result<&'static str, Response> {
    let modes: Vec<&str> = req.query.iter().filter(|(k, _)| k == "mode").map(|(_, v)| v.as_str()).collect();
    if modes.len() > 1 {
        return Err(err(400, "invalid_mode", "mode 参数不能重复"));
    }
    match modes.first().copied().unwrap_or("preview") {
        "preview" => Ok("preview"),
        "apply" => Ok("apply"),
        _ => Err(err(400, "invalid_mode", "mode 只能是 preview 或 apply")),
    }
}

fn parse_expected_rev_query(req: &Request) -> Result<Option<u64>, Response> {
    let Some(raw) = req.query("expected_revision").map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    raw.parse::<u64>()
        .map(Some)
        .map_err(|_| err(400, code::BAD_REQUEST, "expected_revision 必须是非负整数"))
}

fn audit_args(route: &MatchedRoute<'_>, req: &Request) -> Value {
    let decode_or_raw = |raw: &str| decode_seg(raw).unwrap_or_else(|_| raw.to_string());
    let mut map = serde_json::Map::new();
    if let Some(id) = route.set_id {
        map.insert("rule_set_id".into(), Value::String(decode_or_raw(id)));
    }
    if let Some(cls) = route.class_code {
        map.insert("internal_code".into(), Value::String(decode_or_raw(cls)));
    }
    if let Some(attr) = route.attr_code {
        map.insert("attr_code".into(), Value::String(decode_or_raw(attr)));
    }
    if let Some(item_id) = route.item_id {
        map.insert("item_id".into(), Value::String(decode_or_raw(item_id)));
    }
    if matches!(route.kind, RouteKind::ImportExcel | RouteKind::ImportDn | RouteKind::ImportDqMaterial) {
        if let Some(s) = req.query("strategy") {
            map.insert("strategy".into(), Value::String(s.to_string()));
        }
        if let Some(f) = req.query("filename") {
            map.insert("filename".into(), Value::String(f.to_string()));
        }
        map.insert("bytes".into(), Value::from(req.body.len() as u64));
    }
    Value::Object(map)
}

pub(crate) fn err(status: u16, c: &str, message: impl Into<String>) -> Response {
    Response::json(status, proto::encode(&ErrorBody { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), error: c.into(), message: message.into(), busy_job_id: None }))
}

pub(crate) fn rs_offline(port: u16, detail: impl Into<String>) -> Response {
    let detail = detail.into();
    let msg = if port > 0 {
        format!("rs-server 未运行或无法连接 (127.0.0.1:{port})：{detail}")
    } else {
        detail
    };
    err(503, "rs_server_offline", msg)
}

fn json_ok<T: serde::Serialize>(status: u16, v: &T) -> Response {
    Response::json(status, serde_json::to_string(v).unwrap_or_else(|_| "{}".into()))
}

fn result_code(resp: &Response) -> String {
    if (200..300).contains(&resp.status) {
        return "ok".into();
    }
    serde_json::from_slice::<Value>(&resp.body).ok().and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string)).unwrap_or_else(|| "internal".into())
}

fn sanitize_header_value(raw: &str, max_len: usize) -> String {
    raw.chars().filter(|c| !c.is_control()).take(max_len).collect::<String>().trim().to_string()
}

pub(crate) fn operator_from_req(req: &Request) -> String {
    let raw = req.header(proto::HEADER_CLIENT).unwrap_or("web-dashboard");
    let clean = sanitize_header_value(raw, 128);
    if clean.is_empty() { "web-dashboard".to_string() } else { clean }
}

pub(crate) fn read_rs_rules_token(site_root: &Path) -> Option<String> {
    let path = site_root.join("run").join("gui").join("rs_rules.token");
    let text = std::fs::read_to_string(path).ok()?;
    let clean = sanitize_header_value(&text, 256);
    (!clean.is_empty()).then_some(clean)
}

pub(crate) fn rs_server_port(site: &Site) -> Result<u16, Response> {
    if let Some(stack) = site.stack() {
        if let Some(svc) = stack.services.iter().find(|s| s.svc == SvcName::RsServer) {
            if !svc.enabled {
                return Err(rs_offline(0, "rs-server 在当前站点已禁用"));
            }
            if svc.port > 0 {
                return Ok(svc.port);
            }
        }
    }
    let toml_path = site_paths::stack_toml(site.root());
    if let Some(tbl) = crate::stackcfg::read_toml_file(&toml_path) {
        if let Some(sec) = tbl.get("rs_server").and_then(|v| v.as_table()) {
            let disabled = sec.get("enabled").and_then(|v| v.as_bool()) == Some(false);
            if disabled {
                return Err(rs_offline(0, "rs-server 在 stack.toml 中已禁用"));
            }
            let port = sec
                .get("port")
                .and_then(|v| v.as_integer())
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0)
                .unwrap_or(crate::stackcfg::DEFAULT_PORTS[2]);
            return Ok(port);
        }
        return Err(rs_offline(0, "stack.toml 未配置 [rs_server]"));
    }
    Err(rs_offline(0, "rs-server 端口未知（尚未采集到快照且缺少 stack.toml）"))
}

fn build_upstream_target(req: &Request) -> Result<String, Response> {
    if req.path.chars().any(|c| c.is_control() || c == ' ') {
        return Err(err(400, code::BAD_REQUEST, "请求路径包含非法字符"));
    }
    let clean_path = format!("/api{}", req.path.trim_end_matches('/'));
    if req.query.is_empty() {
        return Ok(clean_path);
    }
    let qs: Vec<String> = req
        .query
        .iter()
        .map(|(k, v)| format!("{}={}", http::percent_encode(k), http::percent_encode(v)))
        .collect();
    Ok(format!("{clean_path}?{}", qs.join("&")))
}

async fn real_forward(site: &Site, req: &Request, timeout: Duration) -> Response {
    let port = match rs_server_port(site) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let target = match build_upstream_target(req) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let token = read_rs_rules_token(site.root());
    let operator = operator_from_req(req);
    let content_type = req
        .header("content-type")
        .map(|v| sanitize_header_value(v, 128))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/json".to_string());

    send_rs_server_raw(&req.method, port, &target, &content_type, &req.body, token.as_deref(), &operator, timeout).await
}

pub(crate) async fn send_rs_server_raw(
    method: &str,
    port: u16,
    target: &str,
    content_type: &str,
    body: &[u8],
    internal_token: Option<&str>,
    operator: &str,
    read_timeout: Duration,
) -> Response {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = match tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(&addr)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return rs_offline(port, format!("连接失败: {e}")),
        Err(_) => return rs_offline(port, "连接超时"),
    };

    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-Operator: {operator}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(tok) = internal_token {
        head.push_str("X-Internal-Rules-Token: ");
        head.push_str(tok);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");

    if let Err(e) = tokio::time::timeout(Duration::from_secs(10), async {
        stream.write_all(head.as_bytes()).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        stream.flush().await
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "发送请求超时"))
    .and_then(|r| r)
    {
        return err(502, code::INTERNAL, format!("转发到 rs-server 失败：{e}"));
    }

    let mut raw_resp = Vec::with_capacity(4096);
    match tokio::time::timeout(read_timeout, stream.read_to_end(&mut raw_resp)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return err(502, code::INTERNAL, format!("读取 rs-server 响应失败：{e}")),
        Err(_) => return err(504, "rs_server_timeout", format!("等待 rs-server 响应超时 (127.0.0.1:{port})，操作结果未知，请刷新确认")),
    }

    let mut headers = [httparse::EMPTY_HEADER; 48];
    let mut parsed = httparse::Response::new(&mut headers);
    let body_start = match parsed.parse(&raw_resp) {
        Ok(httparse::Status::Complete(n)) => n,
        _ => return err(502, code::INTERNAL, "rs-server 返回了无法解析的 HTTP 响应"),
    };
    let status = parsed.code.unwrap_or(500);
    let is_chunked = parsed
        .headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding") && String::from_utf8_lossy(h.value).to_ascii_lowercase().contains("chunked"));
    let resp_ct = parsed
        .headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("content-type"))
        .map(|h| String::from_utf8_lossy(h.value).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/json; charset=utf-8".to_string());

    let slice = &raw_resp[body_start..];
    let decoded_body = if is_chunked {
        match decode_chunked(slice) {
            Ok(b) => b,
            Err(e) => return err(502, code::INTERNAL, format!("解码 rs-server 分块响应失败：{e}")),
        }
    } else {
        slice.to_vec()
    };

    Response {
        status,
        headers: vec![("Content-Type".into(), resp_ct)],
        body: std::borrow::Cow::Owned(decoded_body),
    }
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
        out.extend_from_slice(&input[..len]);
        if &input[len..len + 2] != b"\r\n" {
            return Err("missing chunk terminator CRLF");
        }
        input = &input[len + 2..];
    }
    Ok(out)
}

// ───────────────────────── 模拟站点状态与实现 ─────────────────────────

#[derive(Clone, Debug)]
struct MockRevision {
    summary: RuleRevisionSummary,
    bundle: RuleBundle,
}

#[derive(Clone, Debug)]
struct MockRuleSetEntry {
    bundle: RuleBundle,
    revisions: Vec<MockRevision>,
}

#[derive(Clone, Debug)]
pub struct MockMetaRulesState {
    binding: Option<SiteRuleBinding>,
    active_loaded_at: String,
    sets: BTreeMap<String, MockRuleSetEntry>,
    next_seq: u64,
}

impl Default for MockMetaRulesState {
    fn default() -> Self {
        Self::seeded()
    }
}

impl MockMetaRulesState {
    pub fn seeded() -> Self {
        let now = timefmt::now_iso();
        let classes = vec![
            CodebookClassRule {
                internal_code: "EQUI".into(),
                internal_name: "设备".into(),
                datacenter_code: "PE_EQU".into(),
                datacenter_name: "设备".into(),
                ide_pre_sym: IdePreSymPolicy::Equals,
                sort_order: 1,
                enabled: true,
            },
            CodebookClassRule {
                internal_code: "BRAN".into(),
                internal_name: "分支".into(),
                datacenter_code: "PE_PIP_BRA".into(),
                datacenter_name: "管道分支".into(),
                ide_pre_sym: IdePreSymPolicy::Equals,
                sort_order: 2,
                enabled: true,
            },
            CodebookClassRule {
                internal_code: "STUCL".into(),
                internal_name: "坑".into(),
                datacenter_code: "PE_MEM_PIT".into(),
                datacenter_name: "坑".into(),
                ide_pre_sym: IdePreSymPolicy::PlusPlus,
                sort_order: 3,
                enabled: true,
            },
            CodebookClassRule {
                internal_code: "ERECAA".into(),
                internal_name: "弯头".into(),
                datacenter_code: "PE_PIP_ELB".into(),
                datacenter_name: "弯头".into(),
                ide_pre_sym: IdePreSymPolicy::PlusPlus,
                sort_order: 4,
                enabled: true,
            },
        ];
        let attrs = vec![
            CodebookAttrRule {
                internal_class_code: "EQUI".into(),
                internal_attr_code: "NAME".into(),
                internal_attr_name: "位号".into(),
                datacenter_attr_code: "ID".into(),
                datacenter_attr_name: "标识".into(),
                sheet_name: Some("设备映射表".into()),
                sort_order: 1,
                enabled: true,
            },
            CodebookAttrRule {
                internal_class_code: "EQUI".into(),
                internal_attr_code: "COMP_LOCATION".into(),
                internal_attr_name: "位置".into(),
                datacenter_attr_code: "COMP_LOCATION".into(),
                datacenter_attr_name: "位置".into(),
                sheet_name: Some("设备映射表".into()),
                sort_order: 2,
                enabled: true,
            },
            CodebookAttrRule {
                internal_class_code: "BRAN".into(),
                internal_attr_code: "PBOR".into(),
                internal_attr_name: "公称直径".into(),
                datacenter_attr_code: "NOM_DIA".into(),
                datacenter_attr_name: "公称直径".into(),
                sheet_name: Some("管道分支映射表".into()),
                sort_order: 1,
                enabled: true,
            },
            CodebookAttrRule {
                internal_class_code: "BRAN".into(),
                internal_attr_code: "SPEC".into(),
                internal_attr_name: "管道等级".into(),
                datacenter_attr_code: "PIPE_GRADE".into(),
                datacenter_attr_name: "管道等级".into(),
                sheet_name: Some("管道分支映射表".into()),
                sort_order: 2,
                enabled: true,
            },
        ];
        let nominal_diameters = vec![
            NominalDiameterRule { dn_in: "1/2".into(), dn_mm: "15".into(), prefer_reverse: true, sort_order: 1, enabled: true },
            NominalDiameterRule { dn_in: "2".into(), dn_mm: "50".into(), prefer_reverse: true, sort_order: 2, enabled: true },
            NominalDiameterRule { dn_in: "4".into(), dn_mm: "100".into(), prefer_reverse: true, sort_order: 3, enabled: true },
            NominalDiameterRule { dn_in: "24".into(), dn_mm: "600".into(), prefer_reverse: true, sort_order: 4, enabled: true },
            NominalDiameterRule { dn_in: "28".into(), dn_mm: "600".into(), prefer_reverse: false, sort_order: 5, enabled: true },
        ];
        let dq_materials = vec![
            DqMaterialRule {
                item_id: "dq-00001".into(),
                catr_name: "/ACP1000-LS-1-2".into(),
                stander_num: Some("1".into()),
                code: Some("CFL00005".into()),
                name: Some("用于桥架600/500/300的小螺栓M12×35".into()),
                desc: Some("StoveBoltM12×35ForTray600/500/300".into()),
                unit: Some("套".into()),
                unit_en: Some("Set".into()),
                count: Some("2".into()),
                level: Some("QA2".into()),
                sort_order: 1,
                enabled: true,
            },
            DqMaterialRule {
                item_id: "dq-00002".into(),
                catr_name: "/ACP1000-LED-300".into(),
                stander_num: Some("2".into()),
                code: Some("CFL00002".into()),
                name: Some("用于桥架的加强半圆头方颈螺栓,M8×25".into()),
                desc: Some("BoltM8×25".into()),
                unit: Some("套".into()),
                unit_en: Some("Set".into()),
                count: Some("8".into()),
                level: Some("QA2".into()),
                sort_order: 2,
                enabled: true,
            },
            DqMaterialRule {
                item_id: "dq-00003".into(),
                catr_name: "/ACP1000-LED-300".into(),
                stander_num: Some("2".into()),
                code: Some("CFL00003".into()),
                name: Some("用于连接板的螺栓,M10×30".into()),
                desc: Some("BoltM10×30".into()),
                unit: Some("套".into()),
                unit_en: Some("Set".into()),
                count: Some("RPRO TLEN /450".into()),
                level: Some("QA2".into()),
                sort_order: 3,
                enabled: true,
            },
            DqMaterialRule {
                item_id: "dq-00004".into(),
                catr_name: "/ACP1000-ELEC-MGB-300X300X10".into(),
                stander_num: Some("3".into()),
                code: None,
                name: Some("锚固板,400×400×10".into()),
                desc: Some("AnchorPlate".into()),
                unit: Some("件".into()),
                unit_en: Some("Piece".into()),
                count: Some("1".into()),
                level: Some("QA2".into()),
                sort_order: 4,
                enabled: true,
            },
        ];
        let set_id = "default-excel-bootstrap".to_string();
        let mut bundle = RuleBundle {
            meta: RuleSetMeta {
                id: set_id.clone(),
                name: "默认布置密码本(引导)".into(),
                description: "Mock seeded codebook, DN and DQ material table".into(),
                status: RuleSetStatus::Active,
                revision: 1,
                checksum_sha256: String::new(),
                source_kind: RuleSourceKind::Bootstrap,
                source_filename: Some("布置密码本-新元数据标准映射.xlsx".into()),
                updated_by: "bootstrap".into(),
                updated_at: now.clone(),
                dq_material_seeded: true,
            },
            classes,
            attrs,
            nominal_diameters,
            dq_materials,
        };
        bundle.meta.checksum_sha256 = compute_checksum(&bundle);
        let rev = MockRevision {
            summary: RuleRevisionSummary {
                rule_set_id: set_id.clone(),
                revision: 1,
                action: "bootstrap".into(),
                summary: "初始化引导规则库".into(),
                operator: "bootstrap".into(),
                created_at: now.clone(),
            },
            bundle: bundle.clone(),
        };
        let mut sets = BTreeMap::new();
        sets.insert(set_id.clone(), MockRuleSetEntry { bundle, revisions: vec![rev] });
        Self {
            binding: Some(SiteRuleBinding {
                rule_set_id: set_id,
                bound_revision: 1,
                updated_by: "bootstrap".into(),
                updated_at: now.clone(),
            }),
            active_loaded_at: now,
            sets,
            next_seq: 1,
        }
    }

    fn bump_revision(entry: &mut MockRuleSetEntry, action: &str, summary: &str, operator: &str, binding: &mut Option<SiteRuleBinding>, loaded_at: &mut String) {
        let now = timefmt::now_iso();
        entry.bundle.meta.revision += 1;
        entry.bundle.meta.updated_by = operator.to_string();
        entry.bundle.meta.updated_at = now.clone();
        entry.bundle.meta.checksum_sha256 = compute_checksum(&entry.bundle);
        entry.revisions.push(MockRevision {
            summary: RuleRevisionSummary {
                rule_set_id: entry.bundle.meta.id.clone(),
                revision: entry.bundle.meta.revision,
                action: action.to_string(),
                summary: summary.to_string(),
                operator: operator.to_string(),
                created_at: now.clone(),
            },
            bundle: entry.bundle.clone(),
        });
        if let Some(b) = binding.as_mut()
            && b.rule_set_id == entry.bundle.meta.id
        {
            b.bound_revision = entry.bundle.meta.revision;
            b.updated_by = operator.to_string();
            b.updated_at = now.clone();
            *loaded_at = now;
        }
    }

    fn state_reply(&self) -> MetaRulesStateReply {
        let bound_id = self.binding.as_ref().map(|b| b.rule_set_id.as_str());
        let active_checksum_sha256 = bound_id
            .and_then(|id| self.sets.get(id))
            .map(|e| e.bundle.meta.checksum_sha256.clone())
            .unwrap_or_default();
        let rule_sets = self
            .sets
            .values()
            .map(|e| RuleSetSummary {
                meta: e.bundle.meta.clone(),
                class_count: e.bundle.classes.len(),
                attr_count: e.bundle.attrs.len(),
                dn_count: e.bundle.nominal_diameters.len(),
                dq_material_count: e.bundle.dq_materials.len(),
                is_bound: bound_id == Some(e.bundle.meta.id.as_str()),
            })
            .collect();
        MetaRulesStateReply {
            binding: self.binding.clone(),
            active_checksum_sha256,
            active_loaded_at: self.active_loaded_at.clone(),
            rule_sets,
        }
    }
}

fn compute_checksum(bundle: &RuleBundle) -> String {
    let payload = serde_json::json!({
        "classes": &bundle.classes,
        "attrs": &bundle.attrs,
        "nominalDiameters": &bundle.nominal_diameters,
        "dqMaterials": &bundle.dq_materials,
    });
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn check_expected_rev(current: u64, expected: Option<u64>) -> Result<(), Response> {
    if let Some(exp) = expected
        && exp != current
    {
        return Err(Response::json(
            409,
            serde_json::json!({
                "error": "revision_conflict",
                "currentRevision": current,
                "expectedRevision": exp,
                "message": format!("版本冲突: 当前 {current}, 预期 {exp}")
            })
            .to_string(),
        ));
    }
    Ok(())
}

fn decode_seg(seg: &str) -> Result<String, Response> {
    http::decode_path_segment(seg).ok_or_else(|| err(400, code::BAD_REQUEST, "路径段 URL 编码无效"))
}

fn parse_json_body<T: for<'de> Deserialize<'de>>(req: &Request) -> Result<T, Response> {
    serde_json::from_slice::<T>(&req.body).map_err(|e| err(400, code::BAD_REQUEST, format!("请求体 JSON 无效: {e}")))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockCreateRuleSetInput {
    name: String,
    #[serde(default)]
    description: String,
    clone_from: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockUpdateRuleSetInput {
    name: Option<String>,
    description: Option<String>,
    status: Option<RuleSetStatus>,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockBindInput {
    rule_set_id: String,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockUpsertClassInput {
    internal_name: String,
    datacenter_code: String,
    datacenter_name: String,
    ide_pre_sym: Option<IdePreSymPolicy>,
    sort_order: Option<u32>,
    enabled: Option<bool>,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockUpsertAttrInput {
    internal_attr_name: String,
    datacenter_attr_code: String,
    datacenter_attr_name: String,
    sheet_name: Option<String>,
    sort_order: Option<u32>,
    enabled: Option<bool>,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockUpsertDnInput {
    dn_in: String,
    dn_mm: String,
    prefer_reverse: Option<bool>,
    sort_order: Option<u32>,
    enabled: Option<bool>,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockImportBundleInput {
    bundle: RuleBundle,
    name_override: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockUpsertDqMaterialInput {
    catr_name: String,
    stander_num: Option<String>,
    code: Option<String>,
    name: Option<String>,
    desc: Option<String>,
    unit: Option<String>,
    unit_en: Option<String>,
    count: Option<String>,
    level: Option<String>,
    sort_order: Option<u32>,
    enabled: Option<bool>,
    expected_revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MockRollbackInput {
    target_revision: u64,
    expected_revision: Option<u64>,
}

fn normalize_diameter_token(value: &str) -> String {
    value.trim().trim_matches('"').trim_start_matches("DN").trim().to_string()
}

fn is_fraction_inch(value: &str) -> bool {
    value.contains('/')
}

fn finalize_dn_pairs(pairs: Vec<(String, String)>, skipped_rows: Vec<ImportRowIssue>) -> Result<(Vec<NominalDiameterRule>, ImportPreviewReport), Response> {
    let mut rules: Vec<NominalDiameterRule> = Vec::new();
    let mut seen_in: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut warnings = Vec::new();

    for (idx, (raw_in, raw_mm)) in pairs.into_iter().enumerate() {
        let dn_in = normalize_diameter_token(&raw_in);
        let dn_mm = normalize_diameter_token(&raw_mm);
        if dn_in.is_empty() || dn_mm.is_empty() {
            continue;
        }
        if let Some(&slot) = seen_in.get(&dn_in) {
            warnings.push(ImportRowIssue {
                sheet: None,
                row_number: idx + 1,
                kind: ImportIssueKind::DuplicateAttribute,
                detail: format!("重复英寸键 '{}' -> '{}' 覆盖 '{}'", dn_in, dn_mm, rules[slot].dn_mm),
            });
            rules[slot].dn_mm = dn_mm;
            continue;
        }
        let slot = rules.len();
        seen_in.insert(dn_in.clone(), slot);
        rules.push(NominalDiameterRule {
            dn_in,
            dn_mm,
            prefer_reverse: false,
            sort_order: (slot + 1) as u32,
            enabled: true,
        });
    }

    if rules.is_empty() {
        return Err(err(422, "validation_error", "未解析到有效公称直径映射行"));
    }

    let mut mm_winner_slot: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for slot in 0..rules.len() {
        let mm = rules[slot].dn_mm.clone();
        let inch = rules[slot].dn_in.clone();
        match mm_winner_slot.get(&mm).copied() {
            None => {
                mm_winner_slot.insert(mm, slot);
                rules[slot].prefer_reverse = true;
            }
            Some(prev_slot) => {
                if is_fraction_inch(&inch) {
                    rules[prev_slot].prefer_reverse = false;
                    rules[slot].prefer_reverse = true;
                    mm_winner_slot.insert(mm, slot);
                } else if !is_fraction_inch(&rules[prev_slot].dn_in) {
                    warnings.push(ImportRowIssue {
                        sheet: None,
                        row_number: slot + 1,
                        kind: ImportIssueKind::DuplicateReverseDiameter,
                        detail: format!("重复毫米口径 {mm} (英寸 {inch})"),
                    });
                }
            }
        }
    }

    let dn_count = rules.len();
    Ok((
        rules,
        ImportPreviewReport {
            dn_count,
            skipped_rows,
            warnings,
            ..Default::default()
        },
    ))
}

fn parse_dn_text(bytes: &[u8]) -> Result<(Vec<NominalDiameterRule>, ImportPreviewReport), Response> {
    let raw = std::str::from_utf8(bytes).map_err(|_| err(422, "validation_error", "公称直径文本必须是 UTF-8 编码"))?;
    let clean = raw.trim_start_matches('\u{feff}');

    // 同时支持真实 `DNin ... DNmm ...` 分段格式与简写两列文本格式
    let tokens: Vec<&str> = clean.split_whitespace().map(|t| t.trim_start_matches('\u{feff}')).collect();
    if tokens.contains(&"DNin") && tokens.contains(&"DNmm") {
        enum Section {
            None,
            In,
            Mm,
        }
        let mut sec = Section::None;
        let mut dn_in_vals = Vec::new();
        let mut dn_mm_vals = Vec::new();
        for tok in tokens {
            match tok {
                "DNin" => sec = Section::In,
                "DNmm" => sec = Section::Mm,
                _ => match sec {
                    Section::In => dn_in_vals.push(tok.to_string()),
                    Section::Mm => dn_mm_vals.push(tok.to_string()),
                    Section::None => {}
                },
            }
        }
        if dn_in_vals.len() != dn_mm_vals.len() {
            return Err(err(
                422,
                "validation_error",
                format!("公称直径对照表英寸数量({})与毫米数量({})不一致", dn_in_vals.len(), dn_mm_vals.len()),
            ));
        }
        let pairs = dn_in_vals.into_iter().zip(dn_mm_vals).collect();
        return finalize_dn_pairs(pairs, Vec::new());
    }

    let mut pairs = Vec::new();
    let mut skipped_rows = Vec::new();
    for (idx, line) in clean.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 2 {
            skipped_rows.push(ImportRowIssue {
                sheet: None,
                row_number: idx + 1,
                kind: ImportIssueKind::SkippedIncompleteRow,
                detail: format!("缺少两列公称直径: {trimmed}"),
            });
            continue;
        }
        pairs.push((parts[0].to_string(), parts[1].to_string()));
    }
    finalize_dn_pairs(pairs, skipped_rows)
}

fn mock_preview_excel_bytes(bytes: &[u8]) -> Result<ImportPreviewReport, Response> {
    if bytes.is_empty() {
        return Err(err(422, "validation_error", "上传的 Excel 文件为空"));
    }
    // 模拟真实 xlsx 解析报告（ZIP 魔数 `PK` 与任意非空字节流均返回可预期预览报告）
    let looks_like_xlsx = bytes.starts_with(b"PK");
    let detail_warning = if looks_like_xlsx {
        "STUCL r154: 标准化类编码 PE_MEM_PIT".to_string()
    } else {
        "模拟模式导入非 PK 样本字节流".to_string()
    };
    Ok(ImportPreviewReport {
        class_count: 4,
        attr_count: 6,
        skipped_rows: vec![ImportRowIssue {
            sheet: Some("PARTF".into()),
            row_number: 583,
            kind: ImportIssueKind::SkippedIncompleteRow,
            detail: "mock 跳过不完整行示例".into(),
        }],
        warnings: vec![ImportRowIssue {
            sheet: Some("STUCL".into()),
            row_number: 154,
            kind: ImportIssueKind::NormalizedClassConflict,
            detail: detail_warning,
        }],
        ..Default::default()
    })
}

fn mock_preview_dq_material_bytes(bytes: &[u8]) -> Result<ImportPreviewReport, Response> {
    if bytes.is_empty() {
        return Err(err(422, "validation_error", "上传的电气大宗材料文件为空"));
    }
    if !bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) && !bytes.starts_with(b"PK") {
        return Err(err(422, "validation_error", "电气大宗材料文件必须是有效的 .xls 或 .xlsx 格式"));
    }
    Ok(ImportPreviewReport {
        dq_material_count: 4,
        dq_empty_code_count: 1,
        dq_expr_count_rows: 1,
        warnings: vec![
            ImportRowIssue {
                sheet: Some("电气专业大宗材料属性对应关系表".into()),
                row_number: 5,
                kind: ImportIssueKind::EmptyMaterialCode,
                detail: "元件等级 '/ACP1000-ELEC-MGB-300X300X10' 物项代码为空".into(),
            },
            ImportRowIssue {
                sheet: Some("电气专业大宗材料属性对应关系表".into()),
                row_number: 0,
                kind: ImportIssueKind::ExpressionCountFallback,
                detail: "共 1 行的数量字段为非纯数字表达式，在线发布按默认数量 1 处理".into(),
            },
        ],
        ..Default::default()
    })
}

fn parse_strategy(req: &Request) -> ImportStrategy {
    match req.query("strategy").unwrap_or("replace") {
        "merge" => ImportStrategy::Merge,
        _ => ImportStrategy::Replace,
    }
}

fn has_duplicate_rule_set_name(state: &MockMetaRulesState, name: &str, exclude_id: Option<&str>) -> bool {
    state.sets.values().any(|e| Some(e.bundle.meta.id.as_str()) != exclude_id && e.bundle.meta.name.eq_ignore_ascii_case(name))
}

fn mock_handle(site: &Site, req: &Request, route: &MatchedRoute<'_>) -> Response {
    let operator = operator_from_req(req);
    let mut guard = site.meta_rules_mock.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(MockMetaRulesState::seeded);
    mock_handle_state(state, &operator, req, route)
}

fn mock_handle_state(state: &mut MockMetaRulesState, operator: &str, req: &Request, route: &MatchedRoute<'_>) -> Response {
    let operator = operator.to_string();
    let find_set_id = |raw: Option<&str>| -> Result<String, Response> {
        let id = decode_seg(raw.unwrap_or_default())?;
        if !state.sets.contains_key(&id) {
            return Err(err(404, code::NOT_FOUND, format!("规则库不存在: {id}")));
        }
        Ok(id)
    };

    match route.kind {
        RouteKind::GetState => json_ok(200, &state.state_reply()),
        RouteKind::CreateSet => {
            let input: MockCreateRuleSetInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let name = input.name.trim().to_string();
            if name.is_empty() {
                return err(422, "validation_error", "规则库名称不能为空");
            }
            if has_duplicate_rule_set_name(state, &name, None) {
                return err(422, "validation_error", format!("规则库名称已存在: {name}"));
            }
            state.next_seq += 1;
            let id = format!("rule-set-{}", state.next_seq);
            let now = timefmt::now_iso();
            let (classes, attrs, nominal_diameters, dq_materials, source_kind) = if let Some(src_id) = input.clone_from.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                let Some(src) = state.sets.get(src_id) else {
                    return err(404, code::NOT_FOUND, format!("源规则库不存在: {src_id}"));
                };
                (
                    src.bundle.classes.clone(),
                    src.bundle.attrs.clone(),
                    src.bundle.nominal_diameters.clone(),
                    src.bundle.dq_materials.clone(),
                    RuleSourceKind::Cloned,
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new(), RuleSourceKind::Manual)
            };
            let mut bundle = RuleBundle {
                meta: RuleSetMeta {
                    id: id.clone(),
                    name,
                    description: input.description,
                    status: RuleSetStatus::Active,
                    revision: 1,
                    checksum_sha256: String::new(),
                    source_kind,
                    source_filename: None,
                    updated_by: operator.clone(),
                    updated_at: now.clone(),
                    dq_material_seeded: true,
                },
                classes,
                attrs,
                nominal_diameters,
                dq_materials,
            };
            bundle.meta.checksum_sha256 = compute_checksum(&bundle);
            let meta = bundle.meta.clone();
            let rev = MockRevision {
                summary: RuleRevisionSummary {
                    rule_set_id: id.clone(),
                    revision: 1,
                    action: "create".into(),
                    summary: "创建规则库".into(),
                    operator,
                    created_at: now,
                },
                bundle: bundle.clone(),
            };
            state.sets.insert(id, MockRuleSetEntry { bundle, revisions: vec![rev] });
            json_ok(201, &meta)
        }
        RouteKind::ImportBundle => {
            let input: MockImportBundleInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let name = input.name_override.unwrap_or_else(|| input.bundle.meta.name.clone()).trim().to_string();
            if name.is_empty() {
                return err(422, "validation_error", "规则库名称不能为空");
            }
            if has_duplicate_rule_set_name(state, &name, None) {
                return err(422, "validation_error", format!("规则库名称已存在: {name}"));
            }
            state.next_seq += 1;
            let id = format!("bundle-{}", state.next_seq);
            let now = timefmt::now_iso();
            let mut bundle = input.bundle;
            bundle.meta.id = id.clone();
            bundle.meta.name = name;
            bundle.meta.revision = 1;
            bundle.meta.updated_by = operator.clone();
            bundle.meta.updated_at = now.clone();
            bundle.meta.dq_material_seeded = true;
            bundle.meta.checksum_sha256 = compute_checksum(&bundle);
            let meta = bundle.meta.clone();
            let rev = MockRevision {
                summary: RuleRevisionSummary {
                    rule_set_id: id.clone(),
                    revision: 1,
                    action: "import_bundle".into(),
                    summary: "跨站点导入规则包".into(),
                    operator,
                    created_at: now,
                },
                bundle: bundle.clone(),
            };
            state.sets.insert(id, MockRuleSetEntry { bundle, revisions: vec![rev] });
            json_ok(201, &meta)
        }
        RouteKind::UpdateSet => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let input: MockUpdateRuleSetInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let clean_name = if let Some(ref name) = input.name {
                let clean = name.trim().to_string();
                if clean.is_empty() {
                    return err(422, "validation_error", "规则库名称不能为空");
                }
                if has_duplicate_rule_set_name(state, &clean, Some(&id)) {
                    return err(422, "validation_error", format!("规则库名称已存在: {clean}"));
                }
                Some(clean)
            } else {
                None
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            if let Some(clean) = clean_name {
                entry.bundle.meta.name = clean;
            }
            if let Some(desc) = input.description {
                entry.bundle.meta.description = desc;
            }
            if let Some(status) = input.status {
                entry.bundle.meta.status = status;
            }
            MockMetaRulesState::bump_revision(entry, "update_meta", "更新规则库信息", &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::DeleteSet => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            if state.binding.as_ref().is_some_and(|b| b.rule_set_id == id) {
                return err(409, "rule_set_in_use", format!("规则库正在绑定使用中，不能删除: {id}"));
            }
            state.sets.remove(&id);
            json_ok(200, &json!({ "deleted": true }))
        }
        RouteKind::BindSet => {
            let input: MockBindInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let Some(entry) = state.sets.get(&input.rule_set_id) else {
                return err(404, code::NOT_FOUND, format!("规则库不存在: {}", input.rule_set_id));
            };
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            let now = timefmt::now_iso();
            let binding = SiteRuleBinding {
                rule_set_id: input.rule_set_id,
                bound_revision: entry.bundle.meta.revision,
                updated_by: operator,
                updated_at: now.clone(),
            };
            state.binding = Some(binding.clone());
            state.active_loaded_at = now;
            json_ok(200, &binding)
        }
        RouteKind::ListClasses => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let q = req.query("q").unwrap_or("").trim().to_lowercase();
            let page = req.query("page").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1);
            let limit = req.query("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(100).clamp(1, 500);
            let entry = &state.sets[&id];
            let mut filtered: Vec<ClassWithAttrsItem> = entry
                .bundle
                .classes
                .iter()
                .filter_map(|c| {
                    let mut cls_attrs: Vec<CodebookAttrRule> = entry
                        .bundle
                        .attrs
                        .iter()
                        .filter(|a| a.internal_class_code == c.internal_code)
                        .cloned()
                        .collect();
                    cls_attrs.sort_by_key(|a| a.sort_order);
                    if q.is_empty() {
                        return Some(ClassWithAttrsItem { class_rule: c.clone(), attributes: cls_attrs });
                    }
                    let class_hit = c.internal_code.to_lowercase().contains(&q)
                        || c.internal_name.to_lowercase().contains(&q)
                        || c.datacenter_code.to_lowercase().contains(&q)
                        || c.datacenter_name.to_lowercase().contains(&q);
                    if class_hit {
                        return Some(ClassWithAttrsItem { class_rule: c.clone(), attributes: cls_attrs });
                    }
                    let matched_attrs: Vec<CodebookAttrRule> = cls_attrs
                        .into_iter()
                        .filter(|a| {
                            a.internal_attr_code.to_lowercase().contains(&q)
                                || a.internal_attr_name.to_lowercase().contains(&q)
                                || a.datacenter_attr_code.to_lowercase().contains(&q)
                                || a.datacenter_attr_name.to_lowercase().contains(&q)
                        })
                        .collect();
                    if matched_attrs.is_empty() {
                        None
                    } else {
                        Some(ClassWithAttrsItem {
                            class_rule: c.clone(),
                            attributes: matched_attrs,
                        })
                    }
                })
                .collect();
            filtered.sort_by_key(|item| item.class_rule.sort_order);
            let total = filtered.len();
            let start = (page - 1).saturating_mul(limit);
            let items = if start < total {
                filtered[start..(start + limit).min(total)].to_vec()
            } else {
                Vec::new()
            };
            json_ok(
                200,
                &ClassListReply {
                    rule_set_id: id,
                    revision: entry.bundle.meta.revision,
                    total,
                    page,
                    limit,
                    items,
                },
            )
        }
        RouteKind::UpsertClass => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let cls = match decode_seg(route.class_code.unwrap_or_default()) {
                Ok(v) => v.trim().to_string(),
                Err(r) => return r,
            };
            let input: MockUpsertClassInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            if cls.is_empty() || input.datacenter_code.trim().is_empty() {
                return err(422, "validation_error", "类编码与数据中心类编码不能为空");
            }
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            let policy = input.ide_pre_sym.unwrap_or(IdePreSymPolicy::Equals);
            let order = input.sort_order.unwrap_or((entry.bundle.classes.len() + 1) as u32);
            let rule = CodebookClassRule {
                internal_code: cls.clone(),
                internal_name: input.internal_name,
                datacenter_code: input.datacenter_code.trim().to_string(),
                datacenter_name: input.datacenter_name,
                ide_pre_sym: policy,
                sort_order: order,
                enabled: input.enabled.unwrap_or(true),
            };
            if let Some(pos) = entry.bundle.classes.iter().position(|c| c.internal_code == cls) {
                entry.bundle.classes[pos] = rule;
            } else {
                entry.bundle.classes.push(rule);
            }
            MockMetaRulesState::bump_revision(entry, "upsert_class", &format!("更新类 {cls}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::DeleteClass => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let cls = match decode_seg(route.class_code.unwrap_or_default()) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            let before = entry.bundle.classes.len();
            entry.bundle.classes.retain(|c| c.internal_code != cls);
            if entry.bundle.classes.len() == before {
                return err(404, code::NOT_FOUND, format!("类编码不存在: {cls}"));
            }
            entry.bundle.attrs.retain(|a| a.internal_class_code != cls);
            MockMetaRulesState::bump_revision(entry, "delete_class", &format!("删除类 {cls}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::UpsertAttr => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let cls = match decode_seg(route.class_code.unwrap_or_default()) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let attr = match decode_seg(route.attr_code.unwrap_or_default()) {
                Ok(v) => v.trim().to_string(),
                Err(r) => return r,
            };
            let input: MockUpsertAttrInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if !entry.bundle.classes.iter().any(|c| c.internal_code == cls) {
                return err(404, code::NOT_FOUND, format!("类编码不存在: {cls}"));
            }
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            if attr.is_empty() || input.datacenter_attr_code.trim().is_empty() {
                return err(422, "validation_error", "属性编码不能为空");
            }
            let rule = CodebookAttrRule {
                internal_class_code: cls.clone(),
                internal_attr_code: attr.clone(),
                internal_attr_name: input.internal_attr_name,
                datacenter_attr_code: input.datacenter_attr_code.trim().to_string(),
                datacenter_attr_name: input.datacenter_attr_name,
                sheet_name: input.sheet_name,
                sort_order: input.sort_order.unwrap_or((entry.bundle.attrs.len() + 1) as u32),
                enabled: input.enabled.unwrap_or(true),
            };
            if let Some(pos) = entry
                .bundle
                .attrs
                .iter()
                .position(|a| a.internal_class_code == cls && a.internal_attr_code == attr)
            {
                entry.bundle.attrs[pos] = rule;
            } else {
                entry.bundle.attrs.push(rule);
            }
            MockMetaRulesState::bump_revision(entry, "upsert_attr", &format!("更新属性 {cls}.{attr}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::DeleteAttr => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let cls = match decode_seg(route.class_code.unwrap_or_default()) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let attr = match decode_seg(route.attr_code.unwrap_or_default()) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            let before = entry.bundle.attrs.len();
            entry.bundle.attrs.retain(|a| !(a.internal_class_code == cls && a.internal_attr_code == attr));
            if entry.bundle.attrs.len() == before {
                return err(404, code::NOT_FOUND, format!("属性不存在: {cls}.{attr}"));
            }
            MockMetaRulesState::bump_revision(entry, "delete_attr", &format!("删除属性 {cls}.{attr}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::ListDns => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = &state.sets[&id];
            json_ok(
                200,
                &NominalDiameterListReply {
                    rule_set_id: id,
                    revision: entry.bundle.meta.revision,
                    items: entry.bundle.nominal_diameters.clone(),
                },
            )
        }
        RouteKind::UpsertDn => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let input: MockUpsertDnInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let dn_in = input.dn_in.trim().to_string();
            let dn_mm = input.dn_mm.trim().to_string();
            if dn_in.is_empty() || dn_mm.is_empty() {
                return err(422, "validation_error", "英寸与毫米公称直径不能为空");
            }
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            let rule = NominalDiameterRule {
                dn_in: dn_in.clone(),
                dn_mm,
                prefer_reverse: input.prefer_reverse.unwrap_or(true),
                sort_order: input.sort_order.unwrap_or((entry.bundle.nominal_diameters.len() + 1) as u32),
                enabled: input.enabled.unwrap_or(true),
            };
            if let Some(pos) = entry.bundle.nominal_diameters.iter().position(|d| d.dn_in == dn_in) {
                entry.bundle.nominal_diameters[pos] = rule;
            } else {
                entry.bundle.nominal_diameters.push(rule);
            }
            MockMetaRulesState::bump_revision(entry, "upsert_dn", &format!("更新公称直径 {dn_in}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::DeleteDn => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let dn_in = req.query("dn_in").unwrap_or("").trim().to_string();
            if dn_in.is_empty() {
                return err(400, code::BAD_REQUEST, "缺少查询参数 dn_in");
            }
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            let before = entry.bundle.nominal_diameters.len();
            entry.bundle.nominal_diameters.retain(|d| d.dn_in != dn_in);
            if entry.bundle.nominal_diameters.len() == before {
                return err(404, code::NOT_FOUND, format!("公称直径不存在: {dn_in}"));
            }
            MockMetaRulesState::bump_revision(entry, "delete_dn", &format!("删除公称直径 {dn_in}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::ListDqMaterials => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let q = req.query("q").unwrap_or("").trim().to_lowercase();
            let page = req.query("page").and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1);
            let limit = req.query("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(50).clamp(1, 500);
            let entry = &state.sets[&id];
            let mut filtered: Vec<DqMaterialRule> = entry
                .bundle
                .dq_materials
                .iter()
                .filter(|r| {
                    if q.is_empty() {
                        return true;
                    }
                    let hit = |opt: &Option<String>| opt.as_deref().is_some_and(|s| s.to_lowercase().contains(&q));
                    r.item_id.to_lowercase().contains(&q)
                        || r.catr_name.to_lowercase().contains(&q)
                        || hit(&r.code)
                        || hit(&r.name)
                        || hit(&r.desc)
                        || hit(&r.stander_num)
                        || hit(&r.level)
                })
                .cloned()
                .collect();
            filtered.sort_by(|a, b| a.sort_order.cmp(&b.sort_order).then_with(|| a.item_id.cmp(&b.item_id)));
            let total = filtered.len();
            let start = (page - 1).saturating_mul(limit);
            let items = if start < total { filtered[start..(start + limit).min(total)].to_vec() } else { Vec::new() };
            json_ok(
                200,
                &DqMaterialListReply {
                    rule_set_id: id,
                    revision: entry.bundle.meta.revision,
                    total,
                    page,
                    limit,
                    items,
                },
            )
        }
        RouteKind::UpsertDqMaterial => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let item_id = match decode_seg(route.item_id.unwrap_or_default()) {
                Ok(v) => v.trim().to_string(),
                Err(r) => return r,
            };
            let input: MockUpsertDqMaterialInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let catr_name = input.catr_name.trim().to_string();
            if item_id.is_empty() || catr_name.is_empty() {
                return err(422, "validation_error", "电气材料主键与元件等级名称不能为空");
            }
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            let clean_opt = |opt: Option<String>| opt.and_then(|s| (!s.trim().is_empty()).then(|| s.trim().to_string()));
            let existing_pos = entry.bundle.dq_materials.iter().position(|r| r.item_id == item_id);
            let next_order = input.sort_order.unwrap_or_else(|| {
                if let Some(pos) = existing_pos {
                    entry.bundle.dq_materials[pos].sort_order
                } else {
                    entry.bundle.dq_materials.iter().map(|r| r.sort_order.saturating_add(1)).max().unwrap_or(1)
                }
            });
            let rule = DqMaterialRule {
                item_id: item_id.clone(),
                catr_name: catr_name.clone(),
                stander_num: clean_opt(input.stander_num),
                code: clean_opt(input.code),
                name: clean_opt(input.name),
                desc: clean_opt(input.desc),
                unit: clean_opt(input.unit),
                unit_en: clean_opt(input.unit_en),
                count: clean_opt(input.count),
                level: clean_opt(input.level),
                sort_order: next_order,
                enabled: input.enabled.unwrap_or(true),
            };
            if let Some(pos) = existing_pos {
                entry.bundle.dq_materials[pos] = rule;
            } else {
                entry.bundle.dq_materials.push(rule);
            }
            entry.bundle.meta.dq_material_seeded = true;
            MockMetaRulesState::bump_revision(entry, "upsert_dq_material", &format!("更新电气材料 {item_id}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::DeleteDqMaterial => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let item_id = match decode_seg(route.item_id.unwrap_or_default()) {
                Ok(v) => v.trim().to_string(),
                Err(r) => return r,
            };
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            let before = entry.bundle.dq_materials.len();
            entry.bundle.dq_materials.retain(|r| r.item_id != item_id);
            if entry.bundle.dq_materials.len() == before {
                return err(404, code::NOT_FOUND, format!("电气大宗材料不存在: {item_id}"));
            }
            entry.bundle.meta.dq_material_seeded = true;
            MockMetaRulesState::bump_revision(entry, "delete_dq_material", &format!("删除电气材料 {item_id}"), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
        RouteKind::ImportExcel => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let mode = req.query("mode").unwrap_or("preview");
            if mode == "preview" {
                let report = match mock_preview_excel_bytes(&req.body) {
                    Ok(r) => r,
                    Err(r) => return r,
                };
                return json_ok(200, &json!({ "mode": "preview", "report": report }));
            }
            if mode != "apply" {
                return err(400, "invalid_mode", "mode must be preview or apply");
            }
            let report = match mock_preview_excel_bytes(&req.body) {
                Ok(r) => r,
                Err(r) => return r,
            };
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let strategy = parse_strategy(req);
            let filename = req.query("filename").map(str::to_string);
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            entry.bundle.meta.source_kind = RuleSourceKind::ExcelImport;
            if let Some(f) = filename {
                entry.bundle.meta.source_filename = Some(f);
            }
            if matches!(strategy, ImportStrategy::Replace) && entry.bundle.classes.is_empty() {
                entry.bundle.classes = MockMetaRulesState::seeded().sets["default-excel-bootstrap"].bundle.classes.clone();
                entry.bundle.attrs = MockMetaRulesState::seeded().sets["default-excel-bootstrap"].bundle.attrs.clone();
            }
            MockMetaRulesState::bump_revision(entry, "import_excel", "Mock 导入 Excel 规则", &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &json!({ "mode": "apply", "meta": entry.bundle.meta, "report": report }))
        }
        RouteKind::ImportDn => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let mode = req.query("mode").unwrap_or("preview");
            let (rules, report) = match parse_dn_text(&req.body) {
                Ok(v) => v,
                Err(r) => return r,
            };
            if mode == "preview" {
                return json_ok(200, &json!({ "mode": "preview", "report": report }));
            }
            if mode != "apply" {
                return err(400, "invalid_mode", "mode must be preview or apply");
            }
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let strategy = parse_strategy(req);
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            match strategy {
                ImportStrategy::Replace => entry.bundle.nominal_diameters = rules,
                ImportStrategy::Merge => {
                    for rule in rules {
                        if let Some(pos) = entry.bundle.nominal_diameters.iter().position(|d| d.dn_in == rule.dn_in) {
                            entry.bundle.nominal_diameters[pos] = rule;
                        } else {
                            entry.bundle.nominal_diameters.push(rule);
                        }
                    }
                }
                ImportStrategy::Unknown => entry.bundle.nominal_diameters = rules,
            }
            MockMetaRulesState::bump_revision(entry, "import_dn", "导入公称直径对照表", &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &json!({ "mode": "apply", "meta": entry.bundle.meta, "report": report }))
        }
        RouteKind::ImportDqMaterial => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let mode = req.query("mode").unwrap_or("preview");
            let report = match mock_preview_dq_material_bytes(&req.body) {
                Ok(r) => r,
                Err(r) => return r,
            };
            if mode == "preview" {
                return json_ok(200, &json!({ "mode": "preview", "report": report }));
            }
            if mode != "apply" {
                return err(400, "invalid_mode", "mode must be preview or apply");
            }
            let exp = match parse_expected_rev_query(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let strategy = parse_strategy(req);
            let filename = req.query("filename").map(str::to_string);
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, exp) {
                return r;
            }
            entry.bundle.meta.dq_material_seeded = true;
            if let Some(f) = filename {
                entry.bundle.meta.source_filename = Some(f);
            }
            if matches!(strategy, ImportStrategy::Replace) && entry.bundle.dq_materials.is_empty() {
                entry.bundle.dq_materials = MockMetaRulesState::seeded().sets["default-excel-bootstrap"].bundle.dq_materials.clone();
            }
            MockMetaRulesState::bump_revision(entry, "import_dq_material", "Mock 导入电气大宗材料表", &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &json!({ "mode": "apply", "meta": entry.bundle.meta, "report": report }))
        }
        RouteKind::ExportBundle => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            json_ok(200, &state.sets[&id].bundle)
        }
        RouteKind::ListRevisions => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let mut revs: Vec<RuleRevisionSummary> = state.sets[&id].revisions.iter().map(|r| r.summary.clone()).collect();
            revs.reverse();
            json_ok(200, &revs)
        }
        RouteKind::Rollback => {
            let id = match find_set_id(route.set_id) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let input: MockRollbackInput = match parse_json_body(req) {
                Ok(v) => v,
                Err(r) => return r,
            };
            let entry = state.sets.get_mut(&id).unwrap();
            if let Err(r) = check_expected_rev(entry.bundle.meta.revision, input.expected_revision) {
                return r;
            }
            let Some(target) = entry.revisions.iter().find(|r| r.summary.revision == input.target_revision).cloned() else {
                return err(404, code::NOT_FOUND, format!("修订版本不存在: {}", input.target_revision));
            };
            entry.bundle.classes = target.bundle.classes;
            entry.bundle.attrs = target.bundle.attrs;
            entry.bundle.nominal_diameters = target.bundle.nominal_diameters;
            entry.bundle.dq_materials = target.bundle.dq_materials;
            MockMetaRulesState::bump_revision(entry, "rollback", &format!("回滚到 rev {}", input.target_revision), &operator, &mut state.binding, &mut state.active_loaded_at);
            json_ok(200, &entry.bundle.meta)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn mock_lifecycle_crud_conflicts_import_and_rollback() {
        let mut s = MockMetaRulesState::seeded();
        assert_eq!(s.state_reply().rule_sets.len(), 1);
        assert!(s.binding.is_some());

        // 校验 DN 文本解析：BOM + 分数英寸 + 重复毫米口径告警
        let (rules, report) = parse_dn_text("\u{feff}1/8 6\n24 600\n28 600\n".as_bytes()).unwrap();
        assert_eq!(rules.len(), 3);
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(rules[1].prefer_reverse, true);
        assert_eq!(rules[2].prefer_reverse, false);

        // 修订号推进与乐观锁校验
        let entry = s.sets.get_mut("default-excel-bootstrap").unwrap();
        assert!(check_expected_rev(entry.bundle.meta.revision, Some(1)).is_ok());
        assert_eq!(check_expected_rev(entry.bundle.meta.revision, Some(9)).unwrap_err().status, 409);
        MockMetaRulesState::bump_revision(entry, "test", "bump", "tester", &mut s.binding, &mut s.active_loaded_at);
        assert_eq!(entry.bundle.meta.revision, 2);
        assert_eq!(s.binding.as_ref().unwrap().bound_revision, 2);
    }

    fn mock_req(method: &str, path: &str, query: Vec<(&str, &str)>, body: Vec<u8>) -> Request {
        let addr: std::net::SocketAddr = "127.0.0.1:18080".parse().unwrap();
        Request {
            method: method.into(),
            path: path.into(),
            raw_path: path.into(),
            site: None,
            query: query.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
            headers: Vec::new(),
            body,
            peer: addr,
            local: addr,
        }
    }

    #[test]
    fn mock_name_uniqueness_attr_search_and_dn_sections() {
        let mut s = MockMetaRulesState::seeded();
        let req_attr = mock_req("GET", "/v1/meta-rules/sets/default-excel-bootstrap/classes", vec![("q", "PBOR")], vec![]);
        let segs_cls: Vec<&str> = req_attr.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let route_cls = match_route("GET", &segs_cls).unwrap();
        let resp_cls = mock_handle_state(&mut s, "tester", &req_attr, &route_cls);
        assert_eq!(resp_cls.status, 200);
        let list_reply: ClassListReply = serde_json::from_slice(&resp_cls.body).unwrap();
        assert_eq!(list_reply.total, 1);
        assert_eq!(list_reply.items[0].class_rule.internal_code, "BRAN");
        assert_eq!(list_reply.items[0].attributes.len(), 1);
        assert_eq!(list_reply.items[0].attributes[0].internal_attr_code, "PBOR");

        let req_bran = mock_req("GET", "/v1/meta-rules/sets/default-excel-bootstrap/classes", vec![("q", "bran")], vec![]);
        let resp_bran = mock_handle_state(&mut s, "tester", &req_bran, &route_cls);
        let bran_reply: ClassListReply = serde_json::from_slice(&resp_bran.body).unwrap();
        assert_eq!(bran_reply.items[0].attributes.len(), 2);

        // 名称大小写不敏感查重：CreateSet / ImportBundle / UpdateSet
        let dup_create = mock_req(
            "POST",
            "/v1/meta-rules/sets",
            vec![],
            serde_json::to_vec(&json!({ "name": "  默认布置密码本(引导)  " })).unwrap(),
        );
        let segs_create: Vec<&str> = dup_create.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let route_create = match_route("POST", &segs_create).unwrap();
        assert_eq!(mock_handle_state(&mut s, "tester", &dup_create, &route_create).status, 422);

        let ok_create = mock_req("POST", "/v1/meta-rules/sets", vec![], br#"{"name":"Site-Alpha"}"#.to_vec());
        let ok_resp = mock_handle_state(&mut s, "tester", &ok_create, &route_create);
        assert_eq!(ok_resp.status, 201);
        let created_meta: RuleSetMeta = serde_json::from_slice(&ok_resp.body).unwrap();

        let dup_create_case = mock_req("POST", "/v1/meta-rules/sets", vec![], br#"{"name":"site-alpha"}"#.to_vec());
        assert_eq!(mock_handle_state(&mut s, "tester", &dup_create_case, &route_create).status, 422);

        let upd_req = mock_req(
            "PATCH",
            &format!("/v1/meta-rules/sets/{}", created_meta.id),
            vec![],
            serde_json::to_vec(&json!({ "name": "默认布置密码本(引导)", "expectedRevision": 1 })).unwrap(),
        );
        let segs_upd: Vec<&str> = upd_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let route_upd = match_route("PATCH", &segs_upd).unwrap();
        assert_eq!(mock_handle_state(&mut s, "tester", &upd_req, &route_upd).status, 422);

        let bundle_json = serde_json::to_vec(&json!({
            "bundle": s.sets["default-excel-bootstrap"].bundle,
            "nameOverride": "SITE-ALPHA"
        }))
        .unwrap();
        let imp_req = mock_req("POST", "/v1/meta-rules/sets/import-bundle", vec![], bundle_json);
        let segs_imp: Vec<&str> = imp_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let route_imp = match_route("POST", &segs_imp).unwrap();
        assert_eq!(mock_handle_state(&mut s, "tester", &imp_req, &route_imp).status, 422);

        // 真实 DNin/DNmm 分段格式与反查分数优先
        let dn_sections = "\u{feff}DNin \"1/2\" \"24\" \"28\"\nDNmm DN15 DN600 DN600\n";
        let (dn_rules, dn_rep) = parse_dn_text(dn_sections.as_bytes()).unwrap();
        assert_eq!(dn_rules.len(), 3);
        assert_eq!(dn_rules[0].dn_in, "1/2");
        assert_eq!(dn_rules[0].dn_mm, "15");
        assert_eq!(dn_rules[1].dn_in, "24");
        assert!(dn_rules[1].prefer_reverse);
        assert!(!dn_rules[2].prefer_reverse);
        assert_eq!(dn_rep.warnings.len(), 1);
        assert!(parse_dn_text(b"DNin 1/2 2\nDNmm 15\n").is_err());
    }

    #[test]
    fn mock_dq_material_crud_search_import_and_rollback() {
        assert_eq!(http::body_limit_for("/v1/meta-rules/sets/s1/import-dq-material"), http::MAX_META_DQ_EXCEL_BODY);
        assert_eq!(http::body_limit_for("/v1/sites/Alpha/meta-rules/sets/s1/import-dq-material"), http::MAX_META_DQ_EXCEL_BODY);

        let mut s = MockMetaRulesState::seeded();
        assert_eq!(s.state_reply().rule_sets[0].dq_material_count, 4);

        let list_req = mock_req("GET", "/v1/meta-rules/sets/default-excel-bootstrap/dq-materials", vec![("q", "CFL00002")], vec![]);
        let segs_l: Vec<&str> = list_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let resp_l = mock_handle_state(&mut s, "tester", &list_req, &match_route("GET", &segs_l).unwrap());
        assert_eq!(resp_l.status, 200);
        let reply: DqMaterialListReply = serde_json::from_slice(&resp_l.body).unwrap();
        assert_eq!(reply.total, 1);
        assert_eq!(reply.items[0].item_id, "dq-00002");

        // 新增与乐观锁更新
        let put_req = mock_req(
            "PUT",
            "/v1/meta-rules/sets/default-excel-bootstrap/dq-materials/dq-00001",
            vec![],
            serde_json::to_vec(&json!({ "catrName": "/ACP1000-LS-1-2", "code": "CFL-MOCK-NEW", "expectedRevision": 1 })).unwrap(),
        );
        let segs_p: Vec<&str> = put_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let resp_p = mock_handle_state(&mut s, "tester", &put_req, &match_route("PUT", &segs_p).unwrap());
        assert_eq!(resp_p.status, 200);
        assert_eq!(s.sets["default-excel-bootstrap"].bundle.dq_materials[0].code.as_deref(), Some("CFL-MOCK-NEW"));

        let del_req = mock_req("DELETE", "/v1/meta-rules/sets/default-excel-bootstrap/dq-materials/dq-00001", vec![("expected_revision", "2")], vec![]);
        let segs_d: Vec<&str> = del_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        assert_eq!(mock_handle_state(&mut s, "tester", &del_req, &match_route("DELETE", &segs_d).unwrap()).status, 200);
        assert_eq!(s.sets["default-excel-bootstrap"].bundle.dq_materials.len(), 3);

        // 回滚恢复 dq_materials
        let rb_req = mock_req("POST", "/v1/meta-rules/sets/default-excel-bootstrap/rollback", vec![], br#"{"targetRevision":1,"expectedRevision":3}"#.to_vec());
        let segs_r: Vec<&str> = rb_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        assert_eq!(mock_handle_state(&mut s, "tester", &rb_req, &match_route("POST", &segs_r).unwrap()).status, 200);
        assert_eq!(s.sets["default-excel-bootstrap"].bundle.dq_materials.len(), 4);
        assert_eq!(s.sets["default-excel-bootstrap"].bundle.dq_materials[0].code.as_deref(), Some("CFL00005"));

        // 导入 .xls/.xlsx 魔数校验与预览
        let imp_bad = mock_req("PUT", "/v1/meta-rules/sets/default-excel-bootstrap/import-dq-material", vec![("mode", "preview")], b"bad".to_vec());
        let segs_i: Vec<&str> = imp_bad.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let route_i = match_route("PUT", &segs_i).unwrap();
        assert_eq!(mock_handle_state(&mut s, "tester", &imp_bad, &route_i).status, 422);

        let imp_ok = mock_req("PUT", "/v1/meta-rules/sets/default-excel-bootstrap/import-dq-material", vec![("mode", "preview")], vec![0xD0, 0xCF, 0x11, 0xE0, 0, 0]);
        let resp_ok = mock_handle_state(&mut s, "tester", &imp_ok, &route_i);
        assert_eq!(resp_ok.status, 200);
        let parsed: Value = serde_json::from_slice(&resp_ok.body).unwrap();
        assert_eq!(parsed["report"]["dqMaterialCount"], 4);
    }

    #[tokio::test]
    async fn real_proxy_forwards_headers_binary_and_handles_chunked_and_offline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head_str = String::from_utf8_lossy(&req_buf[..pos]);
                    let cl: usize = head_str
                        .lines()
                        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()))
                        .unwrap_or(0);
                    if req_buf.len() >= pos + 4 + cl {
                        let req_text = String::from_utf8_lossy(&req_buf[..pos]).to_string();
                        assert!(req_text.starts_with("PUT /api/v1/meta-rules/sets/s1/import-dn?mode=preview"));
                        assert!(req_text.contains("X-Internal-Rules-Token: secret-tok-123"));
                        assert!(req_text.contains("X-Operator: alice\\tester"));
                        let body = &req_buf[pos + 4..pos + 4 + cl];
                        assert_eq!(body, b"1/2 15\n");
                        break;
                    }
                }
            }
            let payload = br#"{"mode":"preview","report":{"dnCount":1}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                payload.len(),
                std::str::from_utf8(payload).unwrap()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.shutdown().await.unwrap();
        });

        let resp = send_rs_server_raw(
            "PUT",
            port,
            "/api/v1/meta-rules/sets/s1/import-dn?mode=preview",
            "application/octet-stream",
            b"1/2 15\n",
            Some("secret-tok-123"),
            "alice\\tester",
            Duration::from_secs(5),
        )
        .await;
        srv.await.unwrap();
        assert_eq!(resp.status, 200);
        let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(parsed["mode"], "preview");

        // 关闭端口 -> 返回 503 rs_server_offline
        let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_port = dead_listener.local_addr().unwrap().port();
        drop(dead_listener);
        let offline = send_rs_server_raw("GET", dead_port, "/api/v1/meta-rules/state", "application/json", &[], None, "sys", Duration::from_secs(2)).await;
        assert_eq!(offline.status, 503);
        let off_json: Value = serde_json::from_slice(&offline.body).unwrap();
        assert_eq!(off_json["error"], "rs_server_offline");
    }

    #[test]
    fn validated_import_mode_audit_decode_and_expected_rev_checks() {
        let ok_default = mock_req("PUT", "/v1/meta-rules/sets/s1/import-dq-material", vec![], vec![]);
        assert_eq!(validated_import_mode(&ok_default).unwrap(), "preview");

        let ok_apply = mock_req("PUT", "/v1/meta-rules/sets/s1/import-dq-material", vec![("mode", "apply")], vec![]);
        assert_eq!(validated_import_mode(&ok_apply).unwrap(), "apply");

        let dup_mode = mock_req("PUT", "/v1/meta-rules/sets/s1/import-dq-material", vec![("mode", "preview"), ("mode", "apply")], vec![]);
        assert_eq!(validated_import_mode(&dup_mode).unwrap_err().status, 400);

        let bad_mode = mock_req("PUT", "/v1/meta-rules/sets/s1/import-dq-material", vec![("mode", "force")], vec![]);
        assert_eq!(validated_import_mode(&bad_mode).unwrap_err().status, 400);

        let enc_req = mock_req("DELETE", "/v1/meta-rules/sets/s1/dq-materials/dq%2D001", vec![("expected_revision", "abc")], vec![]);
        let segs: Vec<&str> = enc_req.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        let route = match_route("DELETE", &segs).unwrap();
        let args = audit_args(&route, &enc_req);
        assert_eq!(args["item_id"], "dq-001");

        let mut s = MockMetaRulesState::seeded();
        let bad_rev_del = mock_req("DELETE", "/v1/meta-rules/sets/default-excel-bootstrap/dq-materials/dq-00001", vec![("expected_revision", "abc")], vec![]);
        let segs_del: Vec<&str> = bad_rev_del.path.trim_end_matches('/').split('/').filter(|x| !x.is_empty()).collect();
        assert_eq!(mock_handle_state(&mut s, "tester", &bad_rev_del, &match_route("DELETE", &segs_del).unwrap()).status, 400);
    }

    #[tokio::test]
    async fn real_proxy_returns_504_timeout_instead_of_offline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let _srv = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            drop(sock);
        });
        let resp = send_rs_server_raw("PUT", port, "/api/v1/meta-rules/sets/s1/import-dq-material?mode=apply", "application/octet-stream", b"x", None, "sys", Duration::from_millis(80)).await;
        assert_eq!(resp.status, 504);
        let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(parsed["error"], "rs_server_timeout");
    }
}
