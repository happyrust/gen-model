use std::str::FromStr;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState};
use super::*;

pub async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    let web_options = aios_database::get_db_option_ext();
    let http_bind_addr = crate::runtime_http_api_addr(
        web_options.http_api_addr.as_deref(),
        &web_options.server_release_ip,
    );
    let http_public_addr =
        crate::public_http_addr(&http_bind_addr, web_options.http_public_addr.as_deref());
    let ctx = aios_database::runtime_exec::runtime_status::HealthHttpContext {
        project: state.identity.project.clone(),
        mdb: state.identity.mdb.clone(),
        namespace: state.identity.namespace.clone(),
        http_bind_addr,
        http_public_addr,
        static_assets: state.static_assets,
        capabilities: model_capabilities(),
    };
    let mut health = aios_database::runtime_exec::runtime_status::collect_health(
        &state.increment,
        state.element_attributes.health(),
        ctx,
    ).await;
    health["update_work"] = state.update_work.snapshot();
    Json(health)
}

/// GET /api/v1/trace — 取进程内的增量链路追踪环形缓存。
/// 之所以要有它：任务终态不落库，服务一拆栈证据就全没了。2026-08-17 的两次
pub async fn trace(
    State(state): State<AppState>,
    Query(query): Query<TraceQuery>,
) -> Json<serde_json::Value> {
    Json(state.increment.debug_snapshot(
        query.dbnum,
        query.limit.unwrap_or(0),
    ))
}

#[derive(Debug, Deserialize)]
pub struct TraceQuery {
    pub dbnum: Option<u32>,
    pub limit: Option<usize>,
}

/// GET /api/v1/error-log — 落盘错误事件的统一时间线。
/// 合并 `logs/` 下两个文件族：批次失败与 park（`batch-failures-*.jsonl`）、队列
/// 停滞（`queue-stalls-*.jsonl`）。合并是这个端点的全部意义——8191 批次失败与
/// 30999 队列停滞是同一件事的两端，分成两个文件看，人得自己在脑子里按时刻并一遍。
/// 与 `/api/v1/tasks` 的分工：那边的回执更全（整份 `DataBatchTaskResult`），但它
/// 活在进程内存里，重启即清空——而人发现「怎么一直不动」时，往往已经重启过一次
/// `limit` 缺省 40、上限 200：一条记录带全部 warnings，净窗口的口径标注一条就上
pub async fn error_log(
    State(state): State<AppState>,
    Query(query): Query<ErrorLogQuery>,
) -> Json<serde_json::Value> {
    let kinds = query
        .kind
        .as_deref()
        .map(|kind| vec![kind])
        .unwrap_or_default();
    let project = query.project_filter(&state);
    Json(aios_database::runtime_exec::batch_failure_log::recent(
        &kinds,
        project.as_deref(),
        query.dbnum,
        query.limit.unwrap_or(40).min(200),
    ))
}

#[derive(Debug, Deserialize)]
pub struct ErrorLogQuery {
    /// 记录的 `event` 值：`batch_failure` / `batch_park` / `queue_stall`。
    pub kind: Option<String>,
    pub dbnum: Option<u32>,
    pub limit: Option<usize>,
    /// 缺省 = 只看本服务登录的项目；`all` = 不筛；其余值 = 指定项目。
    pub project: Option<String>,
}

impl ErrorLogQuery {
    /// 默认只给本服务这个项目的记录：这本账落在进程工作目录下、跨配置改动活着，
    /// 同一个目录先后跑过两个 `project_name` 时，`?dbnum=8191` 会把上一份配置留下
    /// 知道它登录的是哪个项目，这件事不该问人；要看全部显式 `?project=all`。
    fn project_filter(&self, state: &AppState) -> Option<String> {
        match self.project.as_deref() {
            Some("all") => None,
            Some(explicit) => Some(explicit.to_string()),
            None => Some(state.identity.project.clone()),
        }
    }
}

/// GET /api/v1/batch-failures — 只读同名那一族（`batch-failures-*.jsonl`）。
/// 与 [`error_log`] 的分界就是名字本身：这条只回答「批次失败与 park」，那条把队列
pub async fn batch_failures(
    State(state): State<AppState>,
    Query(query): Query<ErrorLogQuery>,
) -> Json<serde_json::Value> {
    let project = query.project_filter(&state);
    Json(aios_database::runtime_exec::batch_failure_log::recent(
        &["batch_failure", "batch_park"],
        project.as_deref(),
        query.dbnum,
        query.limit.unwrap_or(20).min(200),
    ))
}

/// POST /api/v1/query — the fixed read-only MCP query contract over HTTP.
pub async fn query(
    State(state): State<AppState>,
    Json(request): Json<QueryReq>,
) -> Result<Json<aios_database::query_service::QueryResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    state
        .queries
        .execute(&request.tool, request.arguments)
        .await
        .map(Json)
        .map_err(ApiError::from_query)
}

#[derive(Debug, Default, Deserialize)]
pub struct TreeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub refno: Option<String>,
    /// `/tree/roots` 的根 noun 过滤（`SITE,APPLDW`、分组入口 `GPWL`）；缺省 `SITE`。见 [`requested_root_nouns`]。
    #[serde(default)]
    pub nouns: Option<String>,
    /// `/tree/children` 的视图：`1` / `true` 回解析视图（GPWL / GPSET 的 GPITEM 换成 `GPREF` 指向的
    #[serde(default)]
    pub resolved: Option<String>,
    /// 模型树数据源：`direct`（默认，e3d-io 直读项目数据）或 `db`（SurrealDB 查询接口）。
    #[serde(default)]
    pub source: Option<String>,
}

/// `resolved=`：缺省 / 空 / `0` / `false` 是存储视图，`1` / `true` 是解析视图；别的值 400，
pub(crate) fn tree_resolved_view(request: &TreeReq) -> Result<bool, ApiError> {
    match request.resolved.as_deref().map(str::trim) {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(value) if value.eq_ignore_ascii_case("false") => Ok(false),
        Some(value) if value.eq_ignore_ascii_case("true") => Ok(true),
        Some(value) => Err(ApiError::bad_request(format!(
            "resolved 只接受 1 / 0 / true / false: {value}"
        ))),
    }
}

pub(crate) fn tree_refno(request: &TreeReq) -> Result<RefU64, ApiError> {
    let raw = request
        .refno
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("缺少 refno"))?;
    RefU64::from_str(raw).map_err(|_| {
        ApiError::bad_request(format!(
            "refno 格式非法（应为 a/b，如 24381/100677）: {raw}"
        ))
    })
}

/// 树节点外包一格 `dbnum`。
/// `EleTreeNode` 是 aios_core 的类型，plant-ui 用 serde 原样解它，所以不在类型上加字段
/// ——在 JSON 层外包一格，多余字段旧消费者照旧忽略。浏览器端（plant3d-web）的缓存、
/// 可见性、选中全按 dbnum 分桶，而 refno 的前半段只是 ref0，不是库号（见
pub(crate) fn tree_nodes_with_dbnum(
    service: &aios_database::model_domain::direct_tree::DirectTreeService,
    nodes: Vec<aios_core::pdms_types::EleTreeNode>,
) -> Result<Vec<Value>, ApiError> {
    nodes
        .into_iter()
        .map(|node| tree_node_value(&node, service.dbnum_of(node.refno.refno())))
        .collect()
}

pub(crate) fn db_tree_nodes_to_json(
    rows: Vec<aios_database::runtime_exec::db_tree::DbTreeNode>,
) -> Result<Vec<Value>, ApiError> {
    rows.into_iter()
        .map(|row| tree_node_value(&row.node, row.dbnum))
        .collect()
}

/// GET /api/v1/tree/roots[?nouns=SITE,APPLDW] — roots decoded from DESI files by e3d-io or queried from SurrealDB (`?source=db`).
/// 库的 WORLD 直接成员里有两类生成根：`SITE` 与 `APPLDW`，构件集合互不重叠、合起来才是整库
/// 逐库读 WORL 成员表是文件 I/O，放 `spawn_blocking`。
pub async fn tree_roots(
    State(state): State<AppState>,
    Query(request): Query<TreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::runtime_exec::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    let nouns = requested_root_nouns(request.nouns.as_deref())?;
    if source == aios_database::runtime_exec::db_tree::TreeSource::Db {
        aios_database::runtime_exec::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let extra = aios_database::options::extra_element_dbnums();
        let rows = aios_database::runtime_exec::db_tree::db_tree_roots_on(
            &aios_core::SUL_DB,
            &state.identity.mdb,
            &nouns,
            &extra,
        )
        .await
        .map_err(ApiError::from_domain)?;
        let nodes = db_tree_nodes_to_json(rows)?;
        return Ok(Json(json!({
            "source": "db",
            "project": state.identity.project,
            "mdb": state.identity.mdb,
            "nouns": nouns,
            "nodes": nodes,
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let worker = service.clone();
    let nouns_for_scan = nouns.clone();
    let nodes = tokio::task::spawn_blocking(move || {
        let nouns = nouns_for_scan
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        worker.roots_of_nouns(&nouns)
    })
    .await
    .map_err(|error| ApiError::from_domain(anyhow::anyhow!("tree roots 任务异常结束: {error}")))?
    .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let nodes = tree_nodes_with_dbnum(&service, nodes)?;
    Ok(Json(json!({
        "source": "direct",
        "project": service.project(),
        "mdb": service.mdb(),
        "nouns": nouns,
        "nodes": nodes,
    })))
}

/// `/tree/roots` 的 `nouns=` 过滤：缺省 `["SITE"]`，接受 `SITE` / `APPLDW` / `GPWL`（大小写不敏感）。
pub(crate) fn requested_root_nouns(raw: Option<&str>) -> Result<Vec<String>, ApiError> {
    let Some(raw) = raw else {
        return Ok(vec!["SITE".to_string()]);
    };
    let mut out = Vec::new();
    for noun in raw
        .split(',')
        .map(str::trim)
        .filter(|noun| !noun.is_empty())
    {
        let upper = noun.to_ascii_uppercase();
        if upper != "SITE" && upper != "APPLDW" && upper != "GPWL" {
            return Err(ApiError::bad_request(format!(
                "nouns 只接受 SITE / APPLDW（WORLD 直接成员里的生成根）与 GPWL（分组入口）: {noun}"
            )));
        }
        if !out.contains(&upper) {
            out.push(upper);
        }
    }
    if out.is_empty() {
        return Err(ApiError::bad_request(
            "nouns 不能为空；要整库口径请写 nouns=SITE,APPLDW".to_string(),
        ));
    }
    Ok(out)
}

/// GET /api/v1/tree/nouns — 当前 MDB 设计库里出现过的全部 noun 与元素数（按名升序），
/// 供模型树类型筛选的下拉。读的是各库已建的类型索引，不遍历树。
pub async fn tree_nouns(
    State(state): State<AppState>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request)?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let worker = service.clone();
    let census = tokio::task::spawn_blocking(move || worker.noun_census())
        .await
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("tree nouns 任务异常结束: {error}")))?
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let nouns = census
        .into_iter()
        .map(|(noun, count)| json!({ "noun": noun, "count": count }))
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "project": service.project(),
        "mdb": service.mdb(),
        "nouns": nouns,
    })))
}

/// GET /api/v1/tree/children?refno=a/b — exact stored member order.
/// 逐成员解析元素记录是文件 I/O（大成员表更明显），放 `spawn_blocking`。
pub async fn tree_children(
    State(state): State<AppState>,
    Query(request): Query<TreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::runtime_exec::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    let parent = tree_refno(&request)?;
    let resolved = tree_resolved_view(&request)?;
    if source == aios_database::runtime_exec::db_tree::TreeSource::Db {
        aios_database::runtime_exec::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let rows = aios_database::runtime_exec::db_tree::db_tree_children_on(&aios_core::SUL_DB, parent)
            .await
            .map_err(ApiError::from_domain)?;
        let nodes = db_tree_nodes_to_json(rows)?;
        return Ok(Json(json!({
            "source": "db",
            "parent": RefnoEnum::from(parent).to_pdms_str(),
            "view": "stored",
            "nodes": nodes,
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    if resolved {
        return tree_children_resolved(&state.increment, service, parent).await;
    }
    let worker = service.clone();
    let nodes = tokio::task::spawn_blocking(move || worker.children(parent))
        .await
        .map_err(|error| {
            ApiError::from_domain(anyhow::anyhow!("tree children 任务异常结束: {error}"))
        })?
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let nodes = tree_nodes_with_dbnum(&service, nodes)?;
    Ok(Json(json!({
        "source": "direct",
        "parent": RefnoEnum::from(parent).to_pdms_str(),
        "view": "stored",
        "nodes": nodes,
    })))
}

/// `/tree/children?resolved=1`：分组父节点的行换成解析成员（契约见
pub(crate) async fn tree_children_resolved(
    increment: &aios_database::runtime_exec::increment_host::IncrementHost,
    service: std::sync::Arc<aios_database::model_domain::direct_tree::DirectTreeService>,
    parent: RefU64,
) -> Result<Json<serde_json::Value>, ApiError> {
    let worker = service.clone();
    let layer = tokio::task::spawn_blocking(move || worker.resolved_children(parent))
        .await
        .map_err(|error| {
            ApiError::from_domain(anyhow::anyhow!("tree children 任务异常结束: {error}"))
        })?
        .map_err(|e| ApiError::from_domain_on(increment, e))?;
    resolved_children_body(parent, &layer, |refno| service.dbnum_of(refno)).map(Json)
}

pub(crate) use aios_database::runtime_exec::model_records::unresolved_slots_json;

/// [`tree_children_resolved`] 的回执本体。与取数分开，分组契约的响应快照（`tests/fixtures/group-contract/`）
pub(crate) fn resolved_children_body(
    parent: RefU64,
    layer: &aios_database::model_domain::direct_tree::ResolvedChildren,
    dbnum_of: impl Fn(RefU64) -> Option<u32>,
) -> Result<Value, ApiError> {
    let mut nodes = layer
        .nodes
        .iter()
        .map(|row| tree_node_value(&row.node, dbnum_of(row.node.refno.refno())))
        .collect::<Result<Vec<_>, _>>()?;
    for (value, row) in nodes.iter_mut().zip(&layer.nodes) {
        // 三键（`via` / `secondary` / `rule`）按行类型独立决定，不能共用一个守卫：
        // `via == None` 有两种行——主链子节点与规则成员。旧写法
        // `if let (Some(via), Some(object)) = (row.via, ...)` 把两者一起吞掉，于是规则成员
        if !row.rule && row.via.is_none() {
            // 主链子节点：三个键都不出现（是缺失，不是 `null`）。VAL-CONTRACT-001。
            continue;
        }
        let Some(object) = value.as_object_mut() else {
            continue;
        };
        // 规则成员没有经由的 GPITEM，但 `via` 这个键**必须出现**且值为 `null`
        object.insert(
            "via".into(),
            match row.via {
                Some(via) => json!(RefnoEnum::from(via)),
                None => Value::Null,
            },
        );
        object.insert("secondary".into(), json!(true));
        object.insert("rule".into(), json!(row.rule));
    }
    let mut body = json!({
        "source": "direct",
        "parent": RefnoEnum::from(parent).to_pdms_str(),
        "view": "resolved",
        "nodes": nodes,
    });
    if !layer.unresolved.is_empty() {
        body["unresolved"] = Value::Array(unresolved_slots_json(&layer.unresolved));
    }
    Ok(body)
}

/// 树行的线上形状：`EleTreeNode` 原样序列化，再补只有服务端答得出的库号（见 [`tree_nodes_with_dbnum`]）。
pub(crate) fn tree_node_value(
    node: &aios_core::pdms_types::EleTreeNode,
    dbnum: Option<u32>,
) -> Result<Value, ApiError> {
    let mut value =
        serde_json::to_value(node).map_err(|error| ApiError::from_domain(error.into()))?;
    if let Some(object) = value.as_object_mut() {
        object.insert("dbnum".into(), json!(dbnum));
    }
    Ok(value)
}

#[derive(Debug, Default, Deserialize)]
pub struct MeshQuery {
    /// 精度档：缺省 / 0 = 原网格；1 = 显示用粗网格（`mesh_lod1::LOD1_DIR`，生成时开 `AIOS_MESH_LOD1`
    pub lod: Option<u8>,
}

/// `?lod=` → 读哪个目录：0 = 网格目录本身，1 = 粗网格子目录（名字带策略版本），其他档位 400。
pub(crate) fn lod_mesh_dir(
    base: std::path::PathBuf,
    lod: u8,
) -> Result<std::path::PathBuf, ApiError> {
    match lod {
        0 => Ok(base),
        1 => Ok(aios_database::model::mesh_lod1::lod1_dir(&base)),
        other => Err(ApiError::bad_request(format!("lod 只支持 0 或 1: {other}"))),
    }
}

/// GET /api/v1/meshes/{geo_hash}.glb | {geo_hash}.mesh — 同一份网格的两种线上形态。
/// `.glb`：磁盘 `.mesh`（rkyv 归档）现场转 glTF 二进制——浏览器旧口径，plant3d-web
/// 切 `.mesh` 直连后留一个发布周期再收（2026-09-09 拍板）。
/// `.mesh`：原样吐 rkyv 字节，零转换。布局对前端是冻结契约：语料按内容寻址落盘，
/// rkyv 一升级连本服务都读不了旧文件，所以「浏览器解 rkyv 会读歪」的顾虑有界——
/// 路径参数必须形如 `{hash}.glb` / `{hash}.mesh`，`hash` 只放行 `[0-9A-Za-z_]`：这既是
/// `?lod=1` 读同一个键的**显示用粗精度副本**（`meshes_dir()/lod1-v1/{geo_hash}.mesh`，
pub async fn mesh_glb(
    State(state): State<AppState>,
    Path(file): Path<String>,
    Query(query): Query<MeshQuery>,
) -> Result<axum::response::Response, ApiError> {
    let _ = &state;
    let (stem, raw_mesh) = if let Some(stem) = file.strip_suffix(".glb") {
        (stem, false)
    } else if let Some(stem) = file.strip_suffix(".mesh") {
        (stem, true)
    } else {
        return Err(ApiError::bad_request(format!(
            "网格路径应为 {{geo_hash}}.glb 或 {{geo_hash}}.mesh: {file}"
        )));
    };
    if !crate::mesh_glb::is_valid_geo_hash(stem) {
        return Err(ApiError::bad_request(format!(
            "geo_hash 只允许字母、数字与下划线: {stem}"
        )));
    }
    let lod = query.lod.unwrap_or(0);
    let dir = lod_mesh_dir(aios_database::options::meshes_dir(), lod)?;
    let path = dir.join(format!("{stem}.mesh"));
    // 生成进行中的新网格可能只在日志与内存里，单文件稍后才发布：`read_mesh_bytes` 兜这一段。
    let read_path = path.clone();
    let read = tokio::task::spawn_blocking(move || aios_database::model::mesh_store::read_mesh_bytes(&read_path))
        .await
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("读取网格任务异常结束: {error}")))?;
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found(if lod == 0 {
                format!("网格 {stem} 不存在")
            } else {
                format!("网格 {stem} 没有粗精度副本")
            }));
        }
        Err(error) => {
            return Err(ApiError::from_domain(anyhow::anyhow!(
                "读取网格 {} 失败: {error}",
                path.display()
            )));
        }
    };
    let (payload, content_type) = if raw_mesh {
        // 原样直发：不解析、不转换。合法性由生成侧保证，前端解析器对不上会自己回退；
        (bytes, "application/octet-stream")
    } else {
        let stem_owned = stem.to_string();
        let glb = tokio::task::spawn_blocking(move || {
            let mesh = aios_core::shape::pdms_shape::PlantMesh::des_from_bytes(&bytes).map_err(
                |error| anyhow::anyhow!("网格 {stem_owned} 不是合法的 .mesh 归档: {error}"),
            )?;
            crate::mesh_glb::plant_mesh_to_glb(&mesh)
        })
        .await
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("网格转换任务异常结束: {error}")))?
        .map_err(|error| ApiError::precondition(format!("{error:#}")))?;
        (glb, "model/gltf-binary")
    };
    // 内容寻址的 L0 永不改变，给 `immutable`；粗网格借 L0 的名字、内容随策略版本变，只给 7 天。
    let (cache_control, etag) = if lod == 0 {
        ("public, max-age=31536000, immutable", format!("\"{stem}\""))
    } else {
        (
            "public, max-age=604800",
            format!(
                "\"{stem}-lod1v{}\"",
                aios_database::model::mesh_lod1::LOD1_POLICY_VERSION
            ),
        )
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, content_type)
        .header(axum::http::header::CACHE_CONTROL, cache_control)
        .header(axum::http::header::ETAG, etag)
        .header(axum::http::header::CONTENT_LENGTH, payload.len())
        .body(axum::body::Body::from(payload))
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("构造网格响应失败: {error}")))
}

/// GET /api/v1/tree/ancestors?refno=a/b — self first, then OWNER chain.
/// 逐级点查元素记录是文件 I/O，放 `spawn_blocking`。
pub async fn tree_ancestors(
    State(state): State<AppState>,
    Query(request): Query<TreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::runtime_exec::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    let start = tree_refno(&request)?;
    if source == aios_database::runtime_exec::db_tree::TreeSource::Db {
        aios_database::runtime_exec::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let refnos =
            aios_database::runtime_exec::db_tree::db_tree_ancestors_on(&aios_core::SUL_DB, start)
                .await
                .map_err(ApiError::from_domain)?;
        return Ok(Json(json!({
            "source": "db",
            "refnos": refnos,
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let (refnos, secondary_parents) = tokio::task::spawn_blocking(move || {
        let refnos = service.ancestors(start)?;
        let secondary_parents = tree_secondary_parents(
            &refnos,
            |refno| service.secondary_parents(refno),
            |group| service.name_of(group),
        );
        Ok::<_, anyhow::Error>((refnos, secondary_parents))
    })
    .await
    .map_err(|error| {
        ApiError::from_domain(anyhow::anyhow!("tree ancestors 任务异常结束: {error}"))
    })?
    .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    Ok(Json(tree_ancestors_body(refnos, secondary_parents)))
}

/// [`tree_ancestors`] 的回执本体；`secondary_parents` 为 `None` 时省掉这一格（见 [`tree_secondary_parents`]）。
pub(crate) fn tree_ancestors_body(refnos: Vec<RefnoEnum>, secondary_parents: Option<Vec<Value>>) -> Value {
    let mut body = json!({
        "source": "direct",
        "refnos": refnos,
    });
    if let Some(secondary_parents) = secondary_parents {
        body["secondary_parents"] = Value::Array(secondary_parents);
    }
    body
}

/// `/tree/ancestors` 的 `secondary_parents`：主链上每一级被哪些分组收录。
pub(crate) fn tree_secondary_parents<P, N>(
    chain: &[RefnoEnum],
    parents_of: P,
    name_of: N,
) -> Option<Vec<Value>>
where
    P: Fn(RefU64) -> anyhow::Result<Vec<aios_database::model_domain::group_membership::SecondaryParent>>,
    N: Fn(RefU64) -> Option<String>,
{
    let mut out = Vec::new();
    for member in chain {
        let parents = match parents_of(member.refno()) {
            Ok(parents) => parents,
            Err(error) => {
                log::warn!("tree ancestors: 分组反查表不可用，省略 secondary_parents: {error:#}");
                return None;
            }
        };
        for parent in parents {
            let mut row = json!({
                "member": member,
                "group": RefnoEnum::from(parent.group),
                "group_noun": parent.group_noun,
                "group_name": name_of(parent.group),
                "via": parent.via.map(RefnoEnum::from),
            });
            // 显式成员不带 `rule`，旧字段保持。规则行才加这一格。
            if parent.rule {
                row["rule"] = json!(true);
            }
            out.push(row);
        }
    }
    Some(out)
}
