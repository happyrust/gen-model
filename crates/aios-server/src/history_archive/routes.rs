use super::{
    Archive, HistoricalMeshes, blocking,
    integrity::mesh_keys,
    scheduler::Start,
    store::{Generation, Store, valid_mesh},
};
use crate::{ApiError, AppState, handlers};
use aios_database::history::archive_capture;
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

type Service = Arc<Archive>;
pub(super) type Params = BTreeMap<String, String>;
type Reply = Result<Json<Value>, ApiError>;

pub(super) fn resource_error(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        let message = cause.to_string().to_ascii_lowercase();
        message.contains("out of memory")
            || message.contains("could not allocate block")
            || message.contains("memory limit")
    })
}

pub(super) fn unavailable(e: anyhow::Error) -> ApiError {
    log::warn!("历史归档：{e:#}");
    if resource_error(&e) {
        return ApiError::service_unavailable(
            "HISTORY_RESOURCE_EXHAUSTED",
            "历史存储资源不足，已保留上一个完整画面，请稍后重试或联系管理员",
        );
    }
    ApiError::service_unavailable(
        "HISTORY_INCOMPLETE",
        "历史归档不可用或不完整，请检查归档任务及服务日志",
    )
}
fn conflict(e: anyhow::Error) -> ApiError {
    ApiError::coded(StatusCode::CONFLICT, "archive_conflict", e.to_string())
}

fn management() -> Router<Service> {
    Router::new()
        .route("/api/v1/history-archive/status", get(status))
        .route("/api/v1/history-archive/generations", get(catalog))
        .route("/api/v1/history-archive/catalog", get(catalog))
        .route("/api/v1/history-archive/jobs", post(start))
        .route("/api/v1/history-archive/jobs/{id}", get(job))
        .route("/api/v1/history-archive/jobs/{id}/control", post(control))
        .layer(middleware::from_fn(guard))
}

async fn guard(request: Request, next: Next) -> Result<Response, ApiError> {
    if request.method() == Method::POST
        && (!handlers::is_local_peer(&request)
            || request.headers().contains_key(header::ORIGIN)
            || request.headers().contains_key(header::REFERER)
            || request
                .headers()
                .keys()
                .any(|k| k.as_str().starts_with("sec-fetch-")))
    {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "archive_local_only",
            "请通过本机部署代理操作历史归档",
        ));
    }
    Ok(next.run(request).await)
}
async fn status(State(a): State<Service>) -> Reply {
    let mut info = a.status().await.map_err(unavailable)?;
    info["configured"] = json!(a.host.is_some());
    info["schema_version"] = json!(a.schema_version);
    info["legacy_unverified"] = json!(a.schema_version == 3);
    Ok(Json(info))
}
async fn catalog(State(a): State<Service>) -> Reply {
    let mut gs = if let Some(preview) = &a.preview {
        vec![preview.catalog().await.map_err(unavailable)?]
    } else {
        a.generations().await.map_err(unavailable)?
    };
    Generation::hide_sources(&mut gs);
    Ok(Json(
        json!({"schema_version":a.schema_version, "legacy_unverified":a.schema_version == 3,"offline":a.offline,"on_demand":a.preview.is_some(),"project":a.identity.project,"mdb":a.identity.mdb,"namespace":a.identity.namespace,"generations":gs}),
    ))
}
async fn start(State(a): State<Service>, Json(req): Json<Start>) -> Result<Response, ApiError> {
    if a.host.is_none() {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "read_only",
            "离线只读服务",
        ));
    }
    let job = a
        .submit(req, false)
        .await
        .map_err(conflict)?
        .ok_or_else(|| ApiError::conflict("没有可提交任务"))?;
    Ok((StatusCode::ACCEPTED, Json(job)).into_response())
}
async fn job(State(a): State<Service>, Path(id): Path<String>) -> Reply {
    Ok(Json(json!(
        a.job(id)
            .await
            .map_err(|_| ApiError::not_found("归档任务不存在"))?
    )))
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    action: String,
}
async fn control(
    State(a): State<Service>,
    Path(id): Path<String>,
    Json(req): Json<Control>,
) -> Reply {
    if a.host.is_none() {
        return Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "read_only",
            "离线只读服务",
        ));
    }
    Ok(Json(json!(
        a.control(id, req.action).await.map_err(conflict)?
    )))
}

fn history_path(path: &str) -> bool {
    matches!(
        path,
        "node/versions"
            | "node/versions/resolve"
            | "node/history-manifest"
            | "node/history-level"
            | "node/history-tree"
            | "node/diff-summary"
            | "model/versions"
            | "model/history/geometry"
            | "model/history/geometry/batch"
            | "element/versions"
            | "element/attribute-history"
            | "element/attributes-at"
            | "element/attribute-diff"
    )
}

pub(super) fn choose(gs: &[Generation], p: &Params) -> Result<Generation, ApiError> {
    let num = p
        .get("archive_dbnum")
        .or_else(|| p.get("dbnum"))
        .map(|s| s.parse::<u32>())
        .transpose()
        .map_err(|_| ApiError::bad_request("库号无效"))?;
    let target = p.get("generation");
    let g = gs
        .iter()
        .find(|g| {
            num.is_none_or(|n| g.dbnum == n)
                && target.map_or(num.is_some() && g.current, |id| *id == g.generation)
        })
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::NOT_FOUND,
                "ARCHIVE_GENERATION_NOT_FOUND",
                "请选择可用的归档世代",
            )
        })?;
    let mut pinned = g.clone();
    if let Some(rev) = p.get("archive_revision") {
        let parts: Vec<_> = rev.split(':').collect();
        let n = parts
            .get(1)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or_default();
        let at = parts
            .get(2)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or_default();
        if n == 0 || at == 0 || n > g.sessions || *rev != Store::revision(&g.generation, n, at) {
            return Err(stale());
        }
        pinned.sessions = n;
        pinned.last_sesno = at;
        pinned.revision = rev.clone();
    }
    Ok(pinned)
}
pub(super) fn stale() -> ApiError {
    ApiError::coded(
        StatusCode::CONFLICT,
        "SOURCE_CHANGED",
        "历史版本已变化，请重新打开",
    )
}
pub(super) async fn route_query(a: Service, path: String, p: Params) -> Result<Response, ApiError> {
    a.identity.validate(
        p.get("project").map(String::as_str),
        p.get("mdb").map(String::as_str),
        p.get("namespace").map(String::as_str),
    )?;
    let g = choose(&a.generations().await.map_err(unavailable)?, &p)?;
    let generation = g.generation.clone();
    let mut sessions = a
        .with_store(move |db| db.chain(&generation))
        .await
        .map_err(unavailable)?;
    sessions.truncate(g.sessions);
    if sessions.last() != Some(&g.last_sesno) || sessions.len() != g.sessions {
        return Err(stale());
    }
    let geometry = path == "model/history/geometry";
    let archive = a.clone();
    let result = blocking(move || {
        let light = matches!(
            path.as_str(),
            "node/versions"
                | "node/versions/resolve"
                | "element/versions"
                | "element/attribute-history"
                | "model/versions"
        );
        let timeline = if light {
            let target = p.get("refno").map(|r| r.replace('/', "_"));
            let filter = if path == "element/attribute-history" {
                target.as_deref()
            } else {
                None
            };
            Some(a.lock_store()?.timeline(&g, filter)?)
        } else {
            None
        };
        let answer =
            archive_capture::query_shared(g.dbnum, &g.revision, &sessions, &path, &p, |n| {
                if let Some(entries) = &timeline {
                    return entries
                        .get(&n)
                        .cloned()
                        .ok_or_else(|| anyhow::anyhow!("版本摘要不存在"));
                }
                a.frame(&g.generation, n, &path, &p)
            });
        Ok(answer)
    })
    .await
    .map_err(unavailable)?
    .map_err(|e| match e.code {
        "HISTORY_INCOMPLETE" => ApiError::service_unavailable("HISTORY_INCOMPLETE", e.message),
        "SOURCE_CHANGED" => stale(),
        "TIME_BEFORE_OLDEST_SESSION" | "NO_RESOLVABLE_SESSION" => {
            ApiError::coded(StatusCode::UNPROCESSABLE_ENTITY, e.code, e.message)
        }
        "INVALID_PAGE" | "INVALID_FIELD" | "INVALID_SELECTOR" => {
            ApiError::coded(StatusCode::BAD_REQUEST, e.code, e.message)
        }
        _ => handlers::unit_versions_error(e),
    })?;
    if geometry {
        archive
            .verify_meshes(mesh_keys(&result).map_err(unavailable)?)
            .await
            .map_err(unavailable)?;
    }
    let tag = result
        .get("geometryKey")
        .and_then(Value::as_str)
        .and_then(|s| HeaderValue::from_str(&format!("\"{s}\"")).ok());
    let sesno = result.get("sesno").and_then(Value::as_u64);
    let mut resp = Json(result).into_response();
    if let Some(v) = tag {
        resp.headers_mut().insert(header::ETAG, v);
        if let Some(n) = sesno {
            resp.headers_mut().insert("x-sesno", HeaderValue::from(n));
        }
    }
    Ok(resp)
}
pub(super) const PINS: &[&str] = &[
    "generation",
    "archive_revision",
    "archive_dbnum",
    "archive_sesno",
    "archive_base_sesno",
    "archive_a",
    "archive_b",
];

pub(super) fn params(req: &Request) -> Result<Params, ApiError> {
    let bad = || ApiError::bad_request("历史参数重复或无效");
    let Query(pairs) =
        Query::<Vec<(String, String)>>::try_from_uri(req.uri()).map_err(|_| bad())?;
    let mut p = Params::new();
    for (k, v) in pairs {
        if p.insert(k, v).is_some() {
            return Err(bad());
        }
    }
    Ok(p)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ReadSource {
    Live,
    Demand,
    Archive,
}

pub(super) async fn read_source(
    a: Option<&Service>,
    p: &mut Params,
) -> Result<ReadSource, ApiError> {
    use ReadSource::*;
    let source = p.get("history_source").map(String::as_str);
    let pinned = PINS.iter().any(|k| p.contains_key(*k));
    let bad = || ApiError::bad_request("无效或冲突的历史数据来源");
    if !matches!(source, None | Some("live" | "archive" | "auto")) {
        return Err(bad());
    }
    let Some(a) = a else {
        if pinned || source == Some("archive") {
            return Err(ApiError::service_unavailable(
                "ARCHIVE_DISABLED",
                "当前服务未启用归档",
            ));
        }
        return Ok(Live);
    };
    if a.preview.is_some() {
        return if source == Some("live") {
            Err(bad())
        } else {
            Ok(Demand)
        };
    }
    match source {
        Some("archive") => Ok(Archive),
        None | Some("auto") if a.offline => Ok(Archive),
        Some("auto") if pinned => Ok(Archive),
        Some("auto") => {
            let gs = a.generations().await.map_err(unavailable)?;
            let Ok(g) = choose(&gs, p) else {
                return Ok(Demand);
            };
            let n = g.dbnum;
            let synced = blocking(move || archive_capture::inspect(n))
                .await
                .is_ok_and(|s| {
                    s.generation == g.source_key
                        && s.revision == g.source_revision
                        && s.sessions.len() == g.sessions
                        && s.sessions.last() == Some(&g.last_sesno)
                });
            if !synced {
                return Ok(Demand);
            }
            p.insert("generation".into(), g.generation);
            p.insert("archive_revision".into(), g.revision);
            Ok(Archive)
        }
        None if !pinned => Ok(Demand),
        Some("live") if !a.offline && !pinned => Ok(Live),
        _ => Err(bad()),
    }
}

async fn archive_dispatch(
    State(a): State<Service>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let raw = req.uri().path();
    let path = raw.strip_prefix("/api/v1/").unwrap_or("");
    if req.method() == Method::POST && path == "model/history/geometry/batch" {
        return super::batch::dispatch(Some(a), req, next).await;
    }
    if req.method() == Method::GET && history_path(path) {
        let mut p = params(&req)?;
        match read_source(Some(&a), &mut p).await? {
            ReadSource::Live => return Ok(next.run(req).await),
            ReadSource::Demand => return a.demand_query(path.to_owned(), p, req, next).await,
            ReadSource::Archive => {}
        }
        let response = route_query(a, path.to_owned(), p).await?;
        if let Some(tag) = response.headers().get(header::ETAG)
            && req.headers().get(header::IF_NONE_MATCH) == Some(tag)
        {
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(header::ETAG, tag.clone());
            if let Some(n) = response.headers().get("x-sesno") {
                headers.insert("x-sesno", n.clone());
            }
            return Ok((StatusCode::NOT_MODIFIED, headers).into_response());
        }
        return Ok(response);
    }
    if req.method() == Method::GET
        && let Some(name) = raw
            .strip_prefix("/assets/meshes/")
            .or_else(|| raw.strip_prefix("/api/v1/meshes/"))
        && let Some(k) = name.strip_suffix(".mesh")
        && valid_mesh(k)
    {
        if let Some((bytes, _)) = a.mesh(k).await.map_err(unavailable)? {
            return Ok(handlers::web_response("application/octet-stream", bytes));
        }
        if a.host.is_none() {
            return Err(ApiError::not_found("未登记的历史网格"));
        }
    }
    Ok(next.run(req).await)
}
fn disabled(startup_error: Option<&'static str>) -> Json<Value> {
    Json(json!({
        "enabled": false, "offline": false, "jobs": [], "dbnums": [],
        "configured": startup_error.is_some(), "startup_error": startup_error
    }))
}
async fn reject_disabled(req: Request, next: Next) -> Result<Response, ApiError> {
    let path = req.uri().path().strip_prefix("/api/v1/").unwrap_or("");
    if req.method() == Method::POST && path == "model/history/geometry/batch" {
        return super::batch::dispatch(None, req, next).await;
    }
    if history_path(path) {
        read_source(None, &mut params(&req)?).await?;
    }
    Ok(next.run(req).await)
}
pub(crate) fn install(app: Router<AppState>, state: &AppState) -> Router<AppState> {
    let configured = std::env::var_os("AIOS_HISTORY_ARCHIVE_DIR").filter(|p| !p.is_empty());
    let mut startup_error = None;
    if let Some(path) = configured {
        let root = PathBuf::from(path);
        let start = || {
            if aios_database::options::store_mode() != aios_database::options::StoreMode::RocksDb {
                return Err("ARCHIVE_REQUIRES_ROCKSDB");
            }
            if !root.is_absolute() {
                return Err("ARCHIVE_INVALID_DIRECTORY");
            }
            let bin = super::store::runtime().map_err(|_| "ARCHIVE_RUNTIME_MISSING")?;
            if !bin.join(libloading::library_filename("duckdb")).is_file()
                || !bin.join("ducklake.duckdb_extension").is_file()
            {
                return Err("ARCHIVE_RUNTIME_MISSING");
            }
            Archive::open(&root, Some(state.clone())).map_err(|e| {
                log::error!("历史归档未启动，在线服务继续运行：{e:#}");
                "ARCHIVE_OPEN_FAILED"
            })
        };
        match start() {
            Ok(a) => {
                a.start_worker();
                return app
                    .merge(management().with_state(a.clone()))
                    .layer(axum::Extension(HistoricalMeshes::new(a.clone())))
                    .layer(middleware::from_fn_with_state(a, archive_dispatch));
            }
            Err(code) => {
                log::warn!("历史归档未启用：{code}");
                startup_error = Some(code);
            }
        }
    }
    app.route(
        "/api/v1/history-archive/status",
        get(move || async move { disabled(startup_error) }),
    )
        .layer(middleware::from_fn(reject_disabled))
}
async fn asset(State(a): State<Service>, req: Request) -> Response {
    let key = req.uri().path().trim_start_matches('/');
    match key{
        "config.json"|"api/v1/health"=>Json(json!({"history_offline":a.offline,"history_on_demand":a.preview.is_some(),"status":"ok","project":a.identity.project,"mdb":a.identity.mdb,"namespace":a.identity.namespace})).into_response(),
        "assets/config/e3d.project.ron"=>handlers::web_response("text/plain","()"),
        "api/v1/dbnums" if a.preview.is_some() => {
            match a.preview.as_ref().unwrap().catalog().await {
                Ok(g) => Json(json!({"data_face":"on_demand","dbnums":[{"dbnum":g.dbnum,"file_latest_sesno":g.last_sesno}]})).into_response(),
                Err(e) => unavailable(e).into_response(),
            }
        }
        "api/v1/dbnums"=>match a.generations().await{
            Ok(gs)=>Json(json!({"data_face":"archive","dbnums":gs.iter().filter(|g|g.current).map(|g|json!({"dbnum":g.dbnum,"file_latest_sesno":g.last_sesno,"applied_sesno":g.last_sesno,"model_sesno":g.last_sesno})).collect::<Vec<_>>()})).into_response(),
            Err(e)=>unavailable(e).into_response(),
        },
        _=>{
            let key=if key.is_empty(){"index.html"}else{key};
            if let Some(file)=handlers::embedded_web_asset(key){
                if let Some(root)=std::env::var_os("PLANT_UI_WEB_ROOT"){
                    if let Ok(data)=tokio::fs::read(PathBuf::from(root).join(key)).await{return handlers::web_response(file.content_type,data)}
                }
                handlers::web_response(file.content_type,file.bytes)
            }else{StatusCode::NOT_FOUND.into_response()}
        }
    }
}
async fn meshes(
    State(a): State<Service>,
    Json(body): Json<crate::mesh_batch::MeshBatchReq>,
) -> Result<Response, ApiError> {
    if body.lod.unwrap_or(0) != 0 {
        return Err(ApiError::bad_request("历史归档仅提供原网格"));
    }
    let keys = crate::mesh_batch::checked_keys(body)?;
    let s = crate::mesh_batch::batch_with_history(
        None,
        Some(HistoricalMeshes::new(a)),
        keys,
        crate::mesh_batch::MAX_MESH_BATCH_BYTES,
    );
    Ok((
        [(header::CONTENT_TYPE, "application/octet-stream")],
        axum::body::Body::from_stream(s),
    )
        .into_response())
}
fn standalone_router(a: Service) -> Router {
    let mut app = management();
    if let Some(preview) = &a.preview {
        let reads = Router::<handlers::HistoryReadState>::new()
            .route("/api/v1/model/versions", get(handlers::model_versions))
            .route("/api/v1/element/versions", get(handlers::element_versions))
            .route(
                "/api/v1/element/attribute-history",
                get(handlers::element_attribute_history),
            )
            .route(
                "/api/v1/element/attributes-at",
                get(handlers::element_attributes_at),
            )
            .route(
                "/api/v1/element/attribute-diff",
                get(handlers::element_attribute_diff),
            )
            .route("/api/v1/node/versions", get(handlers::node_versions))
            .route(
                "/api/v1/node/versions/resolve",
                get(handlers::node_versions_resolve),
            )
            .route(
                "/api/v1/node/diff-summary",
                get(handlers::node_diff_summary),
            )
            .route(
                "/api/v1/node/history-level",
                get(handlers::node_history_level),
            )
            .route(
                "/api/v1/node/history-tree",
                get(handlers::node_history_tree),
            )
            .route(
                "/api/v1/node/history-manifest",
                get(handlers::node_history_manifest),
            )
            .route(
                "/api/v1/model/history/geometry",
                get(handlers::model_history_geometry),
            );
        app = app.merge(reads.with_state(preview.state.clone()));
    }
    app.route(
        "/api/v1/model/history/geometry/batch",
        post(|| async { StatusCode::NOT_FOUND }),
    )
    .route("/api/v1/meshes/batch", post(meshes))
    .fallback(get(asset))
    .layer(middleware::from_fn_with_state(a.clone(), archive_dispatch))
    .layer(tower_http::compression::CompressionLayer::new())
    .with_state(a)
}
pub async fn serve(root: PathBuf, port: u16) -> anyhow::Result<()> {
    let archive = Archive::open(&root, None)?;
    listen(archive, port).await
}

pub async fn serve_on_demand(
    root: PathBuf,
    port: u16,
    dbnum: u32,
    site: String,
) -> anyhow::Result<()> {
    let preview = super::demand::Preview::new(dbnum, site)?;
    let archive = Archive::open_mode(&root, None, Some(preview))?;
    listen(archive, port).await
}

async fn listen(archive: Service, port: u16) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    if archive.preview.is_some() {
        println!("历史按需服务已就绪，端口 {}", listener.local_addr()?.port());
    } else {
        println!("历史只读服务已就绪，端口 {}", listener.local_addr()?.port());
    }
    axum::serve(
        listener,
        standalone_router(archive).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod integrity_tests {
    use super::*;
    #[test]
    fn out_of_memory_is_not_missing_history() {
        assert!(resource_error(
            &anyhow::anyhow!("DuckLake: Out of Memory Error: Failed to read inlined data")
                .context("load")
        ));
        assert!(!resource_error(&anyhow::anyhow!("缺少清单")));
    }
    use crate::{ServiceIdentity, history_archive::store};
    use axum::{
        body::{Body, to_bytes},
        http::Request as HttpRequest,
    };
    use std::fs;
    use tower::ServiceExt;
    #[tokio::test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    async fn incomplete_archive_never_returns_damaged_single_or_batched_bytes() -> anyhow::Result<()>
    {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("offline");
        let id = ServiceIdentity::new("AMS", "ALL", "1516");
        let path = root.join("meshes/A.mesh");
        {
            let mut db = Store::open(&root, &store::runtime()?, Some(&id))?;
            let expected = store::hash(b"trusted");
            db.db.exec(&format!("INSERT INTO hist.mesh_assets VALUES ('old',711,'A','{expected}'),('old',711,'B','{expected}')"))?;
            fs::write(&path, b"damaged")?;
            fs::write(root.join("meshes/B.mesh"), b"trusted")?;
            fs::write(root.join("meshes/unregistered.mesh"), b"loose")?;
        }
        let a = Archive::open(&root, None)?;
        let app = standalone_router(a.clone());
        for (key, expected) in [("A", 503), ("B", 200), ("unregistered", 404)] {
            for prefix in ["/assets/meshes/", "/api/v1/meshes/"] {
                let resp = app
                    .clone()
                    .oneshot(HttpRequest::get(format!("{prefix}{key}.mesh")).body(Body::empty())?)
                    .await?;
                assert_eq!(resp.status().as_u16(), expected);
                let bytes = to_bytes(resp.into_body(), 4096).await?;
                assert_ne!(bytes.as_ref(), b"damaged");
                if expected == 200 {
                    assert_eq!(bytes.as_ref(), b"trusted");
                }
            }
        }
        let r = app
            .clone()
            .oneshot(
                HttpRequest::post("/api/v1/meshes/batch")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"keys":["A","B","unregistered"]}"#))?,
            )
            .await?;
        assert_eq!(r.status(), 200);
        let bytes = to_bytes(r.into_body(), 4096).await?;
        assert_eq!(bytes[8], 2);
        assert_eq!(bytes[24], 0);
        assert_eq!(&bytes[40..47], b"trusted");
        assert_eq!(bytes[48], 1);
        assert!(!bytes.windows(7).any(|w| w == b"damaged"));
        assert!(a.verify_meshes(["A".to_string()]).await.is_err());
        assert_eq!(fs::read(path)?, b"damaged");
        Ok(())
    }
}

#[cfg(test)]
mod pilot_batch {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    #[tokio::test]
    #[ignore = "requires AIOS_DUCKDB_DIR"]
    async fn batch_uses_pinned_prefix_without_live_source() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let id = crate::ServiceIdentity::new("TEST", "ALL", "n");
        let mut db = Store::open(root, &super::super::store::runtime()?, Some(&id))?;
        let units=["24384_1","24384_2"].map(|k|json!({"unit_refno":k,"geometry":{
            "unit_refno":k,"dbnum":8000,"sesno":1,"geometryKey":format!("g:{k}"),"instances":[],"tubes":[],"stats":{"failed":0}}}));
        let frame =
            super::super::store::example(json!({"format":1,"dbnum":8000,"sesno":1,"previous":null,
            "revision":"v","units":units,"meshes":[],"nodes":[],"attributes":{},"changes":[]}));
        db.put("g", "s", &frame, None, &Default::default(), 50)?;
        drop(db);
        let app = standalone_router(Archive::open(root, None)?);
        let post = |ids: Vec<&str>, rev: &str| {
            let body = json!({"unit_refnos":ids,"dbnum":8000,"sesno":1,"manifest_revision":rev});
            app.clone().oneshot(Request::post("/api/v1/model/history/geometry/batch?history_source=archive&generation=g&archive_dbnum=8000&archive_revision=g:1:1")
                .header("content-type","application/json").body(Body::from(body.to_string())).unwrap())
        };
        let response = post(vec!["24384/2", "24384_1"], "g:1:1").await?;
        assert_eq!(response.status(), 200);
        let data: Value = serde_json::from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        assert_eq!(data["items"][0]["unit_refno"], "24384_2");
        assert_eq!(data["items"][1]["unit_refno"], "24384_1");
        assert_eq!(
            post(vec!["24384/2", "24384_2"], "g:1:1").await?.status(),
            400
        );
        assert_eq!(post(vec!["24384/2"], "other").await?.status(), 409);
        assert_eq!(
            post(vec!["24384/2", "24384/9"], "g:1:1").await?.status(),
            404
        );
        assert_eq!(post(vec!["24384/2"; 17], "g:1:1").await?.status(), 400);
        Ok(())
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    #[test]
    fn disabled_status_distinguishes_unconfigured_and_failed_without_paths() {
        let Json(off) = disabled(None);
        assert_eq!(off["configured"], false);
        assert!(off["startup_error"].is_null());
        let Json(failed) = disabled(Some("ARCHIVE_OPEN_FAILED"));
        assert_eq!(failed["configured"], true);
        assert_eq!(failed["startup_error"], "ARCHIVE_OPEN_FAILED");
        for status in [off, failed] {
            assert_eq!(status["enabled"], false);
            assert_eq!(status["jobs"], json!([]));
            assert_eq!(status["dbnums"], json!([]));
        }
    }

    #[tokio::test]
    async fn disabled_never_serves_live_for_archive_pins() -> anyhow::Result<()> {
        const PATH: &str = "/api/v1/model/history/geometry/batch";
        let app = Router::new()
            .route(PATH, post(|body: String| async move { body }))
            .route("/api/v1/node/history-tree", get(|| async { "live" }))
            .layer(middleware::from_fn(reject_disabled));
        let batch = |query: &str, body: &str| {
            app.clone().oneshot(
                Request::post(format!("{PATH}{query}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
        };
        for field in [
            "history_source",
            "generation",
            "archive_revision",
            "archive_dbnum",
            "archive_sesno",
            "archive_a",
            "archive_b",
            "archive_base_sesno",
        ] {
            let value = if field == "history_source" {
                "archive"
            } else {
                "3"
            };
            let q = format!("?{field}={value}");
            let body = json!({(field):value}).to_string();
            let single = app
                .clone()
                .oneshot(Request::get(format!("/api/v1/node/history-tree{q}")).body(Body::empty())?)
                .await?;
            for r in [batch("", &body).await?, batch(&q, "{}").await?, single] {
                assert_eq!(r.status(), 503, "{field}");
                let data: Value = serde_json::from_slice(&to_bytes(r.into_body(), 8192).await?)?;
                assert_eq!(data["code"], "ARCHIVE_DISABLED");
            }
        }
        for q in ["", "?history_source=auto", "?history_source=live"] {
            let body = r#"{ "dbnum":8000,"unit_refnos":["24384/1"] }"#;
            let r = batch(q, body).await?;
            assert_eq!(r.status(), 200);
            assert_eq!(
                to_bytes(r.into_body(), 8192).await?.as_ref(),
                body.as_bytes()
            );
        }
        assert_eq!(
            batch("?history_source=live", r#"{"history_source":"archive"}"#)
                .await?
                .status(),
            400
        );
        assert_eq!(
            batch("?generation=1&generation=2", "{}").await?.status(),
            400
        );
        assert_eq!(
            batch(
                "",
                r#"{"history_source":"archive","history_source":"live"}"#
            )
            .await?
            .status(),
            400
        );
        Ok(())
    }
}
