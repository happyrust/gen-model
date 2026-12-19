use std::str::FromStr;

use aios_core::pdms_types::RefU64;
use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use aios_database::{spatial::rule_check, spatial::query};
use crate::{ApiError, AppState};
use super::*;

/// `GET /api/v1/rule-check/rules` 与 `run` 共用的 query 串：身份三格 + `rules=` 逗号分隔规则 id。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 逗号分隔的规则 id 列表；缺省跑全部内置规则。
    #[serde(default)]
    pub rules: Option<String>,

    /// `bran/chain` / `rooms` 子接口用：元素 refno（`a_b` / `a/b`）。
    #[serde(default)]
    pub refno: Option<String>,
    /// `run` 用：`1` / `true` 时净距类规则再按真实网格做精确外表面距复核（缺省关，AABB 口径）。
    #[serde(default)]
    pub precise: Option<String>,
    /// `bran/run` 与 `bran/run-all` 用：`1` / `true` 时显式点名的规则同样遵守仪表管适用范围。
    #[serde(default)]
    pub respect_scope: Option<String>,
    /// `run` 与 `bran/run-all` 共用：逗号分隔的 `SITE` / `ZONE` refno 列表，收窄评测范围（#415、#420）。
    #[serde(default)]
    pub scope: Option<String>,
}

/// GET /api/v1/rule-check/rules — 规则校验目录（GitHub #175）：表驱动规则清单本身，
/// 每条带 id / 专业 / 条目 / 阈值；加规则改表不改执行器。
pub async fn rule_check_rules(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<Vec<rule_check::RuleCatalogRow>>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    Ok(Json(rule_check::rules_catalog()))
}

/// GET /api/v1/rule-check/run — 全量跑规则：默认全部内置规则，`rules=id1,id2` 指定子集；
/// `precise=1` 时净距类规则再按真实网格做精确外表面距复核（读库 + 读盘，耗时随候选数增长）。
pub async fn rule_check_run(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::RuleCheckResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let precise = aios_surface_clearance::parse_flag("precise", request.precise.as_deref(), false)
        .map_err(ApiError::bad_request)?;
    let scope = rule_check::parse_scope_refnos(request.scope.as_deref())
        .map_err(ApiError::bad_request)?;
    let ids: Option<Vec<String>> = request.rules.as_deref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: std::sync::Arc<dyn query::ElementAttributes> = service;
    Ok(Json(
        rule_check::run_with(
            ids,
            attrs,
            rule_check::RunOptions {
                precise,
                scope,
                ..Default::default()
            },
        )
        .await,
    ))
}

/// GET /api/v1/rule-check/bran/chain?refno=<bran> — BRAN 拓扑链自检视图（GitHub #176）：
/// 成员序（=流向）+ 沿轴累计距 + 逐元件前后直管段长 + 焊缝定位/间距。
/// 数据与 `/api/v1/spatial/centerline` 同源（`mbd::branch_query`）。
pub async fn rule_check_bran_chain(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::bran::BranChainJson>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let raw = request
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            SpatialApiError::from(ApiError::bad_request(
                "refno 必填：一条 BRAN 的 refno（a_b / a/b）",
            ))
        })?;
    let branch = RefU64::from_str(raw)
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| {
            SpatialApiError::from(ApiError::bad_request(format!(
                "refno 格式非法（应为 a/b 或 a_b）: {raw}"
            )))
        })?;
    let (query, _dbnum) = query_branch_for_rule_check(branch).await?;
    let chain = rule_check::bran::BranchChain::from_query(branch, &query.result)
        .map_err(|message| SpatialApiError::from(ApiError::precondition(message)))?;
    Ok(Json(chain.to_json()))
}

/// GET /api/v1/rule-check/bran/rules — BRAN 拓扑校验规则目录（GitHub #320 / #314）。
pub async fn rule_check_bran_rules(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<Vec<rule_check::bran_rules::BranRuleCatalogRow>>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    Ok(Json(rule_check::bran_rules::bran_rules_catalog()))
}

/// GET /api/v1/rule-check/bran/run?refno=<bran>[&rules=hyd-007,hyd-002-3] —
/// 对单条 BRAN 拓扑链执行表驱动规则校验并输出违规清单与高亮定位 refno。
/// 不点名规则时，仪表管专用的几条（仪控#24–#30）只在仪表管线（INSTHB / ITUB 区）上跑。
pub async fn rule_check_bran_run(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::bran_rules::BranRuleCheckResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let raw = request
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            SpatialApiError::from(ApiError::bad_request(
                "refno 必填：一条 BRAN 的 refno（a_b / a/b）",
            ))
        })?;
    let branch = RefU64::from_str(raw)
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| {
            SpatialApiError::from(ApiError::bad_request(format!(
                "refno 格式非法（应为 a/b 或 a_b）: {raw}"
            )))
        })?;
    let ids: Option<Vec<String>> = request.rules.as_deref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let respect_scope = aios_surface_clearance::parse_flag(
        "respect_scope",
        request.respect_scope.as_deref(),
        false,
    )
    .map_err(|msg| SpatialApiError::from(ApiError::bad_request(msg)))?;
    let (query, _dbnum) = query_branch_for_rule_check(branch).await?;
    let chain = rule_check::bran::BranchChain::from_query(branch, &query.result)
        .map_err(|message| SpatialApiError::from(ApiError::precondition(message)))?;
    let config = rule_check::bran_rules::BranRuleConfig::default();
    // 读不到属性面就不知道是不是仪表管线：照旧全跑，不按范围跳过。
    let scope = match state.direct_tree.get().await {
        Ok(service) => tokio::task::spawn_blocking(move || {
            let (scope_cfg, _) = rule_check::load_scope_naming_config_with_warning();
            rule_check::bran_rules::BranScope {
                instrument_tubing: rule_check::is_instrument_tubing_refno_with_config(
                    branch,
                    Some(branch),
                    service.as_ref(),
                    &scope_cfg,
                ),
                respect_scope,
            }
        })
        .await
        .ok(),
        Err(_) => None,
    };
    Ok(Json(match scope {
        Some(scope) => rule_check::bran_rules::evaluate_chain_in_scope(
            &chain,
            ids.as_deref(),
            &config,
            scope,
        ),
        None => rule_check::bran_rules::evaluate_chain(&chain, ids.as_deref(), &config),
    }))
}

/// GET /api/v1/rule-check/bran/run-all[?rules=hyd-007,...] — 对全部有隐式管身的 BRAN 执行 BRAN 拓扑规则并
/// 按规则汇总。适用范围同单根接口；同库的 BRAN 共用一份 DbSet，逐库顺序跑。单根建链失败计入
pub async fn rule_check_bran_run_all(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::bran_rules::BranRunAllResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let respect_scope = aios_surface_clearance::parse_flag(
        "respect_scope",
        request.respect_scope.as_deref(),
        false,
    )
    .map_err(ApiError::bad_request)?;
    let requested_scope = rule_check::parse_scope_refnos(request.scope.as_deref())
        .map_err(ApiError::bad_request)?;
    let ids: Option<Vec<String>> = request.rules.as_deref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let brans = aios_database::spatial::tube_index::read_from(&aios_core::SUL_DB)
        .await
        .map_err(ApiError::from_domain)?;
    let attrs = match (requested_scope.is_some(), state.direct_tree.get().await) {
        (_, Ok(service)) => Some(service as std::sync::Arc<dyn query::ElementAttributes>),
        // 带了范围参数却读不到属性面时显式报错，不静默退回全项目（#415）。
        (true, Err(err)) => return Err(ApiError::from_domain(err)),
        (false, Err(_)) => None,
    };
    let service = crate::mbd::service().await?;
    let aggregated = rule_check::bran_rules::run_bran_batch(rule_check::bran_rules::BranBatchRequest {
        branch_refnos: brans.keys().copied().collect(),
        ids,
        requested_scope,
        respect_scope,
        attrs,
        db_set_provider: Some(rule_check::orchestrator::db_set_provider(service)),
        cancel_rx: None,
        include_skip_warnings: true,
    })
    .await
    .map_err(ApiError::from_domain)?
    .ok_or_else(|| ApiError::from_domain(anyhow::anyhow!("BRAN 批处理被意外取消")))?;
    Ok(Json(aggregated))
}

/// GET /api/v1/rule-check/rooms — 房间语义自检（GitHub #177）：
/// `refno` 缺省出全量房间块表；`refno=<a_b>` 追加该物项视图（持久化归属 +
pub async fn rule_check_rooms(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::room::RoomsResponse>, ApiError> {
    use aios_database::spatial::rule_check::room;

    resolve_identity(&state, &request.identity)?;
    let semantics = room::load().await.map_err(ApiError::from_domain)?;
    let mut response = room::RoomsResponse {
        rooms: semantics.rooms_json(),
        element: None,
    };

    let Some(raw) = request
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Ok(Json(response));
    };
    let refno = RefU64::from_str(raw)
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| ApiError::bad_request(format!("refno 格式非法（应为 a/b 或 a_b）: {raw}")))?;

    let items = room::element_items(refno).await;
    let aabb = room::element_aabb(refno, &items);
    let candidate_rooms = aabb
        .map(|a| {
            semantics
                .candidate_rooms(&a)
                .iter()
                .map(|b| b.room_num.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut warnings = semantics.warnings.clone();
    // `:Firezone` 是同步直读，挪阻塞线程不占 worker。
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let firezone = tokio::task::spawn_blocking(move || room::firezone_of(service.as_ref(), refno))
        .await
        .map_err(|join| ApiError::from_domain(anyhow::anyhow!("firezone task: {join}")))?;
    let firezone_safety_train = firezone
        .as_deref()
        .and_then(room::parse_firezone)
        .and_then(|info| info.safety_train);
    let rooms = match room::rooms_of(&[refno]).await {
        Ok(mut map) => map.remove(&refno).unwrap_or_default().into_iter().collect(),
        Err(error) => {
            warnings.push(format!("持久化归属读取失败: {error}"));
            Vec::new()
        }
    };
    response.element = Some(room::ElementRoomJson {
        refno: refno.to_pdms_str(),
        aabb: aabb.as_ref().map(Into::into),
        rooms,
        candidate_rooms,
        firezone,
        firezone_safety_train,
        warnings,
    });
    Ok(Json(response))
}

/// GET /api/v1/rule-check/rooms/rules — 房间语义校验规则目录（配电室通道矩阵/蓄电池/出口数）。
pub async fn rule_check_room_rules(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<Vec<rule_check::room_rules::RoomRuleCatalogRow>>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    Ok(Json(rule_check::room_rules::room_rules_catalog()))
}

/// GET /api/v1/rule-check/rooms/run[?rules=elec-b22,elec-031] —
/// 对全部在册房间执行房间语义规则校验并输出违规清单与高亮定位 refno。
pub async fn rule_check_room_run(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::room_rules::RoomRuleCheckResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let ids: Option<Vec<String>> = request.rules.as_deref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: std::sync::Arc<dyn query::ElementAttributes> = service;
    let response = rule_check::room_rules::run(ids, attrs)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(response))
}

/// GET /api/v1/rule-check/attrs/rules — 属性/命名/通道/桥架序列/火灾分区规则目录。
pub async fn rule_check_attr_rules(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<Vec<rule_check::attr_rules::AttrRuleCatalogRow>>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    Ok(Json(rule_check::attr_rules::attr_rules_catalog()))
}

/// GET /api/v1/rule-check/attrs/run[?rules=layout-027,elec-042&refno=1_10,1_11] —
/// 执行属性/命名/通道/桥架序列/火灾分区规则；`refno` 可选传逗号分隔的交互选集（SITE/ZONE/桥架）。
pub async fn rule_check_attr_run(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::attr_rules::AttrRuleCheckResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let ids: Option<Vec<String>> = request.rules.as_deref().map(|raw| {
        raw.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    });
    let scope: Option<Vec<RefU64>> = match request
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let mut ordered = Vec::new();
            for token in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let r = RefU64::from_str(token)
                    .ok()
                    .filter(RefU64::is_valid)
                    .ok_or_else(|| {
                        ApiError::bad_request(format!("refno 格式非法（应为 a/b 或 a_b）: {token}"))
                    })?;
                ordered.push(r);
            }
            (!ordered.is_empty()).then_some(ordered)
        }
        None => None,
    };
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: std::sync::Arc<dyn query::ElementAttributes> = service;
    Ok(Json(rule_check::attr_rules::run(ids, scope, attrs).await))
}

/// `POST /api/v1/rule-check/runs` 请求体。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckCreateRunReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub params: rule_check::orchestrator::CreateRunParams,
}

/// `POST /api/v1/rule-check/run-delta` 请求体（GitHub #513 M3-2）。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckRunDeltaReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub params: rule_check::delta::CreateDeltaRunParams,
}

/// `GET /api/v1/rule-check/runs` 分页 query。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckListRunsReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

/// `GET /api/v1/rule-check/runs/{run_id}/findings` 分页与筛选 query。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckFindingsReq {
    pub kind: Option<String>,
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub discipline: Option<String>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

/// GET /api/v1/rule-check/readiness-audit — 规则校验数据就绪自检（GitHub #513 M3-1）。
pub async fn rule_check_readiness_audit(
    State(state): State<AppState>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<rule_check::readiness::ReadinessAuditReport>, ApiError> {
    resolve_identity(&state, &request)?;
    let attrs: Option<std::sync::Arc<dyn query::ElementAttributes>> = state
        .direct_tree
        .get()
        .await
        .ok()
        .map(|svc| svc as std::sync::Arc<dyn query::ElementAttributes>);
    let meshes_dir = aios_database::options::meshes_dir();
    Ok(Json(
        rule_check::readiness::collect_readiness_audit(attrs, &meshes_dir).await,
    ))
}

pub(crate) fn map_start_run_error(err: rule_check::orchestrator::StartRunError) -> ApiError {
    match err {
        rule_check::orchestrator::StartRunError::BadRequest(msg) => ApiError::bad_request(msg),
        rule_check::orchestrator::StartRunError::WritingInProgress { writing_dbnums } => {
            ApiError::conflict(format!(
                "以下 dbnum 正处于写入中（dbnum_write_state = writing），已拦停规则校验: {:?}",
                writing_dbnums
            ))
            .with_detail(json!({ "writing_dbnums": writing_dbnums }))
        }
        rule_check::orchestrator::StartRunError::PreconditionFailed { message, readiness } => {
            ApiError::precondition(message)
                .with_detail(serde_json::to_value(*readiness).unwrap_or(Value::Null))
        }
        rule_check::orchestrator::StartRunError::Internal(e) => ApiError::from_domain(e),
    }
}

pub(super) async fn execution_context(state: &AppState) -> Result<rule_check::orchestrator::RunExecutionContext, ApiError> {
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: std::sync::Arc<dyn query::ElementAttributes> = service;
    let mbd_service = crate::mbd::service()
        .await
        .ok()
        .map(rule_check::orchestrator::db_set_provider);
    let ctx = rule_check::orchestrator::RunExecutionContext {
        project: state.identity.project.clone(),
        mdb: state.identity.mdb.clone(),
        namespace: state.identity.namespace.clone(),
        attrs,
        meshes_dir: aios_database::options::meshes_dir().to_path_buf(),
        durable: rule_check::orchestrator::store_is_durable(),
        mbd_service,
    };
    Ok(ctx)
}

pub async fn rule_check_quick_run(
    State(state): State<AppState>,
    Json(request): Json<RuleCheckCreateRunReq>,
) -> Result<Json<rule_check::orchestrator::QuickRunResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let context = execution_context(&state).await?;
    rule_check::orchestrator::CheckRunManager::global()
        .quick_run(request.params, context)
        .await
        .map(Json)
        .map_err(map_start_run_error)
}

pub(super) async fn scoped_run(state: &AppState, run_id: &str) -> Result<rule_check::store::CheckRunRecord, ApiError> {
    let identity = &state.identity;
    rule_check::store::RuleCheckStore::global()
        .get_run(run_id)
        .await
        .map_err(ApiError::from_domain)?
        .filter(|row| row.belongs_to(&identity.project, &identity.mdb, &identity.namespace))
        .ok_or_else(|| ApiError::not_found(format!("规则校验任务不存在: {run_id}")))
}

/// POST /api/v1/rule-check/runs — 启动统一异步规则校验任务（返回 202 Accepted + run_id）。
pub async fn rule_check_create_run(
    State(state): State<AppState>,
    Json(request): Json<RuleCheckCreateRunReq>,
) -> Result<(StatusCode, Json<rule_check::store::CheckRunRecord>), ApiError> {
    resolve_identity(&state, &request.identity)?;
    let ctx = execution_context(&state).await?;
    if !ctx.durable {
        return Err(ApiError::service_unavailable(
            "rule_check.persistence.refused",
            "正式校验需要持久化存储",
        ));
    }
    let record = rule_check::orchestrator::CheckRunManager::global()
        .start_run(request.params, ctx)
        .await
        .map_err(map_start_run_error)?;
    Ok((StatusCode::ACCEPTED, Json(record)))
}

/// POST /api/v1/rule-check/run-delta — 启动增量局部规则重算任务（返回 202 Accepted + run_id，#513 M3-2）。
pub async fn rule_check_run_delta(
    State(state): State<AppState>,
    Json(request): Json<RuleCheckRunDeltaReq>,
) -> Result<(StatusCode, Json<rule_check::store::CheckRunRecord>), ApiError> {
    resolve_identity(&state, &request.identity)?;
    let ctx = execution_context(&state).await?;
    if !ctx.durable {
        return Err(ApiError::service_unavailable(
            "rule_check.persistence.refused",
            "正式校验需要持久化存储",
        ));
    }
    let record = rule_check::orchestrator::CheckRunManager::global()
        .start_delta_run(request.params, ctx)
        .await
        .map_err(map_start_run_error)?;
    Ok((StatusCode::ACCEPTED, Json(record)))
}

/// GET /api/v1/rule-check/runs — 分页列出历史规则校验任务（按创建时间倒序）。
pub async fn rule_check_list_runs(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckListRunsReq>,
) -> Result<Json<rule_check::store::RunPage>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let page = rule_check::store::RuleCheckStore::global()
        .list_scoped_runs(Some((&state.identity.project, &state.identity.mdb, &state.identity.namespace)),
            request.limit.unwrap_or(rule_check::store::DEFAULT_PAGE_LIMIT),
            request.offset.unwrap_or(0),
        )
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(page))
}

/// GET /api/v1/rule-check/runs/{run_id} — 查询单次规则校验任务的状态、水位快照与汇总统计。
pub async fn rule_check_get_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<rule_check::store::CheckRunRecord>, ApiError> {
    resolve_identity(&state, &request)?;
    let record = scoped_run(&state, &run_id).await?;
    Ok(Json(record))
}

/// GET /api/v1/rule-check/runs/{run_id}/findings — 分页查询单次任务的归一化违规清单。
pub async fn rule_check_get_run_findings(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(request): Query<RuleCheckFindingsReq>,
) -> Result<Json<rule_check::store::FindingPage>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let store = rule_check::store::RuleCheckStore::global();
    let record = scoped_run(&state, &run_id).await?;
    if !matches!(
        record.status,
        rule_check::store::CheckRunStatus::Completed | rule_check::store::CheckRunStatus::Degraded
    ) {
        return Err(ApiError::conflict("该批次尚无可用明细"));
    }
    if request
        .kind
        .as_deref()
        .is_some_and(|kind| !matches!(kind, "violation" | "pending_review"))
    {
        return Err(ApiError::bad_request("未知明细类型"));
    }
    let clean = |v: Option<String>| {
        v.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let filter = rule_check::store::FindingFilter {
        kind: request.kind,
        engine: clean(request.engine),
        rule_id: clean(request.rule_id),
        discipline: clean(request.discipline),
        severity: clean(request.severity),
        limit: request.limit.unwrap_or(rule_check::store::DEFAULT_PAGE_LIMIT),
        offset: request.offset.unwrap_or(0),
    };
    let page = store
        .run_page(&record, &filter)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(page))
}

#[derive(Deserialize)]
pub struct ReportRequest {
    #[serde(flatten)]
    identity: ProjectReq,
    format: String,
}

fn csv_cell(value: &str) -> String {
    let prefix = if value.trim_start().starts_with(['=', '+', '-', '@']) && value.parse::<f64>().is_err() {
        "'"
    } else {
        ""
    };
    format!("\"{}{}\"", prefix, value.replace('"', "\"\""))
}

fn csv_row(cells: &[&str]) -> String {
    cells.iter().map(|cell| csv_cell(cell)).collect::<Vec<_>>().join(",") + "\r\n"
}

pub async fn rule_check_report(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(req): Query<ReportRequest>,
) -> Result<axum::response::Response, ApiError> {
    use axum::body::{Body, Bytes};
    use rule_check::store::{CheckRunStatus, FindingFilter, RuleCheckStore};
    resolve_identity(&state, &req.identity)?;
    let record = scoped_run(&state, &run_id).await?;
    if !record.durable
        || !record.summary.details_complete
        || !matches!(record.status, CheckRunStatus::Completed | CheckRunStatus::Degraded)
    {
        return Err(ApiError::conflict("该批次没有完整留档，请重新执行正式校验"));
    }
    let csv = match req.format.as_str() {
        "csv" => true,
        "json" => false,
        _ => return Err(ApiError::bad_request("报告格式仅支持 json 或 csv")),
    };
    let store = RuleCheckStore::global();
    let expected = record.summary.total_findings + record.summary.pending_count;
    if store.count_findings(&run_id).await.map_err(ApiError::from_domain)? != expected {
        return Err(ApiError::conflict("明细数量与批次不符，无法生成正式报告"));
    }
    let page = store
        .run_page(
            &record,
            &FindingFilter {
                limit: 500,
                ..Default::default()
            },
        )
        .await
        .map_err(ApiError::from_domain)?;
    if page.total != expected {
        return Err(ApiError::conflict("明细数量与批次不符，无法生成正式报告"));
    }
    let stamp = chrono::Utc::now();
    let current_coverage = record.summary.current_geometry_coverage();
    let verdict_label = |v: rule_check::coverage::Verdict| {
        if current_coverage { json!(v).as_str().unwrap_or_default().to_owned() }
        else { "历史覆盖未知，需重新校验".to_owned() }
    };
    let mut prefix = if csv {
        let mut head = String::from("\u{feff}");
        head.push_str(&csv_row(&[
            "批次",
            &record.run_id,
            "项目",
            &record.project,
            "MDB",
            &record.mdb,
            "命名空间",
            &record.namespace,
            "状态",
            record.status.as_str(),
            "导出时间",
            &stamp.to_rfc3339(),
        ]));
        head.push_str(&csv_row(&["规则包版本", &record.rule_pack_revision.to_string(), "校验和",
            record.rule_pack_checksum.as_deref().unwrap_or_default(), "范围", &json!({"scope":record.scope,"bran_refno":record.bran_refno,
            "attr_refnos":record.attr_refnos,"engines":record.engines,"rules":record.rules,"precise":record.precise,"respect_scope":record.respect_scope}).to_string(),
            "开始",record.started_at.as_deref().unwrap_or_default(),"结束",record.finished_at.as_deref().unwrap_or_default()]));
        head.push_str(&csv_row(&[
            "运行结论",
            &verdict_label(record.summary.verdict),
            "几何覆盖版本", &record.summary.geometry_coverage_version.to_string(),
            "违规数",
            &record.summary.total_findings.to_string(),
            "待复核",
            &record.summary.pending_count.to_string(),
            "就绪",
            record.readiness_status.as_str(),
        ]));
        for w in &record.watermarks {
            head.push_str(&csv_row(&["模型水位", &json!(w).to_string()]));
        }
        for msg in record.summary.degraded_reasons.iter().chain(&record.warnings) {
            head.push_str(&csv_row(&["提示", msg]));
        }
        head.push_str(&csv_row(&[
            "引擎",
            "规则",
            "标题",
            "规范",
            "结论",
            "覆盖统计",
            "违规数",
            "精算统计",
        ]));
        for row in &record.summary.rule_results {
            head.push_str(&csv_row(&[
                &row.engine,
                &row.rule_id,
                &row.title,
                &row.assessment.effective_requirement,
                &verdict_label(row.assessment.verdict),
                &json!(row.assessment.coverage).to_string(),
                &row.violation_total.to_string(),
                &json!(row.precise).to_string(),
            ]));
        }
        head.push_str(&csv_row(&[
            "序号",
            "类型",
            "规则",
            "专业",
            "严重度",
            "源构件",
            "目标构件",
            "实测",
            "阈值",
            "有效规范",
            "精度",
            "说明",
            "原因",
            "指纹",
            "豁免状态",
            "关联构件",
            "见证点",
            "精算外表面距",
            "偏差",
            "着色",
            "复制构件",
            "管道分支",
            "房间",
        ]));
        head
    } else {
        format!(
            "{{\"exported_at\":{},\"geometry_coverage_current\":{},\"run\":{},\"findings\":[",
            json!(stamp.to_rfc3339()),
            current_coverage,
            json!(record)
        )
    };
    let stream = futures::stream::try_unfold(
        (0usize, Some(page), store, record, std::mem::take(&mut prefix)),
        move |(offset, first, store, record, mut chunk)| async move {
            if offset > expected {
                return Ok::<_, std::io::Error>(None);
            }
            let page = match first {
                Some(page) => page,
                None => store
                    .run_page(
                        &record,
                        &FindingFilter {
                            limit: 500,
                            offset,
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(std::io::Error::other)?,
            };
            let next = offset + page.items.len();
            if page.total != expected || next > expected || (next < expected && next == offset) {
                return Err(std::io::Error::other("报告分页不完整"));
            }
            let waivers = store
                .reconcile_waivers_for_findings(&page.items, stamp, false)
                .await
                .map_err(std::io::Error::other)?;
            for (idx, f) in page.items.iter().enumerate() {
                if f.seq != (offset + idx) as i64 {
                    return Err(std::io::Error::other("明细序号不连续"));
                }
                let status = waivers.get(&f.fingerprint).map(|w| w.status.as_str());
                if csv {
                    chunk.push_str(&csv_row(&[
                        &f.seq.to_string(),
                        &f.kind,
                        &f.rule_id,
                        &f.discipline,
                        &f.severity,
                        &f.source_refno,
                        f.target_refno.as_deref().unwrap_or_default(),
                        &f.measured_mm.map(|n| n.to_string()).unwrap_or_default(),
                        &f.threshold_mm.map(|n| n.to_string()).unwrap_or_default(),
                        &f.effective_requirement,
                        &f.accuracy,
                        &f.detail,
                        f.reason.as_deref().unwrap_or_default(),
                        &f.fingerprint,
                        status.unwrap_or_default(),
                        &json!(f.highlight_refnos).to_string(),
                        &json!(f.witness).to_string(),
                        &f.exact_surface_mm.map(|v| v.to_string()).unwrap_or_default(),
                        &f.margin_mm.map(|v| v.to_string()).unwrap_or_default(),
                        f.highlight_color.as_deref().unwrap_or_default(),
                        &f.copy_named.to_string(),
                        f.branch_refno.as_deref().unwrap_or_default(),
                        f.room_num.as_deref().unwrap_or_default(),
                    ]));
                } else {
                    if offset + idx != 0 {
                        chunk.push(',');
                    }
                    let mut item = json!(f);
                    item["waiver_status"] = json!(status);
                    chunk.push_str(&item.to_string());
                }
            }
            if next == expected && !csv {
                chunk.push_str("]}");
            }
            Ok(Some((
                Bytes::from(chunk),
                (
                    if next == expected { next + 1 } else { next },
                    None,
                    store,
                    record,
                    String::new(),
                ),
            )))
        },
    );
    Ok(axum::response::Response::builder()
        .header(
            "content-type",
            if csv {
                "text/csv; charset=utf-8"
            } else {
                "application/json"
            },
        )
        .header(
            "content-disposition",
            format!("attachment; filename=\"rule-check.{}\"", req.format),
        )
        .header("cache-control", "private, no-store")
        .body(Body::from_stream(stream))
        .expect("static response headers"))
}

/// POST /api/v1/rule-check/runs/{run_id}/cancel — 取消排队或运行中的规则校验任务。
pub async fn rule_check_cancel_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<rule_check::store::CheckRunRecord>, ApiError> {
    resolve_identity(&state, &request)?;
    scoped_run(&state, &run_id).await?;
    match rule_check::orchestrator::CheckRunManager::global()
        .cancel_run(&run_id)
        .await
        .map_err(ApiError::from_domain)?
    {
        rule_check::orchestrator::CancelRunOutcome::Cancelled(rec)
        | rule_check::orchestrator::CancelRunOutcome::AlreadyCancelled(rec) => Ok(Json(rec)),
        rule_check::orchestrator::CancelRunOutcome::AlreadyTerminal(rec) => Err(
            ApiError::conflict(format!(
                "规则校验任务 {run_id} 已结束（status={}），不可取消",
                rec.status.as_str()
            ))
            .with_detail(serde_json::to_value(rec).unwrap_or(Value::Null)),
        ),
        rule_check::orchestrator::CancelRunOutcome::NotFound => {
            Err(ApiError::not_found(format!("规则校验任务不存在: {run_id}")))
        }
    }
}

/// 校审/豁免持久化闸：与 `review::db::review_persistence()` 使用同一份判据，禁止在无放行的 `mem` 库上落盘。
pub(crate) fn ensure_rule_check_review_durable() -> Result<(), ApiError> {
    if let crate::review::db::ReviewPersistence::Refused(refusal) =
        crate::review::db::review_persistence()
    {
        return Err(ApiError::service_unavailable(
            "ephemeral_store_refused",
            refusal.message(),
        ));
    }
    Ok(())
}

pub(crate) fn map_waiver_error(err: rule_check::waiver::WaiverError) -> ApiError {
    match err {
        rule_check::waiver::WaiverError::BadRequest(msg) => ApiError::bad_request(msg),
        rule_check::waiver::WaiverError::Conflict(msg) => ApiError::conflict(msg),
        rule_check::waiver::WaiverError::Internal(e) => ApiError::from_domain(e),
    }
}

/// `GET /api/v1/rule-check/waivers` 查询参数。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckWaiverListReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub offset: Option<usize>,
}

/// `POST /api/v1/rule-check/waivers` 请求体（操作人身份以 JWT `TokenClaims` 为准）。
#[derive(Debug, Deserialize)]
pub struct RuleCheckUpsertWaiverReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub fingerprint: String,
    pub rule_id: String,
    pub engine: String,
    pub geom_hash: String,
    pub reason: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub review_task_id: Option<String>,
}

/// `POST /api/v1/rule-check/waivers/{fingerprint}/transition` 请求体（审核人身份以 JWT `TokenClaims` 为准）。
#[derive(Debug, Deserialize)]
pub struct RuleCheckTransitionWaiverReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub action: rule_check::waiver::WaiverAction,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub new_geom_hash: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// `POST /api/v1/rule-check/findings/{run_id}/{seq}/create-review-issue` 请求体（发起人身份以 JWT `TokenClaims` 为准）。
#[derive(Debug, Default, Deserialize)]
pub struct RuleCheckCreateReviewIssueReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub create_waiver: bool,
    #[serde(default)]
    pub waiver_reason: Option<String>,
}

/// GET /api/v1/rule-check/waivers — 分页列出豁免记录（GitHub #513 M2-2）。
pub async fn rule_check_list_waivers(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckWaiverListReq>,
) -> Result<Json<rule_check::waiver::WaiverPage>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let status = match request
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(rule_check::waiver::WaiverStatus::parse(raw).map_err(ApiError::bad_request)?),
        None => None,
    };
    let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let page = rule_check::store::RuleCheckStore::global()
        .list_waivers(&rule_check::waiver::WaiverFilter {
            status,
            rule_id: clean(request.rule_id),
            engine: clean(request.engine).map(|s| s.to_ascii_lowercase()),
            limit: request.limit.unwrap_or(rule_check::store::DEFAULT_PAGE_LIMIT),
            offset: request.offset.unwrap_or(0),
        })
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(page))
}

/// GET /api/v1/rule-check/waivers/{fingerprint} — 查询单条豁免详情及状态跃迁审计轨迹。
pub async fn rule_check_get_waiver(
    State(state): State<AppState>,
    Path(fingerprint): Path<String>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<rule_check::waiver::WaiverDetailResponse>, ApiError> {
    resolve_identity(&state, &request)?;
    let fp = rule_check::waiver::validate_fingerprint_v1(&fingerprint)
        .map_err(ApiError::bad_request)?;
    let store = rule_check::store::RuleCheckStore::global();
    let waiver = store
        .get_waiver(&fp)
        .await
        .map_err(ApiError::from_domain)?
        .ok_or_else(|| ApiError::not_found(format!("豁免记录不存在: {fp}")))?;
    let audit = store
        .list_waiver_audit(&fp)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(rule_check::waiver::WaiverDetailResponse {
        waiver,
        audit,
    }))
}

/// POST /api/v1/rule-check/waivers — 创建或重新提交豁免申请（经 `review_auth_middleware` 验签 + 持久化闸）。
pub async fn rule_check_upsert_waiver(
    State(state): State<AppState>,
    Extension(claims): Extension<crate::review::auth::TokenClaims>,
    Json(request): Json<RuleCheckUpsertWaiverReq>,
) -> Result<(StatusCode, Json<rule_check::waiver::WaiverRecord>), ApiError> {
    resolve_identity(&state, &request.identity)?;
    ensure_rule_check_review_durable()?;
    let actor = claims.user_id.trim().to_string();
    let input = rule_check::waiver::UpsertWaiverInput {
        fingerprint: request.fingerprint,
        rule_id: request.rule_id,
        engine: request.engine,
        geom_hash: request.geom_hash,
        reason: request.reason,
        actor,
        expires_at: request.expires_at,
        review_task_id: request.review_task_id,
    };
    let record = rule_check::store::RuleCheckStore::global()
        .upsert_waiver(input)
        .await
        .map_err(map_waiver_error)?;
    Ok((StatusCode::CREATED, Json(record)))
}

/// POST /api/v1/rule-check/waivers/{fingerprint}/transition — 审核豁免（经 `review_auth_middleware` 验签 + 持久化闸）。
pub async fn rule_check_transition_waiver(
    State(state): State<AppState>,
    Extension(claims): Extension<crate::review::auth::TokenClaims>,
    Path(fingerprint): Path<String>,
    Json(request): Json<RuleCheckTransitionWaiverReq>,
) -> Result<Json<rule_check::waiver::WaiverRecord>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    ensure_rule_check_review_durable()?;
    let input = rule_check::waiver::TransitionWaiverInput {
        action: request.action,
        actor: claims.user_id.trim().to_string(),
        note: request.note,
        new_geom_hash: request.new_geom_hash,
        expires_at: request.expires_at,
    };
    let record = rule_check::store::RuleCheckStore::global()
        .transition_waiver(&fingerprint, input)
        .await
        .map_err(map_waiver_error)?
        .ok_or_else(|| ApiError::not_found(format!("豁免记录不存在: {fingerprint}")))?;
    Ok(Json(record))
}

/// POST /api/v1/rule-check/findings/{run_id}/{seq}/create-review-issue —
/// 将规则违规项交接为三维校审工单 + BCF 3D 视点并可选创建/回链豁免（经 `review_auth_middleware` 验签 + 持久化闸）。
pub async fn rule_check_create_review_issue(
    State(state): State<AppState>,
    Extension(claims): Extension<crate::review::auth::TokenClaims>,
    Path((run_id, seq)): Path<(String, i64)>,
    Json(request): Json<RuleCheckCreateReviewIssueReq>,
) -> Result<
    (
        StatusCode,
        Json<crate::review::integration::RuleReviewIssueHandoffResponse>,
    ),
    ApiError,
> {
    resolve_identity(&state, &request.identity)?;
    ensure_rule_check_review_durable()?;
    let requester_id = claims.user_id.trim().to_string();
    if requester_id.is_empty() {
        return Err(ApiError::bad_request("TokenClaims.user_id 不能为空"));
    }
    let record = scoped_run(&state, &run_id).await?;
    if !record.durable
        || !matches!(
            record.status,
            rule_check::store::CheckRunStatus::Completed | rule_check::store::CheckRunStatus::Degraded
        )
    {
        return Err(ApiError::conflict("不可交接未完成批次"));
    }
    let finding = rule_check::store::RuleCheckStore::global()
        .get_finding_by_seq(&run_id, seq)
        .await
        .map_err(ApiError::from_domain)?
        .filter(|f| f.kind == "violation")
        .ok_or_else(|| {
            ApiError::not_found(format!("规则校验违规项不存在: run_id={run_id}, seq={seq}"))
        })?;
    let db = crate::review::db::fresh_review_db()
        .await
        .map_err(|e| ApiError::service_unavailable("review_db_unavailable", format!("{e:#}")))?;
    let requester_name = if claims.user_name.trim().is_empty() {
        requester_id.clone()
    } else {
        claims.user_name.trim().to_string()
    };
    let project_id = if claims.project_id.trim().is_empty() {
        state.identity.project.clone()
    } else {
        claims.project_id.trim().to_string()
    };
    let priority = request
        .priority
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "medium".to_string());
    // 同项目并发双击只保留一次交接，已有未关闭单据优先沿用。
    static HANDOFF: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _handoff = HANDOFF.lock().await;
    let mut previous = db.query("SELECT id_str,form_id FROM review_tasks WHERE source='rule_check' AND model_name=$model AND deleted!=true AND status NOT IN ['approved','cancelled'] AND rule_fingerprint=$fp AND form_id IN (SELECT VALUE form_id FROM review_forms WHERE project_id=$project AND deleted!=true) LIMIT 1")
        .bind(("model",state.identity.project.clone())).bind(("project",project_id.clone())).bind(("fp",finding.fingerprint.clone()))
        .await.map_err(|e|ApiError::from_domain(e.into()))?;
    let duplicates:Vec<Value>=previous.take(0).map_err(|e|ApiError::from_domain(e.into()))?;
    if let Some(old)=duplicates.first(){
        return Err(ApiError::conflict("该违规已有未关闭校审任务，请在校审面板继续处理").with_detail(old.clone()));
    }
    let resp = crate::review::integration::create_review_issue_from_finding_on(
        &db,
        &finding,
        &crate::review::integration::CreateRuleReviewIssueParams {
            project_id,
            requester_id,
            requester_name,
            model_name: state.identity.project.clone(),
            title: request.title,
            description: request.description,
            priority,
            create_waiver: request.create_waiver,
            waiver_reason: request.waiver_reason,
        },
    )
    .await
    .map_err(map_waiver_error)?;
    Ok((StatusCode::CREATED, Json(resp)))
}

pub(crate) fn map_governance_error(err: rule_check::governance::GovernanceError) -> ApiError {
    match err {
        rule_check::governance::GovernanceError::BadRequest(msg) => ApiError::bad_request(msg),
        rule_check::governance::GovernanceError::NotFound(msg) => ApiError::not_found(msg),
        rule_check::governance::GovernanceError::RevisionConflict { expected, actual } => {
            ApiError::conflict(format!(
                "规则包版本冲突：期望 revision={expected}，当前 revision={actual}"
            ))
            .with_detail(json!({ "expected_revision": expected, "actual_revision": actual }))
        }
        rule_check::governance::GovernanceError::Internal(e) => ApiError::from_domain(e),
    }
}

/// `PUT /api/v1/rule-check/rule-pack` 请求体。
#[derive(Debug, Deserialize)]
pub struct RuleCheckSavePackReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub expected_revision: u64,
    #[serde(default)]
    pub overrides: std::collections::BTreeMap<String, rule_check::governance::RuleOverride>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub comment: String,
}

/// `POST /api/v1/rule-check/rule-pack/rollback` 请求体。
#[derive(Debug, Deserialize)]
pub struct RuleCheckRollbackPackReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub expected_revision: u64,
    pub target_revision: u64,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub comment: String,
}

/// GET /api/v1/rule-check/rule-pack — 读取当前项目生效的版本化规则包（无记录时返回 revision=0 默认包）。
pub async fn rule_check_get_rule_pack(
    State(state): State<AppState>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<rule_check::governance::RulePackRecord>, ApiError> {
    resolve_identity(&state, &request)?;
    let pack = rule_check::store::RuleCheckStore::global()
        .get_active_rule_pack(&state.identity.project)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(pack))
}

/// GET /api/v1/rule-check/rule-pack/revisions — 分页列出当前项目规则包修订历史。
pub async fn rule_check_list_rule_pack_revisions(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckListRunsReq>,
) -> Result<Json<rule_check::governance::RulePackRevisionPage>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let page = rule_check::store::RuleCheckStore::global()
        .list_rule_pack_revisions(
            &state.identity.project,
            request.limit.unwrap_or(rule_check::store::DEFAULT_PAGE_LIMIT),
            request.offset.unwrap_or(0),
        )
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(page))
}

/// PUT /api/v1/rule-check/rule-pack — 按 `expected_revision` CAS 保存项目级规则覆盖（受持久化闸保护）。
pub async fn rule_check_save_rule_pack(
    State(state): State<AppState>,
    Json(request): Json<RuleCheckSavePackReq>,
) -> Result<Json<rule_check::governance::RulePackRecord>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    ensure_rule_check_review_durable()?;
    let actor = request
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("deploy-dash")
        .to_string();
    let saved = rule_check::store::RuleCheckStore::global()
        .save_rule_pack(rule_check::governance::SaveRulePackInput {
            project: state.identity.project.clone(),
            expected_revision: request.expected_revision,
            overrides: request.overrides,
            actor,
            comment: request.comment,
        })
        .await
        .map_err(map_governance_error)?;
    Ok(Json(saved))
}

/// POST /api/v1/rule-check/rule-pack/rollback — 按 `expected_revision` CAS 回滚至指定修订（append-only）。
pub async fn rule_check_rollback_rule_pack(
    State(state): State<AppState>,
    Json(request): Json<RuleCheckRollbackPackReq>,
) -> Result<Json<rule_check::governance::RulePackRecord>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    ensure_rule_check_review_durable()?;
    let actor = request
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("deploy-dash")
        .to_string();
    let rolled = rule_check::store::RuleCheckStore::global()
        .rollback_rule_pack(rule_check::governance::RollbackRulePackInput {
            project: state.identity.project.clone(),
            expected_revision: request.expected_revision,
            target_revision: request.target_revision,
            actor,
            comment: request.comment,
        })
        .await
        .map_err(map_governance_error)?;
    Ok(Json(rolled))
}
