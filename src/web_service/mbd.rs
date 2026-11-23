//! `GET /api/mbd/v2/pipe/{refno}` —— MBD 管道尺寸标注（`.planning/2026-09-06-plant-mbd-pipe-dimension` Phase 2，D6）；
//! `GET /api/mbd/v2/object/{refno}` —— 全标注类型的统一端点（plant3d-web#103 M7，见 [`mbd_v2_object`]）；
//! `POST /api/mbd/v2/objects` —— 全标注类型批量端点（同库共享单次 `DbSet` + 同归属对象去重复用，见 [`mbd_v2_objects`]）。
//!
//! 路径故意不在 `/api/v1` 下：它是 `old/plant3d-web` `src/api/mbdV2Api.ts` 早已写死的契约路径，
//! 前端用 `?mbd_refno=<refno>&mbdBackendPort=<本服务端口>` 直接打过来，本仓零前端改动即可首发（D7）。
//!
//! 状态语义（D6）：
//! - `200` + `MbdV2PipeData`：可解的对象，哪怕零尺寸也 200——抑制原因在 `issues` 里，前端尺寸面板按
//!   `rule_id / object_refno / isoline_idx` 定位；不用 422 把诊断吞掉。空支管（库里一个成员都没有）也是 200：
//!   零图元 + 求解器的 `data.empty_branch`（`mbd::branch_query` 模块文档「空支管」）。
//! - `400 bad_request`：refno 写法不对（接受 `24383/99996`、`24383_99996`、带 `=` 前缀）或批量超上限。
//! - `404 not_found`：refno 在所钉会话里不存在。
//! - `422 precondition` / `422 not_annotatable`：不是可标注对象或整条 BRAN 建不起成员结点视图。
//! - `503 SOURCE_CHANGED`（带 `Retry-After: 2`）：读取期间 E3D 正在写库推进会话，进程内重开重试一次仍冲突时回 503。
//! - `500 internal`：读库出错。
//!
//! 数据时点：目标库按 ADR-054 取**文件最新会话**（每次请求新开 `DbSet`，命中 [`MbdPackageCache`] 时校验全部依赖库
//! `sesno` 与 `is_current()`）；`E3dModelService` 本身进程内只建一次（MDB 成员表 + 模板目录），目录库会话在首次解析时钉住。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use plant_mbd::{AnnotationType, MbdV2PipeData};
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;

use super::{ApiError, AppState};
use crate::fast_model::e3d_model_service::{E3dModelService, parse_refno};
use crate::mbd::{
    BranchQueryError, MbdPackageCache, MbdTypeRules, ObjectQueryError, classify_with,
    layout_classified_cached, layout_pipe,
};

/// 单次 `POST /api/mbd/v2/objects` 批量请求最多接受的对象数。
pub const MAX_MBD_BATCH_SIZE: usize = 128;

static SERVICE: OnceCell<Arc<E3dModelService>> = OnceCell::const_new();

/// 进程内共享的 MDB 视图；建不起来（DbOption / MDB 成员表 / 模板目录缺）时每次请求重试。
/// `element/ptset`（[`super::ptset`]）与这里共用同一份视图。
///
/// `/api/v1/spatial/*` 的 `source_mode=bran_centerline` 也从这里取（同一份视图、同一套目录会话），
/// 见 `handlers::prepare_centerline`。
pub(crate) async fn service() -> Result<Arc<E3dModelService>, ApiError> {
    SERVICE
        .get_or_try_init(|| async { E3dModelService::from_current().await.map(Arc::new) })
        .await
        .cloned()
        .map_err(ApiError::from_domain)
}

/// `BranchQueryError` → 统一信封（404 / 422 / 503 / 500）。`mbd_v2_pipe` 的 `RootError` 另走带
/// `issues` 的 422 响应体——尺寸面板要逐条定位；别的调用方（中心线预取）只要状态码与消息。
pub(crate) fn api_error(error: BranchQueryError) -> ApiError {
    match error {
        BranchQueryError::Db(error) => ApiError::from_domain(error.into()),
        error @ BranchQueryError::NotFound { .. } => ApiError::not_found(error.to_string()),
        error @ BranchQueryError::SourceChanged { .. } => {
            ApiError::service_unavailable("SOURCE_CHANGED", error.to_string())
        }
        error => ApiError::precondition(error.to_string()),
    }
}

/// GET /api/mbd/v2/pipe/{refno}
pub async fn mbd_v2_pipe(
    State(_state): State<AppState>,
    Path(refno): Path<String>,
) -> Result<Response, ApiError> {
    let parsed = parse_refno(&refno)
        .map_err(|error| ApiError::bad_request(format!("refno `{refno}` 无法解析：{error:#}")))?;
    let service = service().await?;
    let dbno = parsed.dbno();
    let outcome = run_with_source_changed_retry(
        || service.build_set(dbno, None).map_err(ApiError::from_domain),
        |set| {
            let input = refno.clone();
            async move {
                tokio::task::spawn_blocking(move || layout_pipe(&set, parsed, &input))
                    .await
                    .map_err(|join| {
                        ApiError::from_domain(anyhow::anyhow!("mbd layout task aborted: {join}"))
                    })
            }
        },
        |error| matches!(error, BranchQueryError::SourceChanged { .. }),
    )
    .await?;
    match outcome {
        Ok(data) => Ok(Json(data).into_response()),
        Err(error) => pipe_error_response(error),
    }
}

/// 与 `AppState` / MDB 视图无关的主体：给定一个 `DbSet` 就能答。集成测试直接喂目录扫描出来的库。
pub async fn respond(
    set: Arc<DbSet>,
    refno: RefNo,
    input_refno: String,
) -> Result<Response, ApiError> {
    let outcome = tokio::task::spawn_blocking(move || layout_pipe(&set, refno, &input_refno))
        .await
        .map_err(|join| {
            ApiError::from_domain(anyhow::anyhow!("mbd layout task aborted: {join}"))
        })?;
    match outcome {
        Ok(data) => Ok(Json(data).into_response()),
        Err(error) => pipe_error_response(error),
    }
}

/// 管道出包失败的响应（`/pipe` 与 `/object` 的管道两类共用）。
fn pipe_error_response(error: BranchQueryError) -> Result<Response, ApiError> {
    match error {
        BranchQueryError::NotFound { refno } => Err(ApiError::not_found(format!(
            "refno {refno} 在所钉会话里不存在"
        ))),
        error @ (BranchQueryError::NotRouteContainer { .. }
        | BranchQueryError::NotPipeRoute { .. }) => Err(ApiError::precondition(error.to_string())),
        BranchQueryError::RootError { refno, issues } => {
            // 与 `ApiError` 同一信封（`code / message / detail`），只是 `detail` 带上四级定位的 issues，
            // 前端尺寸面板能把「为什么整条没出图」说清楚，而不是只剩一个 422。
            let message = format!(
                "BRAN {refno} 建不起可信的成员结点视图：{}",
                issues
                    .iter()
                    .filter(|issue| issue.severity == plant_mbd::IssueSeverity::Error)
                    .map(|issue| issue.message.as_str())
                    .collect::<Vec<_>>()
                    .join("；")
            );
            let body = serde_json::json!({
                "code": "precondition",
                "message": message,
                "detail": { "branch_refno": crate::mbd::wire_refno(refno), "issues": issues },
            });
            Ok((StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response())
        }
        error @ BranchQueryError::Solver { .. } => Err(ApiError::precondition(error.to_string())),
        BranchQueryError::Db(error) => Err(ApiError::from_domain(error.into())),
        error @ BranchQueryError::SourceChanged { .. } => Err(ApiError::service_unavailable(
            "SOURCE_CHANGED",
            error.to_string(),
        )),
    }
}

fn is_object_source_changed(error: &ObjectQueryError) -> bool {
    matches!(
        error,
        ObjectQueryError::SourceChanged { .. }
            | ObjectQueryError::Pipe(BranchQueryError::SourceChanged { .. })
    )
}

/// 读盘期间遇 `SourceChanged`（E3D 正在写 `.dat` 推进会话）时，重开一次最新 `DbSet` 重试。
/// 第二次仍冲突则把 `SourceChanged` 原样交回上层，映射成 `503 SOURCE_CHANGED` + `Retry-After: 2`。
async fn run_with_source_changed_retry<T, E, Build, Run, Fut, IsChanged>(
    mut build_set: Build,
    mut run: Run,
    is_changed: IsChanged,
) -> Result<Result<T, E>, ApiError>
where
    Build: FnMut() -> Result<Arc<DbSet>, ApiError>,
    Run: FnMut(Arc<DbSet>) -> Fut,
    Fut: std::future::Future<Output = Result<Result<T, E>, ApiError>>,
    IsChanged: Fn(&E) -> bool,
{
    let first_set = build_set()?;
    let first = run(first_set).await?;
    match first {
        Err(ref error) if is_changed(error) => {
            let retry_set = build_set()?;
            run(retry_set).await
        }
        other => Ok(other),
    }
}

fn layout_object_cached(
    set: &Arc<DbSet>,
    refno: RefNo,
    input_refno: &str,
    rules: &MbdTypeRules,
    rules_fingerprint: u64,
    cache: &MbdPackageCache,
) -> Result<MbdV2PipeData, ObjectQueryError> {
    let classified = classify_with(set, refno, rules)?;
    layout_classified_cached(set, &classified, input_refno, rules_fingerprint, cache)
}

/// GET /api/mbd/v2/object/{refno} —— 任意被选中的元素：按 `[mbd_type_rules]` 判出九种标注类型之一与归属对象
/// （`crate::mbd::object`），回带 `annotation_type` / `subject` 的 V2 数据包。
///
/// - 管道两类（`em4_pipe` / `em9_pipe`）与 `/pipe` 出同一份图元，只多数据包层的 `annotation_type` / `subject`；
///   选中管件 / ATTA 时归属对象是所属 BRAN，`input_refno` 原样回填。
/// - 设备（`em4_equi` / `em9_equi`）、支架（`em4_supp` / `em9_pipe_supp` / `em9_inst_supp`）、土建 / 建筑
///   （`civil` / `arch`）均走各自宿主读取器与 `plant_mbd::layout_object`，结果按 `meta.source_version` 缓存复用。
///
/// 状态：`400 bad_request`（refno 写法不对）/ `404 not_found`（不存在）/ `422 not_annotatable`（存在但不是任何
/// 标注的对象：PIPE / ZONE / SITE、CWALL、支架区外的 STRU、风管 BRAN…，`detail` 带 `refno` / `noun` / `reason`）/
/// 管道两类的其余失败同 `/pipe`（`422 precondition`）/ `503 SOURCE_CHANGED`（写盘竞态重试一次仍冲突）/ `500 internal`。
pub async fn mbd_v2_object(
    State(_state): State<AppState>,
    Path(refno): Path<String>,
) -> Result<Response, ApiError> {
    let parsed = parse_refno(&refno)
        .map_err(|error| ApiError::bad_request(format!("refno `{refno}` 无法解析：{error:#}")))?;
    let service = service().await?;
    let dbno = parsed.dbno();
    let rules = MbdTypeRules::current();
    let rules_fingerprint = rules.fingerprint();
    let outcome = run_with_source_changed_retry(
        || service.build_set(dbno, None).map_err(ApiError::from_domain),
        |set| {
            let input = refno.clone();
            let rules = rules.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    layout_object_cached(
                        &set,
                        parsed,
                        &input,
                        &rules,
                        rules_fingerprint,
                        MbdPackageCache::global(),
                    )
                })
                .await
                .map_err(|join| {
                    ApiError::from_domain(anyhow::anyhow!("mbd object task aborted: {join}"))
                })
            }
        },
        is_object_source_changed,
    )
    .await?;
    object_outcome_response(outcome)
}

/// [`mbd_v2_object`] 去掉 MDB 视图那一步的主体，同 [`respond`]。
pub async fn respond_object(
    set: Arc<DbSet>,
    refno: RefNo,
    input_refno: String,
) -> Result<Response, ApiError> {
    let rules = MbdTypeRules::current();
    let rules_fingerprint = rules.fingerprint();
    let outcome = tokio::task::spawn_blocking(move || {
        layout_object_cached(
            &set,
            refno,
            &input_refno,
            &rules,
            rules_fingerprint,
            MbdPackageCache::global(),
        )
    })
    .await
    .map_err(|join| ApiError::from_domain(anyhow::anyhow!("mbd object task aborted: {join}")))?;
    object_outcome_response(outcome)
}

fn object_outcome_response(
    outcome: Result<MbdV2PipeData, ObjectQueryError>,
) -> Result<Response, ApiError> {
    match outcome {
        Ok(data) => Ok(Json(data).into_response()),
        Err(ObjectQueryError::NotFound { refno }) => Err(ApiError::not_found(format!(
            "refno {refno} 在所钉会话里不存在"
        ))),
        Err(error @ ObjectQueryError::NotAnnotatable { .. }) => Err(not_annotatable(error)),
        Err(ObjectQueryError::Pipe(error)) => pipe_error_response(error),
        Err(error @ ObjectQueryError::Solver { .. }) => Err(ApiError::precondition(error.to_string())),
        Err(error @ ObjectQueryError::SourceChanged { .. }) => Err(ApiError::service_unavailable(
            "SOURCE_CHANGED",
            error.to_string(),
        )),
        Err(ObjectQueryError::Db(error)) => Err(ApiError::from_domain(error.into())),
        Err(ObjectQueryError::Internal(message)) => {
            Err(ApiError::from_domain(anyhow::anyhow!(message)))
        }
    }
}

/// `422 not_annotatable`：统一信封，`detail` 点名是哪个元素、为什么。
fn not_annotatable(error: ObjectQueryError) -> ApiError {
    let message = error.to_string();
    let detail = match error {
        ObjectQueryError::NotAnnotatable {
            refno,
            noun,
            reason,
        } => serde_json::json!({
            "refno": crate::mbd::wire_refno(refno),
            "noun": noun,
            "reason": reason,
        }),
        _ => serde_json::Value::Null,
    };
    ApiError::coded(StatusCode::UNPROCESSABLE_ENTITY, "not_annotatable", message)
        .with_detail(detail)
}

/// `POST /api/mbd/v2/objects` 请求体。
#[derive(Debug, Deserialize)]
pub struct MbdBatchRequest {
    pub refnos: Vec<String>,
}

/// `POST /api/mbd/v2/objects` 单条结局。
#[derive(Debug, Clone, Serialize)]
pub struct MbdBatchItem {
    pub input_refno: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<MbdV2PipeData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl MbdBatchItem {
    fn success(input_refno: String, data: MbdV2PipeData) -> Self {
        Self {
            input_refno,
            ok: true,
            data: Some(data),
            status: None,
            code: None,
            message: None,
            detail: None,
        }
    }

    fn error(
        input_refno: String,
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
        detail: Option<serde_json::Value>,
    ) -> Self {
        Self {
            input_refno,
            ok: false,
            data: None,
            status: Some(status.as_u16()),
            code: Some(code.into()),
            message: Some(message.into()),
            detail,
        }
    }

    fn from_api_error(input_refno: String, error: &ApiError) -> Self {
        Self::error(
            input_refno,
            error.status,
            error.code,
            error.message.clone(),
            error.detail.clone(),
        )
    }

    fn from_object_error(input_refno: String, error: ObjectQueryError) -> Self {
        match error {
            ObjectQueryError::NotFound { refno } => Self::error(
                input_refno,
                StatusCode::NOT_FOUND,
                "not_found",
                format!("refno {refno} 在所钉会话里不存在"),
                None,
            ),
            ObjectQueryError::NotAnnotatable {
                refno,
                noun,
                reason,
            } => {
                let message = format!("{noun} {refno} 没有 MBD 标注：{reason}");
                Self::error(
                    input_refno,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "not_annotatable",
                    message,
                    Some(serde_json::json!({
                        "refno": crate::mbd::wire_refno(refno),
                        "noun": noun,
                        "reason": reason,
                    })),
                )
            }
            ObjectQueryError::Pipe(BranchQueryError::NotFound { refno }) => Self::error(
                input_refno,
                StatusCode::NOT_FOUND,
                "not_found",
                format!("refno {refno} 在所钉会话里不存在"),
                None,
            ),
            ObjectQueryError::Pipe(BranchQueryError::RootError { refno, issues }) => {
                let message = format!(
                    "BRAN {refno} 建不起可信的成员结点视图：{}",
                    issues
                        .iter()
                        .filter(|issue| issue.severity == plant_mbd::IssueSeverity::Error)
                        .map(|issue| issue.message.as_str())
                        .collect::<Vec<_>>()
                        .join("；")
                );
                Self::error(
                    input_refno,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "precondition",
                    message,
                    Some(serde_json::json!({
                        "branch_refno": crate::mbd::wire_refno(refno),
                        "issues": issues,
                    })),
                )
            }
            ObjectQueryError::Pipe(error @ BranchQueryError::SourceChanged { .. }) => Self::error(
                input_refno,
                StatusCode::SERVICE_UNAVAILABLE,
                "SOURCE_CHANGED",
                error.to_string(),
                None,
            ),
            ObjectQueryError::Pipe(BranchQueryError::Db(error)) => {
                let api = ApiError::from_domain(error.into());
                Self::from_api_error(input_refno, &api)
            }
            ObjectQueryError::Pipe(error) => Self::error(
                input_refno,
                StatusCode::UNPROCESSABLE_ENTITY,
                "precondition",
                error.to_string(),
                None,
            ),
            error @ ObjectQueryError::Solver { .. } => Self::error(
                input_refno,
                StatusCode::UNPROCESSABLE_ENTITY,
                "precondition",
                error.to_string(),
                None,
            ),
            error @ ObjectQueryError::SourceChanged { .. } => Self::error(
                input_refno,
                StatusCode::SERVICE_UNAVAILABLE,
                "SOURCE_CHANGED",
                error.to_string(),
                None,
            ),
            ObjectQueryError::Db(error) => {
                let api = ApiError::from_domain(error.into());
                Self::from_api_error(input_refno, &api)
            }
            ObjectQueryError::Internal(message) => Self::error(
                input_refno,
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                message,
                None,
            ),
        }
    }
}

/// `POST /api/mbd/v2/objects` 响应体。
#[derive(Debug, Clone, Serialize)]
pub struct MbdBatchResponse {
    pub items: Vec<MbdBatchItem>,
}

/// POST /api/mbd/v2/objects —— 多对象批量端点。
///
/// 同 `dbno` 的输入共享单次 `DbSet`，同一批内归属到相同 `(subject_refno, annotation_type)` 的子构件只求解一次；
/// 返回 `items` 严格与入参 `refnos` 一一对应且保序，单条失败不中断整批。
pub async fn mbd_v2_objects(
    State(_state): State<AppState>,
    Json(request): Json<MbdBatchRequest>,
) -> Result<Response, ApiError> {
    if request.refnos.len() > MAX_MBD_BATCH_SIZE {
        return Err(ApiError::bad_request(format!(
            "单次批量 MBD 请求最多 {MAX_MBD_BATCH_SIZE} 个对象，收到 {}",
            request.refnos.len()
        )));
    }
    let service = service().await?;
    let rules = MbdTypeRules::current();
    let response = respond_objects_with_builder(
        request.refnos,
        move |dbno| service.build_set(dbno, None).map_err(ApiError::from_domain),
        rules,
        MbdPackageCache::global(),
    )
    .await?;
    Ok(Json(response).into_response())
}

/// 批量端点主体：与 `AppState` 解耦，方便集成测试注入目录开库器与独立缓存实例。
pub async fn respond_objects_with_builder<F>(
    refnos: Vec<String>,
    mut build_set: F,
    rules: Arc<MbdTypeRules>,
    cache: &'static MbdPackageCache,
) -> Result<MbdBatchResponse, ApiError>
where
    F: FnMut(u32) -> Result<Arc<DbSet>, ApiError>,
{
    if refnos.len() > MAX_MBD_BATCH_SIZE {
        return Err(ApiError::bad_request(format!(
            "单次批量 MBD 请求最多 {MAX_MBD_BATCH_SIZE} 个对象，收到 {}",
            refnos.len()
        )));
    }
    let total = refnos.len();
    let mut slots: Vec<Option<MbdBatchItem>> = vec![None; total];
    let mut by_dbno: BTreeMap<u32, Vec<(usize, String, RefNo)>> = BTreeMap::new();

    for (index, raw) in refnos.into_iter().enumerate() {
        match parse_refno(&raw) {
            Ok(parsed) => {
                by_dbno
                    .entry(parsed.dbno())
                    .or_default()
                    .push((index, raw, parsed));
            }
            Err(error) => {
                slots[index] = Some(MbdBatchItem::error(
                    raw.clone(),
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    format!("refno `{raw}` 无法解析：{error:#}"),
                    None,
                ));
            }
        }
    }

    let rules_fingerprint = rules.fingerprint();

    for (dbno, group) in by_dbno {
        let set = match build_set(dbno) {
            Ok(set) => set,
            Err(error) => {
                for (index, raw, _) in group {
                    slots[index] = Some(MbdBatchItem::from_api_error(raw, &error));
                }
                continue;
            }
        };

        let first_pass = run_dbno_batch(set, group, rules.clone(), rules_fingerprint, cache).await?;
        let mut retry_group = Vec::new();
        for (index, raw, parsed, outcome) in first_pass {
            match outcome {
                Ok(data) => slots[index] = Some(MbdBatchItem::success(raw, data)),
                Err(error) if is_object_source_changed(&error) => {
                    retry_group.push((index, raw, parsed));
                }
                Err(error) => slots[index] = Some(MbdBatchItem::from_object_error(raw, error)),
            }
        }

        if !retry_group.is_empty() {
            match build_set(dbno) {
                Ok(retry_set) => {
                    let second_pass = run_dbno_batch(
                        retry_set,
                        retry_group,
                        rules.clone(),
                        rules_fingerprint,
                        cache,
                    )
                    .await?;
                    for (index, raw, _, outcome) in second_pass {
                        slots[index] = Some(match outcome {
                            Ok(data) => MbdBatchItem::success(raw, data),
                            Err(error) => MbdBatchItem::from_object_error(raw, error),
                        });
                    }
                }
                Err(error) => {
                    for (index, raw, _) in retry_group {
                        slots[index] = Some(MbdBatchItem::from_api_error(raw, &error));
                    }
                }
            }
        }
    }

    let items = slots
        .into_iter()
        .map(|slot| {
            slot.unwrap_or_else(|| {
                MbdBatchItem::error(
                    String::new(),
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "批量 MBD 结果槽位缺失",
                    None,
                )
            })
        })
        .collect();
    Ok(MbdBatchResponse { items })
}

async fn run_dbno_batch(
    set: Arc<DbSet>,
    group: Vec<(usize, String, RefNo)>,
    rules: Arc<MbdTypeRules>,
    rules_fingerprint: u64,
    cache: &'static MbdPackageCache,
) -> Result<Vec<(usize, String, RefNo, Result<MbdV2PipeData, ObjectQueryError>)>, ApiError> {
    tokio::task::spawn_blocking(move || {
        let mut in_batch: HashMap<(RefNo, AnnotationType), MbdV2PipeData> = HashMap::new();
        let mut out = Vec::with_capacity(group.len());
        for (index, raw, parsed) in group {
            let outcome = match classify_with(&set, parsed, &rules) {
                Ok(classified) => {
                    let subject_key = (classified.subject_refno, classified.annotation_type);
                    if let Some(existing) = in_batch.get(&subject_key) {
                        let mut cloned = existing.clone();
                        cloned.input_refno = raw.clone();
                        Ok(cloned)
                    } else {
                        match layout_classified_cached(
                            &set,
                            &classified,
                            &raw,
                            rules_fingerprint,
                            cache,
                        ) {
                            Ok(data) => {
                                in_batch.insert(subject_key, data.clone());
                                Ok(data)
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
                Err(error) => Err(error),
            };
            out.push((index, raw, parsed, outcome));
        }
        out
    })
    .await
    .map_err(|join| ApiError::from_domain(anyhow::anyhow!("mbd batch task aborted: {join}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn source_changed_maps_to_503_with_retry_after_header() {
        let err = pipe_error_response(BranchQueryError::SourceChanged { dbnum: 7999 })
            .expect_err("SourceChanged returns Err(ApiError)");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("2")
        );

        let obj_err = object_outcome_response(Err(ObjectQueryError::SourceChanged { dbnum: 7999 }))
            .expect_err("ObjectQueryError::SourceChanged returns Err(ApiError)");
        let obj_response = obj_err.into_response();
        assert_eq!(obj_response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            obj_response
                .headers()
                .get(axum::http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok()),
            Some("2")
        );
    }

    fn empty_db_set() -> Arc<DbSet> {
        Arc::new(DbSet::new(Arc::new(e3d_attlib::AttlibData::default())))
    }

    #[tokio::test]
    async fn source_changed_retries_once_then_surfaces_503() {
        let builds = Arc::new(AtomicUsize::new(0));
        let empty_set = empty_db_set();

        // 第一次 SourceChanged、第二次成功。
        let builds_ok = builds.clone();
        let set_ok = empty_set.clone();
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_ok = attempts.clone();
        let outcome = run_with_source_changed_retry(
            move || {
                builds_ok.fetch_add(1, Ordering::SeqCst);
                Ok(set_ok.clone())
            },
            move |_set| {
                let attempts = attempts_ok.clone();
                async move {
                    if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        Ok(Err(ObjectQueryError::SourceChanged { dbnum: 7999 }))
                    } else {
                        Ok(Ok(42usize))
                    }
                }
            },
            is_object_source_changed,
        )
        .await
        .expect("transport ok");
        assert_eq!(outcome.expect("retry succeeded"), 42);
        assert_eq!(builds.load(Ordering::SeqCst), 2);

        // 两次都 SourceChanged 时返回最后一次 Err。
        let builds2 = Arc::new(AtomicUsize::new(0));
        let builds2_c = builds2.clone();
        let set_fail = empty_set.clone();
        let outcome2: Result<Result<usize, ObjectQueryError>, ApiError> =
            run_with_source_changed_retry(
                move || {
                    builds2_c.fetch_add(1, Ordering::SeqCst);
                    Ok(set_fail.clone())
                },
                |_set| async move { Ok(Err(ObjectQueryError::SourceChanged { dbnum: 7999 })) },
                is_object_source_changed,
            )
            .await;
        assert!(matches!(
            outcome2.expect("transport ok"),
            Err(ObjectQueryError::SourceChanged { dbnum: 7999 })
        ));
        assert_eq!(builds2.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn batch_endpoint_rejects_over_limit_and_preserves_order_and_single_dbset_per_dbno() {
        let over: Vec<String> = (0..=MAX_MBD_BATCH_SIZE)
            .map(|i| format!("7999/{i}"))
            .collect();
        let rejected = respond_objects_with_builder(
            over,
            |_| Ok(empty_db_set()),
            Arc::new(MbdTypeRules::defaults()),
            MbdPackageCache::global(),
        )
        .await
        .expect_err("over batch limit must fail with 400");
        assert_eq!(rejected.status, StatusCode::BAD_REQUEST);

        let build_calls = Arc::new(AtomicUsize::new(0));
        let build_calls_c = build_calls.clone();
        let response = respond_objects_with_builder(
            vec![
                "not-a-refno".to_string(),
                "7999/1".to_string(),
                "7999/2".to_string(),
                "8000/1".to_string(),
            ],
            move |_dbno| {
                build_calls_c.fetch_add(1, Ordering::SeqCst);
                Ok(empty_db_set())
            },
            Arc::new(MbdTypeRules::defaults()),
            MbdPackageCache::global(),
        )
        .await
        .expect("batch responds");

        // 7999 两个 refno 共享一次 build_set，8000 一次，总共 2 次。
        assert_eq!(build_calls.load(Ordering::SeqCst), 2);
        assert_eq!(response.items.len(), 4);
        assert_eq!(response.items[0].input_refno, "not-a-refno");
        assert!(!response.items[0].ok);
        assert_eq!(response.items[0].status, Some(400));
        assert_eq!(response.items[0].code.as_deref(), Some("bad_request"));

        // 空 DbSet 下 7999/1、7999/2、8000/1 依次保序返回各自单条错误，不互相中断。
        assert_eq!(response.items[1].input_refno, "7999/1");
        assert_eq!(response.items[2].input_refno, "7999/2");
        assert_eq!(response.items[3].input_refno, "8000/1");
        for item in &response.items[1..] {
            assert!(!item.ok);
            assert!(item.status.is_some());
        }
    }
}
