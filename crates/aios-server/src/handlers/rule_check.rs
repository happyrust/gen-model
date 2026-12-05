#![allow(unused_imports)]
use std::str::FromStr;
use std::time::Duration;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::Context;
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use aios_database::data_interface::initialization_phase::InitializationNotReady;
use aios_database::data_interface::on_demand_model::{
    ModelGenerationInProgress, ModelStaleAfterGeneration, UnresolvableRoot,
};
use aios_database::fast_model::{rule_check, spatial_clearance, spatial_query, surface_clearance};
use crate::{ApiError, AppState, ServiceIdentity};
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
/// 空间树未就绪时结果为空（`tree_state`/`warnings` 说明），由调用方决定重试。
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
    let attrs: std::sync::Arc<dyn spatial_query::ElementAttributes> = service;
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
/// `brans_failed`，不中断整批。
pub async fn rule_check_bran_run_all(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::bran_rules::BranRunAllResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let started = std::time::Instant::now();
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
    let brans = aios_database::fast_model::spatial_tube_index::read_from(&aios_core::SUL_DB)
        .await
        .map_err(ApiError::from_domain)?;
    let attrs = match (requested_scope.is_some(), state.direct_tree.get().await) {
        (_, Ok(service)) => Some(service),
        // 带了范围参数却读不到属性面时显式报错，不静默退回全项目（#415）。
        (true, Err(err)) => return Err(ApiError::from_domain(err)),
        (false, Err(_)) => None,
    };
    let mut all_branches: Vec<RefU64> = brans.keys().copied().collect();
    let (filtered_branches, scope_applied, scope_warnings) = match (&requested_scope, &attrs) {
        (Some(req_scope), Some(service)) => {
            let req_scope = req_scope.clone();
            let service = service.clone();
            tokio::task::spawn_blocking(move || {
                let resolved = rule_check::resolve_site_zone_scope(&req_scope, service.as_ref());
                let kept: Vec<RefU64> = all_branches
                    .into_iter()
                    .filter(|&b| rule_check::in_site_zone_scope(b, &resolved, service.as_ref()))
                    .collect();
                (kept, Some(resolved.applied), resolved.warnings)
            })
            .await
            .map_err(|join| ApiError::from_domain(anyhow::anyhow!("范围过滤任务异常结束: {join}")))?
        }
        _ => {
            all_branches.shrink_to_fit();
            (all_branches, None, Vec::new())
        }
    };
    let brans_total = filtered_branches.len();
    let mut failures: Vec<String> = Vec::new();
    let mut by_db: std::collections::BTreeMap<u32, Vec<(RefU64, _)>> =
        std::collections::BTreeMap::new();
    for branch in filtered_branches {
        let text = RefnoEnum::from(branch).to_pdms_str();
        match aios_database::fast_model::e3d_model_service::parse_refno(&text) {
            Ok(refno) => by_db.entry(refno.dbno()).or_default().push((branch, refno)),
            Err(error) => failures.push(format!("{text}: {error:#}")),
        }
    }
    let service = crate::mbd::service().await?;
    let (scope_cfg, scope_cfg_warning) = rule_check::load_scope_naming_config_with_warning();
    let mut scope_warnings = scope_warnings;
    if let Some(warn) = scope_cfg_warning {
        scope_warnings.push(warn);
    }
    let mut per_branch = Vec::new();
    let mut brans_skipped = 0usize;
    let mut brans_missing_db = 0usize;
    let mut group_failed_brans = 0usize;
    let mut group_failure_msgs = 0usize;
    for (dbno, group) in by_db {
        let group_len = group.len();
        let service = service.clone();
        let attrs = attrs.clone();
        let ids = ids.clone();
        let scope_cfg = scope_cfg.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let set = service.build_set(dbno, None)?;
            let config = rule_check::bran_rules::BranRuleConfig::default();
            let mut done = Vec::with_capacity(group.len());
            let mut skipped = 0usize;
            let mut missing_db = 0usize;
            let mut failed = Vec::new();
            for (branch, refno) in group {
                let query = match aios_database::mbd::branch_query_for_rule_check(&set, refno) {
                    Ok(q) => q,
                    Err(aios_database::mbd::BranchQueryError::Db(
                        e3d_io::db_element::DbElementError::DbNotRegistered { .. },
                    )) => {
                        missing_db += 1;
                        continue;
                    }
                    Err(
                        aios_database::mbd::BranchQueryError::NotRouteContainer { .. }
                        | aios_database::mbd::BranchQueryError::NotPipeRoute { .. },
                    ) => {
                        skipped += 1;
                        continue;
                    }
                    Err(error) => {
                        let msg = error.to_string();
                        if msg.contains("没注册进这个 DbSet") {
                            missing_db += 1;
                        } else if msg.contains("branch has no members") {
                            skipped += 1;
                        } else {
                            failed.push(format!("{}: {msg}", branch.to_pdms_str()));
                        }
                        continue;
                    }
                };
                let chain = match rule_check::bran::BranchChain::from_query(branch, &query.result) {
                    Ok(chain) => chain,
                    Err(message) => {
                        failed.push(format!("{}: {message}", branch.to_pdms_str()));
                        continue;
                    }
                };
                done.push(match attrs.as_deref() {
                    Some(attrs) => rule_check::bran_rules::evaluate_chain_in_scope(
                        &chain,
                        ids.as_deref(),
                        &config,
                        rule_check::bran_rules::BranScope {
                            instrument_tubing: rule_check::is_instrument_tubing_refno_with_config(
                                branch,
                                Some(branch),
                                attrs,
                                &scope_cfg,
                            ),
                            respect_scope,
                        },
                    ),
                    None => rule_check::bran_rules::evaluate_chain(&chain, ids.as_deref(), &config),
                });
            }
            anyhow::Ok((done, skipped, missing_db, failed))
        })
        .await;
        match outcome {
            Ok(Ok((done, skipped, missing_db, failed))) => {
                per_branch.extend(done);
                brans_skipped += skipped;
                brans_missing_db += missing_db;
                failures.extend(failed);
            }
            Ok(Err(error)) => {
                let msg = format!("{error:#}");
                if msg.contains("没注册进这个 DbSet") {
                    brans_missing_db += group_len;
                } else {
                    group_failed_brans += group_len;
                    group_failure_msgs += 1;
                    failures.push(format!("库 {dbno} 打不开: {msg}"));
                }
            }
            Err(join) => {
                group_failed_brans += group_len;
                group_failure_msgs += 1;
                failures.push(format!("库 {dbno} 的评测任务异常结束: {join}"));
            }
        }
    }
    let branch_failed_count = failures.len().saturating_sub(group_failure_msgs);
    let mut aggregated = rule_check::bran_rules::aggregate_run_all(
        per_branch,
        ids.as_deref(),
        brans_total,
        failures,
        started.elapsed().as_millis(),
    );
    aggregated.brans_failed = branch_failed_count + group_failed_brans;
    aggregated.brans_skipped = brans_skipped;
    aggregated.brans_missing_db = brans_missing_db;
    if brans_missing_db > 0 {
        aggregated.warnings.insert(
            0,
            format!("有 {brans_missing_db} 根 BRAN 因依赖库不在当前 MDB 而跳过"),
        );
    }
    if brans_skipped > 0 {
        aggregated.warnings.insert(
            0,
            format!("有 {brans_skipped} 根 BRAN 因非路由容器或空支管跳过"),
        );
    }
    aggregated.scope_applied = scope_applied;
    if !scope_warnings.is_empty() {
        let mut combined = scope_warnings;
        combined.extend(aggregated.warnings);
        aggregated.warnings = combined;
    }
    Ok(Json(aggregated))
}

/// GET /api/v1/rule-check/rooms — 房间语义自检（GitHub #177）：
/// `refno` 缺省出全量房间块表；`refno=<a_b>` 追加该物项视图（持久化归属 +
/// `:Firezone` 原文与安全序列 + 世界盒 + 几何候选房）。
pub async fn rule_check_rooms(
    State(state): State<AppState>,
    Query(request): Query<RuleCheckReq>,
) -> Result<Json<rule_check::room::RoomsResponse>, ApiError> {
    use aios_database::fast_model::rule_check::room;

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
    let attrs: std::sync::Arc<dyn spatial_query::ElementAttributes> = service;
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
    let attrs: std::sync::Arc<dyn spatial_query::ElementAttributes> = service;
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
    let attrs: Option<std::sync::Arc<dyn spatial_query::ElementAttributes>> = state
        .direct_tree
        .get()
        .await
        .ok()
        .map(|svc| svc as std::sync::Arc<dyn spatial_query::ElementAttributes>);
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

/// POST /api/v1/rule-check/runs — 启动统一异步规则校验任务（返回 202 Accepted + run_id）。
pub async fn rule_check_create_run(
    State(state): State<AppState>,
    Json(request): Json<RuleCheckCreateRunReq>,
) -> Result<(StatusCode, Json<rule_check::store::CheckRunRecord>), ApiError> {
    rule_check::ensure_host_registered();
    resolve_identity(&state, &request.identity)?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: std::sync::Arc<dyn spatial_query::ElementAttributes> = service;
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
    rule_check::ensure_host_registered();
    resolve_identity(&state, &request.identity)?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let attrs: std::sync::Arc<dyn spatial_query::ElementAttributes> = service;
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
    let page = rule_check::store::list_runs(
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
    let record = rule_check::store::get_run(&run_id)
        .await
        .map_err(ApiError::from_domain)?
        .ok_or_else(|| ApiError::not_found(format!("规则校验任务不存在: {run_id}")))?;
    Ok(Json(record))
}

/// GET /api/v1/rule-check/runs/{run_id}/findings — 分页查询单次任务的归一化违规清单。
pub async fn rule_check_get_run_findings(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(request): Query<RuleCheckFindingsReq>,
) -> Result<Json<rule_check::store::FindingPage>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let exists = rule_check::store::get_run(&run_id)
        .await
        .map_err(ApiError::from_domain)?
        .is_some();
    if !exists {
        return Err(ApiError::not_found(format!("规则校验任务不存在: {run_id}")));
    }
    let clean = |v: Option<String>| {
        v.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let filter = rule_check::store::FindingFilter {
        engine: clean(request.engine),
        rule_id: clean(request.rule_id),
        discipline: clean(request.discipline),
        severity: clean(request.severity),
        limit: request.limit.unwrap_or(rule_check::store::DEFAULT_PAGE_LIMIT),
        offset: request.offset.unwrap_or(0),
    };
    let page = rule_check::store::query_findings(&run_id, &filter)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(page))
}

/// POST /api/v1/rule-check/runs/{run_id}/cancel — 取消排队或运行中的规则校验任务。
pub async fn rule_check_cancel_run(
    State(state): State<AppState>,
    Path(run_id): Path<String>,
    Query(request): Query<ProjectReq>,
) -> Result<Json<rule_check::store::CheckRunRecord>, ApiError> {
    resolve_identity(&state, &request)?;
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
    let page = rule_check::waiver::list_waivers(&rule_check::waiver::WaiverFilter {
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
    let waiver = rule_check::waiver::get_waiver(&fp)
        .await
        .map_err(ApiError::from_domain)?
        .ok_or_else(|| ApiError::not_found(format!("豁免记录不存在: {fp}")))?;
    let audit = rule_check::waiver::list_waiver_audit(&fp)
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
    let record = rule_check::waiver::upsert_waiver(input)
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
    let record = rule_check::waiver::transition_waiver(&fingerprint, input)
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
) -> Result<(StatusCode, Json<crate::review::integration::RuleReviewIssueHandoffResponse>), ApiError> {
    resolve_identity(&state, &request.identity)?;
    ensure_rule_check_review_durable()?;
    let requester_id = claims.user_id.trim().to_string();
    if requester_id.is_empty() {
        return Err(ApiError::bad_request("TokenClaims.user_id 不能为空"));
    }
    let finding = rule_check::store::get_finding_by_seq(&run_id, seq)
        .await
        .map_err(ApiError::from_domain)?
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
    let pack = rule_check::governance::get_active_rule_pack(&state.identity.project)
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
    let page = rule_check::governance::list_rule_pack_revisions(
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
    let saved = rule_check::governance::save_rule_pack(rule_check::governance::SaveRulePackInput {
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
    let rolled =
        rule_check::governance::rollback_rule_pack(rule_check::governance::RollbackRulePackInput {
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

