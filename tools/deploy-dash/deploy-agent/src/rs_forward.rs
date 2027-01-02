//! `/v1/rs-server/users`：查询当前站点的 `rs-server` `/forward` 测试人员清单。
//!
//! - 真站点转发到 `127.0.0.1:<rs_server_port>/api/v1/forward/users`，附带站点内部令牌
//!   （`<site_root>/run/gui/rs_rules.token` -> `X-Internal-Rules-Token`）。
//! - 模拟站点返回确定性样例人员，供离线走查与 `webcheck` 验证。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use deploy_dash_proto as proto;
use proto::{RsForwardUser, RsForwardUsersReply};
use serde::Deserialize;

use crate::http::{Request, Response};
use crate::meta_rules::{err, operator_from_req, read_rs_rules_token, rs_server_port, send_rs_server_raw};
use crate::server::{Shared, Site};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    match segs {
        ["v1", "rs-server", "users"] => Some("GET"),
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpstreamForwardUsersReply {
    source: String,
    users: Vec<RsForwardUser>,
    #[serde(default)]
    fallback_reason: Option<String>,
}

fn mock_users_reply() -> RsForwardUsersReply {
    RsForwardUsersReply {
        schema: proto::SCHEMA,
        source: "puhua".to_string(),
        users: vec![
            RsForwardUser {
                code: "KANGWP".to_string(),
                name: "康文平".to_string(),
                forward_key: "87825147060BDAA6E940623D3EDFA2ED".to_string(),
            },
            RsForwardUser {
                code: "ZHANGSAN".to_string(),
                name: "张三".to_string(),
                forward_key: "1B8D6A548E24B89B5E2E2B92602F2D3A".to_string(),
            },
            RsForwardUser {
                code: "LISI".to_string(),
                name: "李四".to_string(),
                forward_key: "7C92796809823C7F8E8A707C0D6B8E90".to_string(),
            },
        ],
        fallback_reason: None,
    }
}

pub(crate) async fn handle(_sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    if segs.as_slice() != ["v1", "rs-server", "users"] {
        return err(404, proto::error_code::NOT_FOUND, "没有这个端点");
    }
    if req.method != "GET" {
        return err(405, proto::error_code::METHOD_NOT_ALLOWED, "这个端点只认 GET").with_header("Allow", "GET");
    }

    if site.mock {
        return Response::json(200, proto::encode(&mock_users_reply()));
    }

    let port = match rs_server_port(site) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let operator = operator_from_req(req);
    forward_to_port(site.root(), port, &operator).await
}

async fn forward_to_port(site_root: &Path, port: u16, operator: &str) -> Response {
    let token = read_rs_rules_token(site_root);
    let resp = send_rs_server_raw(
        "GET",
        port,
        "/api/v1/forward/users",
        "application/json",
        &[],
        token.as_deref(),
        operator,
        REQUEST_TIMEOUT,
    )
    .await;

    if resp.status == 404 {
        return err(404, "rs_server_users_unsupported", "当前站点 rs-server 尚未升级，暂不支持查询人员列表");
    }
    if resp.status != 200 {
        return resp;
    }

    let parsed: UpstreamForwardUsersReply = match serde_json::from_slice(&resp.body) {
        Ok(v) => v,
        Err(e) => return err(502, "bad_gateway", format!("rs-server 人员清单格式无效：{e}")),
    };
    Response::json(
        200,
        proto::encode(&RsForwardUsersReply {
            schema: proto::SCHEMA,
            source: parsed.source,
            users: parsed.users,
            fallback_reason: parsed.fallback_reason,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AgentConfig;
    use crate::mock::{MockBackend, MockOptions};
    use crate::server::start_agent;
    use crate::token::{self, Token};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn http_get(addr: std::net::SocketAddr, path: &str, tok: Option<&str>) -> (u16, String) {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let mut req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nX-Client: unit\r\n");
        if let Some(t) = tok {
            req.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).await.unwrap();
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8_lossy(&raw[..split]);
        let status: u16 = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, String::from_utf8_lossy(&raw[split + 4..]).into_owned())
    }

    #[tokio::test]
    async fn mock_agent_serves_users_and_requires_token_even_when_open() {
        let root = std::env::temp_dir().join(format!("deploy-agent-rs-users-mock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.single_instance = false;
        cfg.protect_token_file = false;
        cfg.unauthorized_delay = Duration::from_millis(10);
        cfg.no_auth = true;
        cfg.write_agent_log = false;
        let tok = "fake-rs-users-token-0123456789";
        token::write(&cfg.token_path(), &Token::from_text(tok), false).unwrap();

        let h = start_agent(cfg, Box::new(MockBackend::new(MockOptions::default()))).await.unwrap();
        let addr = h.local_addr();

        // Even with allow_unauthenticated_reads, /v1/rs-server/users must reject missing token.
        let (unauth_status, _) = http_get(addr, "/v1/rs-server/users", None).await;
        assert_eq!(unauth_status, 401);

        let (ok_status, ok_body) = http_get(addr, "/v1/rs-server/users", Some(tok)).await;
        assert_eq!(ok_status, 200);
        let reply: RsForwardUsersReply = serde_json::from_str(&ok_body).unwrap();
        assert_eq!(reply.schema, proto::SCHEMA);
        assert_eq!(reply.source, "puhua");
        assert_eq!(reply.users[0].code, "KANGWP");
        assert_eq!(reply.users[0].forward_key, "87825147060BDAA6E940623D3EDFA2ED");

        h.shutdown().await;
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn real_proxy_forwards_token_handles_404_and_offline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let root = std::env::temp_dir().join(format!("deploy-agent-rs-users-real-{port}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("run").join("gui")).unwrap();
        std::fs::write(root.join("run").join("gui").join("rs_rules.token"), "tok-abc").unwrap();

        let srv = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_text = String::from_utf8_lossy(&buf[..n]);
                assert!(req_text.starts_with("GET /api/v1/forward/users "));
                assert!(req_text.contains("X-Internal-Rules-Token: tok-abc"));
                let resp = if idx == 0 {
                    let body = r#"{"source":"pdms","users":[{"code":"KANGWP","name":"","forwardKey":"87825147060BDAA6E940623D3EDFA2ED"}],"fallbackReason":"未连接布置平台"}"#;
                    format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body)
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found".to_string()
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.unwrap();
            }
        });

        let ok = forward_to_port(&root, port, "unit").await;
        assert_eq!(ok.status, 200);
        let parsed: RsForwardUsersReply = serde_json::from_slice(&ok.body).unwrap();
        assert_eq!(parsed.schema, proto::SCHEMA);
        assert_eq!(parsed.source, "pdms");
        assert_eq!(parsed.users[0].code, "KANGWP");

        let unsupported = forward_to_port(&root, port, "unit").await;
        assert_eq!(unsupported.status, 404);
        let err_json: serde_json::Value = serde_json::from_slice(&unsupported.body).unwrap();
        assert_eq!(err_json["error"], "rs_server_users_unsupported");

        srv.await.unwrap();
        let offline = forward_to_port(&root, port, "unit").await;
        assert_eq!(offline.status, 503);
        let off_json: serde_json::Value = serde_json::from_slice(&offline.body).unwrap();
        assert_eq!(off_json["error"], "rs_server_offline");

        let _ = std::fs::remove_dir_all(&root);
    }
}
