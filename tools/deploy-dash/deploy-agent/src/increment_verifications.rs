//! Authenticated, site-scoped adapter. No generic URL or file proxy.
use super::{
    Shared, Site, backend_port_and_running, code, err, http, json, lock, parse_body,
    send_backend_json,
};
use http::{Request, Response};
use serde_json::{Value, json};
use std::time::Duration;

fn backend_path(method: &str, tail: &[&str], query: &[(String, String)]) -> Option<String> {
    let id = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    match (method, tail) {
        ("GET", []) | ("GET" | "PUT", ["settings"]) => {}
        ("GET", [key]) | ("GET", [key, "report" | "samples"]) | ("POST", [key, "retry"])
            if id(key) => {}
        _ => return None,
    }
    let allowed: &[&str] = match tail {
        [] => &[
            "dbnum", "status", "task_id", "sesno", "since_ms", "until_ms", "limit", "offset",
        ],
        ["settings"] | [_, "retry"] => &[],
        [_] => &[
            "attempt",
            "category",
            "diagnosis",
            "gap",
            "refno",
            "field",
            "reason",
            "limit",
            "offset",
        ],
        _ => &["attempt"],
    };
    let mut path = String::from("/api/v1/increment-verifications");
    for part in tail {
        path.push('/');
        path.push_str(part);
    }
    for (i, (k, v)) in query.iter().enumerate() {
        if !allowed.contains(&k.as_str())
            || v.len() > 256
            || query[..i].iter().any(|(prev, _)| prev == k)
        {
            return None;
        }
        path.push(if i == 0 { '?' } else { '&' });
        path.push_str(k);
        path.push('=');
        path.push_str(&http::percent_encode(v));
    }
    Some(path)
}

fn settings_access(value: &mut Value, read_only: bool) {
    if let Some(settings) = value.as_object_mut() {
        settings.insert("can_write".into(), Value::Bool(!read_only));
    }
}

pub(super) async fn handle(sh: &Shared, site: &Site, req: &Request, tail: &[&str]) -> Response {
    let method = req.method.as_str();
    let Some(path) = backend_path(method, tail, &req.query) else {
        return err(400, code::BAD_REQUEST, "校核查询参数或操作无效");
    };
    let write = method != "GET";
    let action = if method == "PUT" {
        "increment_verification.settings"
    } else {
        "increment_verification.retry"
    };
    let audit = |result| {
        if write {
            sh.audit(
                req,
                action,
                json!({"path":req.raw_path}),
                None,
                None,
                result,
            )
        }
    };
    if write && site.read_only {
        audit("not_supported");
        return err(501, code::NOT_SUPPORTED, "只读站点不能修改校核设置或重验");
    }
    let body = if method == "PUT" {
        let v = match parse_body::<Value>(req) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        if !v["enabled"].is_boolean() || !v["revision"].is_u64() || !v["dbnums"].is_array() {
            return err(400, code::BAD_REQUEST, "需要开关、库号清单与版本号");
        }
        if v.get("scope_mode").is_some_and(|mode| !mode.is_string()) {
            return err(400, code::BAD_REQUEST, "校核范围无效");
        }
        let valid = match v.get("scope_mode").and_then(Value::as_str).unwrap_or("selected") {
            "monitored" => v["dbnums"].as_array().is_some_and(Vec::is_empty),
            "selected" => v["dbnums"].as_array().is_some_and(|ids| {
                (!v["enabled"].as_bool().unwrap_or_default() || !ids.is_empty())
                    && ids.iter().all(|id| id.as_u64().is_some_and(|n| (1..=262143).contains(&n)))
            }),
            _ => false,
        };
        if !valid {
            audit("invalid");
            return err(400, code::BAD_REQUEST, "校核范围或验证库号无效");
        }
        v
    } else {
        Value::Null
    };
    if site.mock {
        let response = lock(&site.verification_mock).answer(req, tail, body, site.read_only);
        audit("mock");
        return response;
    }
    let (port, running) = backend_port_and_running(site);
    if !running {
        audit("backend_down");
        return err(409, code::BACKEND_DOWN, "后端未运行，无法读取或执行校核");
    }
    let payload = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    match send_backend_json(method, port, &path, &payload, Duration::from_secs(30)).await {
        Ok((status, text)) if (200..300).contains(&status) => {
            let Ok(mut value) = serde_json::from_str::<Value>(&text) else {
                audit("invalid");
                return err(502, code::INTERNAL, "校核答复无效");
            };
            if tail == ["settings"] {
                settings_access(&mut value, site.read_only);
            }
            audit("ok");
            json(status, &value)
        }
        Ok((404, _)) => {
            audit("missing");
            err(
                404,
                code::NOT_FOUND,
                "没有该校核记录或后端版本不支持增量校核",
            )
        }
        Ok((status, text)) => {
            audit("rejected");
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_else(|| format!("后端拒绝校核请求（HTTP {status}）"));
            err(status, code::REJECTED, message)
        }
        Err(_) => {
            audit("failed");
            err(502, code::INTERNAL, "校核服务暂时不可用")
        }
    }
}

pub(super) struct Mock {
    policy: Value,
    attempt: u32,
}
impl Default for Mock {
    fn default() -> Self {
        Self {
            attempt: 1,
            policy: json!({"revision":0,"enabled":false,"scope_mode":"monitored","dbnums":[],"position_mm":1.0,
        "angle_deg":0.05,"number":0.01,"surface_p95_mm":12.0,"surface_max_mm":30.0}),
        }
    }
}
impl Mock {
    fn answer(&mut self, req: &Request, tail: &[&str], mut body: Value, read_only: bool) -> Response {
        let key = "a".repeat(64);
        if tail == ["settings"] {
            if req.method == "PUT" {
                if body["revision"] != self.policy["revision"] {
                    return err(409, code::REJECTED, "设置已变化，请刷新");
                }
                body["revision"] = json!(body["revision"].as_u64().unwrap_or_default() + 1);
                if body.get("scope_mode").is_none() {
                    body["scope_mode"] = json!("selected");
                }
                self.policy = body;
            }
            return json(
                200,
                &json!({"project":"AMS 模拟项目","mdb":"/ALL","rvm_increment_verify":self.policy,
                "durable":true,"rvm_verify":true,"supported":true,"can_write":!read_only,
                "audit":{"expected":1,"registered":1,"passed":0,"missing":0,"duplicates":0,"unknown":0,
                  "partial":0,"deferred":0,"skipped":0,"pending":0,"different":1,"incomplete":0,"failed":0,
                  "expected_roots":1,"verified_roots":1,"oldest_pending_ms":0,"evidence_bytes":1024,
                  "free_bytes":null,"backlog_alert":false,"space_alert":false,"window_limit":200,"issues":[]},
                "preflight":"","rules":"rvm-increment-v1","data_face":"ingest"}),
            );
        }
        if !tail.is_empty() && tail[0] != key {
            return err(404, code::NOT_FOUND, "没有该模拟批次");
        }
        if tail.get(1) == Some(&"retry") {
            self.attempt += 1;
            return json(
                202,
                &json!({"job_key":key,"attempt":self.attempt,"status":"pending"}),
            );
        }
        let metrics = json!({"different":0,"checked":46,"unavailable":0});
        let summary = json!({"geometry":{"different":1,"checked":3,"unavailable":0},"attributes":metrics,"storage":metrics,
            "objects":2,"verified_objects":2,"verdict":"different","geometry_verdict":"different","expected_roots":1,"verified_roots":1,"elapsed_ms":2430,"diagnosis_status":"complete"});
        let row = json!({"job_key":key,"task_id":"mock-8000-725-727","dbnum":8000,"start_sesno":725,"end_sesno":727,
            "revision":1,"attempt":self.attempt,"status":"different","summary":summary,"created_ms":1793080800000_i64,
            "finished_ms":1793080802430_i64,"note":"模拟数据，演示 500 mm 高差"});
        if tail.is_empty() {
            let show = req.query("dbnum").is_none_or(|v| v == "8000")
                && req.query("status").is_none_or(|v| v == "different")
                && req
                    .query("task_id")
                    .is_none_or(|v| v == "mock-8000-725-727")
                && req
                    .query("sesno")
                    .is_none_or(|v| matches!(v, "725" | "726" | "727"));
            let items = if show && req.query("offset").unwrap_or("0") == "0" {
                vec![row]
            } else {
                vec![]
            };
            return json(200, &json!({"items":items,"total":usize::from(show)}));
        }
        let finding = json!({"refno":"24384/24776","noun":"EQUI","category":"geometry","field":"translation_mm",
            "reason":"世界位置不一致","expected":[-2821.27,8003.96,1900],"actual":[-2821.27,8003.96,1400],
            "rebuilt":[-2821.27,8003.96,1900],"diagnosis":"increment","gap":false});
        let attempt = req
            .query("attempt")
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(self.attempt);
        if tail.get(1) == Some(&"samples") {
            return json(200, &json!([finding]));
        }
        let list = if req.query("gap").is_none_or(|v| v == "false")
            && req.query.iter().all(|(k, v)| {
                !matches!(
                    k.as_str(),
                    "refno" | "field" | "reason" | "category" | "diagnosis"
                ) || finding[k]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains(&v.to_lowercase())
            }) {
            vec![finding.clone()]
        } else {
            vec![]
        };
        let attempts:Vec<_>=(1..=self.attempt).rev().map(|a|json!({"attempt":a,"status":"different","summary":summary,
            "finished_ms":1793080802430_i64,"note":"模拟数据，演示 500 mm 高差","report_hash":"mock"})).collect();
        json(
            200,
            &json!({"job":row,"attempt":attempt,"attempts":attempts,"manifest":{"base":725,"sessions":[726,727],
            "policy":self.policy,"rules":"rvm-increment-v1"},"summary":summary,"items":list,"total":list.len(),
            "report":{"findings":[finding],"samples":[finding]}}),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn site_permission_overrides_backend_for_settings_only() {
        let mut settings = json!({"can_write":true, "supported":true});
        settings_access(&mut settings, true);
        assert_eq!(settings["can_write"], false);
        settings_access(&mut settings, false);
        assert_eq!(settings["can_write"], true);
        assert_eq!(settings["supported"], true);
    }

    #[test]
    fn scope_does_not_allow_path_query_or_method_injection() {
        let id = "a".repeat(64);
        assert!(backend_path("POST", &[&id, "retry"], &[]).is_some());
        assert!(backend_path("GET", &["../settings"], &[]).is_none());
        assert!(backend_path("POST", &["settings"], &[]).is_none());
        assert!(backend_path("GET", &[&id], &[("path".into(), "x".into())]).is_none());
        assert!(
            backend_path("GET", &[&id], &[("field".into(), "x&b=3".into())])
                .unwrap()
                .ends_with("field=x%26b%3D3")
        );
    }
}
