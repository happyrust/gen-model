use super::{ApiError, AppState, project_meta::is_redacted_key};
use aios_database::increment_verification::{DetailFilter, Filter, Policy, Service};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    middleware,
    routing::{get, post},
};
use serde_json::Value;

type Response = Result<Json<Value>, ApiError>;

pub(crate) fn routes(state: &AppState) -> Router<AppState> {
    service(state).start();
    Router::new()
        .route("/api/v1/increment-verifications", get(list))
        .route(
            "/api/v1/increment-verifications/settings",
            get(settings).put(configure),
        )
        .route("/api/v1/increment-verifications/{key}", get(detail))
        .route("/api/v1/increment-verifications/{key}/report", get(report))
        .route(
            "/api/v1/increment-verifications/{key}/samples",
            get(samples),
        )
        .route("/api/v1/increment-verifications/{key}/retry", post(retry))
        .route_layer(middleware::from_fn(local_agent))
}

async fn local_agent(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Result<axum::response::Response, ApiError> {
    // The authenticated deploy agent opens a new backend connection. Reject
    // direct browser requests even from a browser running on this machine.
    if !peer.ip().to_canonical().is_loopback()
        || request.headers().contains_key(axum::http::header::ORIGIN)
        || request.headers().contains_key("sec-fetch-site")
    {
        return Err(ApiError::coded(
            axum::http::StatusCode::FORBIDDEN,
            "verification.loopback_only",
            "请通过已登录的部署面板访问校核数据",
        ));
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

// Apply the same policy to the visible rows, JSON export, regression samples
// and CSV (derived from the JSON report). Comparison uses the original values.
fn protect(mut body: Value) -> Value {
    for path in ["/items", "/report/findings", "/report/samples"] {
        let Some(rows) = body.pointer_mut(path).and_then(Value::as_array_mut) else {
            continue;
        };
        for row in rows {
            if row["field"].as_str().is_some_and(is_redacted_key) {
                for col in ["expected", "actual", "rebuilt"] {
                    if !row[col].is_null() {
                        row[col] = Value::from("已脱敏");
                    }
                }
            }
        }
    }
    body
}

fn service(s: &AppState) -> Service {
    Service::new(&s.identity.project, &s.identity.mdb, &s.identity.namespace)
}
fn durable(s: &AppState) -> Result<Service, ApiError> {
    if !aios_database::options::store_mode().is_durable() {
        return Err(ApiError::service_unavailable(
            "verification.durable_required",
            "增量验证需要持久化 RocksDB",
        ));
    }
    Ok(service(s))
}
fn err(error: anyhow::Error) -> ApiError {
    let text = error.to_string();
    match text.as_str() {
        "任务不存在" => ApiError::not_found(text),
        "无效的验证编号" | "执行次数无效" => ApiError::bad_request(text),
        "配置版本冲突，请刷新" | "任务执行中或已被重验" | "该次执行尚无可下载报告" => {
            ApiError::conflict(text)
        }
        "服务未编译 rvm_verify" | "需要 ingest 数据面" | "E3D Design TTY 需要 Windows 执行环境" => {
            ApiError::service_unavailable("verification.unavailable", text)
        }
        _ => ApiError::service_unavailable(
            "verification.storage",
            "校核记录或证据暂不可读，请稍后重试",
        ),
    }
}
async fn settings(State(s): State<AppState>) -> Response {
    service(&s).settings().await.map(Json).map_err(err)
}
async fn retry(State(s): State<AppState>, Path(key): Path<String>) -> Response {
    durable(&s)?.retry(&key).await.map(Json).map_err(err)
}
async fn configure(State(s): State<AppState>, Json(p): Json<Policy>) -> Response {
    p.validate()
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    durable(&s)?.configure(p).await.map(Json).map_err(err)
}
async fn list(State(s): State<AppState>, Query(q): Query<Filter>) -> Response {
    durable(&s)?.list(q).await.map(Json).map_err(err)
}
async fn detail(
    State(s): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<DetailFilter>,
) -> Response {
    durable(&s)?
        .detail(&key, q, false)
        .await
        .map(protect)
        .map(Json)
        .map_err(err)
}
async fn report(
    State(s): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<DetailFilter>,
) -> Response {
    durable(&s)?
        .detail(&key, q, true)
        .await
        .map(protect)
        .map(Json)
        .map_err(err)
}
async fn samples(
    State(s): State<AppState>,
    Path(key): Path<String>,
    Query(q): Query<DetailFilter>,
) -> Response {
    let mut v = protect(durable(&s)?.detail(&key, q, true).await.map_err(err)?);
    let Some(samples) = v.pointer_mut("/report/samples") else {
        return Err(ApiError::conflict("本次执行尚无回归样本"));
    };
    Ok(Json(samples.take()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        extract::ConnectInfo,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    #[test]
    fn protects_all_downloads() {
        let row = serde_json::json!({"field":":PassWord","expected":"value1","actual":"value2","rebuilt":"value3"});
        let body = protect(
            serde_json::json!({"items":[row,{"field":"NAME","actual":"ok"}],
            "report":{"findings":[row],"samples":[row]}}),
        );
        assert!(!body.to_string().contains("value"));
        assert_eq!(body["items"][1]["actual"], "ok");
    }
    #[tokio::test]
    async fn browser_requests_cannot_bypass_the_deployment_panel() {
        for (header, value) in [
            ("origin", "null"),
            ("sec-fetch-site", "same-origin"),
            ("sec-fetch-site", "cross-site"),
        ] {
            let app = Router::new()
                .route("/", get(|| async { "ok" }).post(|| async { "ok" }))
                .layer(middleware::from_fn(local_agent));
            for method in ["GET", "POST"] {
                let req = Request::builder()
                    .uri("/")
                    .method(method)
                    .header(header, value)
                    .extension(ConnectInfo(std::net::SocketAddr::from((
                        std::net::Ipv4Addr::LOCALHOST,
                        0,
                    ))))
                    .body(Body::empty())
                    .unwrap();
                assert_eq!(
                    app.clone().oneshot(req).await.unwrap().status(),
                    StatusCode::FORBIDDEN
                );
            }
        }
    }

    #[tokio::test]
    async fn only_local_agent_can_see_details_or_write() {
        for addr in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "192.0.2.1"] {
            let peer = std::net::SocketAddr::new(addr.parse().unwrap(), 0);
            for method in ["GET", "PUT"] {
                let app = Router::new()
                    .route("/", get(|| async { "ok" }).put(|| async { "ok" }))
                    .layer(middleware::from_fn(local_agent));
                let req = Request::builder()
                    .uri("/")
                    .method(method)
                    .extension(ConnectInfo(peer))
                    .body(Body::empty())
                    .unwrap();
                let res = app.oneshot(req).await.unwrap();
                if addr == "192.0.2.1" {
                    assert_eq!(res.status(), StatusCode::FORBIDDEN);
                } else {
                    assert_eq!(res.status(), StatusCode::OK);
                    assert_eq!(res.headers()["cache-control"], "no-store");
                }
            }
        }
    }
}
