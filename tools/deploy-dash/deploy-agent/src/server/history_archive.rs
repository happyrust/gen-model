//! Site-bound routes for archive management. Never forward dashboard credentials
//! or a client-supplied URL to the model service.
use super::*;
use serde::Deserialize;
use serde_json::{Value, json as value};

const ROOT: &str = "/api/v1/history-archive";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    dbnum: u32,
    action: String,
    generation: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    action: String,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
}

struct Operation {
    path: String,
    body: Option<Value>,
    job: Option<String>,
}

fn operation(method: &str, tail: &[&str], body: &[u8]) -> Result<Operation, Response> {
    let invalid = || err(400, code::BAD_REQUEST, "请检查归档操作、库号和任务编号");
    let mut op = Operation {
        path: String::new(),
        body: None,
        job: None,
    };
    match (method, tail) {
        ("GET", [name @ ("status" | "generations")]) => op.path = format!("{ROOT}/{name}"),
        ("GET", ["jobs", id]) if valid_id(id) => op.path = format!("{ROOT}/jobs/{id}"),
        ("POST", ["jobs"]) => {
            let payload: Submit = serde_json::from_slice(body).map_err(|_| invalid())?;
            if payload.dbnum == 0
                || !matches!(
                    payload.action.as_str(),
                    "initialize" | "backfill" | "verify" | "rebuild" | "compact" | "backup"
                )
                || payload.generation.as_deref().is_some_and(|g| {
                    g.is_empty()
                        || g.len() > 160
                        || !g
                            .bytes()
                            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
                })
            {
                return Err(invalid());
            }
            let mut data = value!({"dbnum":payload.dbnum, "action":payload.action});
            if let Some(generation) = payload.generation {
                data["generation"] = generation.into();
            }
            op.path = format!("{ROOT}/jobs");
            op.body = Some(data);
        }
        ("POST", ["jobs", id, "control"]) if valid_id(id) => {
            let payload: Control = serde_json::from_slice(body).map_err(|_| invalid())?;
            if !matches!(payload.action.as_str(), "pause" | "resume" | "cancel") {
                return Err(invalid());
            }
            op.path = format!("{ROOT}/jobs/{id}/control");
            op.job = Some(id.to_string());
            op.body = Some(value!({"action":payload.action}));
        }
        _ => return Err(invalid()),
    }
    Ok(op)
}

fn actor(sh: &Shared, req: &Request) -> String {
    let auth = lock(&sh.auth);
    req.header("authorization")
        .and_then(|v| v.trim().split_once(' '))
        .and_then(|(_, token)| {
            auth.hash
                .and_then(|h| token::verify_session_token(&h, token.trim(), now_unix_secs()))
        })
        .unwrap_or_else(|| "agent".to_owned())
}

pub(super) async fn handle(sh: &Shared, site: &Site, req: &Request, tail: &[&str]) -> Response {
    let method = req.method.as_str();
    let op = match operation(method, tail, &req.body) {
        Ok(op) if req.query.is_empty() => op,
        _ => {
            if method == "POST" {
                sh.audit(
                    req,
                    "history.archive",
                    value!({"operator":actor(sh,req)}),
                    None,
                    None,
                    "bad_request",
                );
            }
            return err(400, code::BAD_REQUEST, "请检查归档操作、库号和任务编号");
        }
    };
    let mut audit = op.body.clone();
    if let Some(meta) = &mut audit {
        meta["operator"] = actor(sh, req).into();
        if let Some(id) = &op.job {
            meta["job_id"] = Value::String(id.clone());
        }
    }
    let mut response = if method == "POST" && site.read_only {
        err(
            501,
            code::NOT_SUPPORTED,
            "当前部署仅允许查看，不支持归档写操作",
        )
    } else if site.mock {
        match (method, tail) {
            ("GET", ["status"]) => json(
                200,
                &value!({"enabled":false,"offline":false,"dbnums":[],"jobs":[]}),
            ),
            ("GET", ["generations"]) => json(200, &value!({"generations":[]})),
            _ => err(409, code::NOT_SUPPORTED, "模拟站点不运行归档任务"),
        }
    } else {
        // 未配置站点禁止退回默认端口，以免将任务提交到其他工程。
        let port = site
            .stack()
            .filter(|stack| !stack.first_run && stack.backend_ok())
            .and_then(|stack| {
                stack
                    .services
                    .iter()
                    .find(|s| s.svc == SvcName::Backend && s.enabled && s.port != 0)
                    .map(|s| s.port)
            });
        if let Some(port) = port {
            forward(port, method, &op, &mut audit).await
        } else {
            err(409, code::BACKEND_DOWN, "当前站点的模型服务未运行")
        }
    };
    if site.read_only
        && tail == ["status"]
        && response.status == 200
        && let Ok(mut status) = serde_json::from_slice::<Value>(&response.body)
        && let Some(obj) = status.as_object_mut()
    {
        obj.insert("read_only".into(), true.into());
        response = json(200, &status);
    }
    if let Some(metadata) = audit {
        let outcome = match response.status {
            202 => "accepted",
            200..300 => "ok",
            400..500 => "rejected",
            _ => "failed",
        };
        sh.audit(req, "history.archive", metadata, None, None, outcome);
    }
    response
}

async fn forward(port: u16, method: &str, op: &Operation, audit: &mut Option<Value>) -> Response {
    let body = op.body.as_ref().map(Value::to_string).unwrap_or_default();
    let Ok((status, text)) =
        send_backend_json(method, port, &op.path, &body, Duration::from_secs(30)).await
    else {
        return err(
            502,
            code::INTERNAL,
            "无法连接归档服务，请检查服务状态后刷新任务列表",
        );
    };
    let data = serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object);
    if status == 404 && !op.path.contains("/jobs/") && data.is_none() {
        return err(
            404,
            code::NOT_SUPPORTED,
            "当前模型服务未提供归档接口，请检查服务版本",
        );
    }
    if !(200..300).contains(&status) {
        let msg = data
            .as_ref()
            .and_then(|o| o.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("归档请求未完成，请刷新状态后重试");
        let status = match status {
            401 => 403, // 代理登录已通过，后端拒绝不能触发面板重新登录。
            400..=599 => status,
            _ => 502,
        };
        return err(status, code::REJECTED, msg);
    }
    let Some(data) = data else {
        return err(502, code::INTERNAL, "归档服务返回了无效的结果");
    };
    if let Some(metadata) = audit {
        if let Some(id) = data["id"].as_str().filter(|id| valid_id(id)) {
            metadata["job_id"] = id.into();
        }
        if let Some(dbnum) = data["dbnum"].as_u64() {
            metadata["dbnum"] = dbnum.into();
        }
    }
    json(status, &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_archive_operations_and_opaque_identifiers_are_forwarded() {
        for action in [
            "initialize",
            "backfill",
            "verify",
            "rebuild",
            "compact",
            "backup",
        ] {
            let data = value!({"action":action,"dbnum":8000,"generation":"ams-20261225_02"});
            let req = operation("POST", &["jobs"], data.to_string().as_bytes())
                .ok()
                .unwrap();
            assert_eq!(req.body.as_ref(), Some(&data));
            assert_eq!(req.path, format!("{ROOT}/jobs"));
        }
        for action in ["pause", "resume", "cancel"] {
            let req = operation(
                "POST",
                &["jobs", "A-123_b", "control"],
                value!({"action":action}).to_string().as_bytes(),
            )
            .ok()
            .unwrap();
            assert_eq!(req.path, format!("{ROOT}/jobs/A-123_b/control"));
        }
        for id in [
            "",
            "../admin",
            ".",
            "%2F",
            "x?url=elsewhere",
            "a b",
            "id\r\n",
        ] {
            assert!(operation("GET", &["jobs", id], b"").is_err());
            assert!(operation("POST", &["jobs", id, "control"], br#"{"action":"pause"}"#).is_err());
        }
        for data in [
            value!({"action":"initialize","dbnum":0}),
            value!({"action":"delete","dbnum":1}),
            value!({"action":"verify","dbnum":1,"path":"private"}),
            value!({"action":"backup","dbnum":1,"generation":"\n"}),
        ] {
            assert!(operation("POST", &["jobs"], data.to_string().as_bytes()).is_err());
        }
        assert!(
            operation(
                "POST",
                &["jobs", "a", "control"],
                br#"{"action":"rebuild"}"#
            )
            .is_err()
        );
    }
}
