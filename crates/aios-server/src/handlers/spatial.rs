use std::str::FromStr;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;

use aios_database::{spatial::clearance, spatial::query};
use aios_surface_clearance as surface_clearance;
use crate::{ApiError, AppState};
use super::*;

mod room_routes;

/// `GET /api/v1/spatial/nearby[/refnos]` 的 query 串：身份三格 + 查询参数原文。
/// 查询参数全部按字串收、由 `spatial::query::SpatialQueryParams::parse` 解析：`serde(flatten)`
/// 「invalid type: string」；自己解还能给出中文错误信息。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialNearbyReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub query: query::RawSpatialQuery,
}

/// `spatial/*` 的错误：`ApiError` 之外多一档「空间树未就绪」（spec §4.13）。
#[derive(Debug)]
pub enum SpatialApiError {
    Api(ApiError),
    NotReady(aios_database::spatial::state::SpatialTreeState),
}

impl From<ApiError> for SpatialApiError {
    fn from(error: ApiError) -> Self {
        Self::Api(error)
    }
}

impl From<query::SpatialQueryError> for SpatialApiError {
    fn from(error: query::SpatialQueryError) -> Self {
        use query::SpatialQueryError;
        match error {
            SpatialQueryError::BadRequest(message) => Self::Api(ApiError::bad_request(message)),
            SpatialQueryError::NotFound(message) => Self::Api(ApiError::not_found(message)),
            SpatialQueryError::NotReady(state) => Self::NotReady(state),
            // 给了 `rooms=` 而房间体制答不出来（开关关 / 模型未就绪 / 非 hd·hh 构建）：422，`detail.status`
            // 与 `GET /spatial/rooms` 的 `status` 同一套字面值，客户端据此收起房间块并写原因（ADR 0067，Q5）。
            SpatialQueryError::RoomsUnavailable { status, reason } => Self::Api(
                ApiError::precondition(format!(
                    "房间过滤此刻不可用（{status}）{}",
                    reason
                        .as_deref()
                        .map(|reason| format!("：{reason}"))
                        .unwrap_or_default()
                ))
                .with_detail(json!({
                    "reason": "rooms_unavailable",
                    "status": status,
                    "message": reason,
                })),
            ),
            SpatialQueryError::Internal(error) => Self::Api(ApiError::from_domain(error)),
        }
    }
}

impl IntoResponse for SpatialApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Api(error) => error.into_response(),
            Self::NotReady(state) => {
                let retry_after = query::RETRY_AFTER_SECS;
                let body = json!({
                    "code": "spatial_not_ready",
                    "message": format!(
                        "空间树状态为 {}，范围查询暂不可用；{retry_after} 秒后重试",
                        state.as_str()
                    ),
                    "detail": { "state": state.as_str() },
                });
                let mut response = (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, header::HeaderValue::from(retry_after));
                response
            }
        }
    }
}

/// `source_mode=bran_centerline` 的预取：BRAN 的真实中心线来自 E3D 库（`mbd::branch_query`，
/// 与 `/api/mbd/v2/pipe` 同一份成员序 + 隐式管身），读盘要落在 `spawn_blocking` 里、并且必须在
/// 拿树的读锁**之前**读完——查询流水线整段都在锁内跑，不能在那里等 I/O。
/// 其它 `source_mode` 直接给 `None`，一次库都不读。
pub(crate) async fn prepare_centerline(
    source_mode: query::SourceMode,
    branch: Option<RefU64>,
) -> Result<Option<aios_database::spatial::centerline::BranCenterline>, SpatialApiError> {
    prepare_centerline_versioned(source_mode, branch)
        .await
        .map(|prepared| prepared.map(|(centerline, _version)| centerline))
}

/// 同 [`prepare_centerline`]，另回这次读成员序钉住的源库版本（`branch_query` 的 `source_version`）。
pub(crate) async fn prepare_centerline_versioned(
    source_mode: query::SourceMode,
    branch: Option<RefU64>,
) -> Result<
    Option<(
        aios_database::spatial::centerline::BranCenterline,
        clearance::ModelVersionJson,
    )>,
    SpatialApiError,
> {
    use aios_database::spatial::centerline::BranCenterline;

    if source_mode != query::SourceMode::BranCenterline {
        return Ok(None);
    }
    let Some(branch) = branch else {
        return Err(
            ApiError::bad_request("source_mode=bran_centerline 要给一条 BRAN 的 refno").into(),
        );
    };
    let (query, _dbnum) = query_branch(branch).await?;
    let version = clearance::ModelVersionJson {
        dbnum: query.source_version.dbnum,
        sesno: query.source_version.sesno,
    };
    BranCenterline::from_branch(branch, &query.result)
        .map(|centerline| Some((centerline, version)))
        .map_err(|message| ApiError::precondition(message).into())
}

/// 读一条 BRAN 的成员序（`mbd::branch_query`，`spawn_blocking` 里读盘）。回 `(结果, 库号)`；
/// refno 解析失败 400、库里没有 404、不是 BRAN / 拼不出 422（`mbd::api_error`）。
pub(crate) async fn query_branch(
    branch: RefU64,
) -> Result<
    (
        aios_database::mbd::branch_query::BranchQueryWithDiameters,
        Option<u32>,
    ),
    SpatialApiError,
> {
    let text = RefnoEnum::from(branch).to_pdms_str();
    let refno = aios_database::model::service::parse_refno(&text)
        .map_err(|error| ApiError::bad_request(format!("refno `{text}` 无法解析：{error:#}")))?;
    let dbnum = u32::try_from(refno.dbno()).ok();
    let set = crate::mbd::service()
        .await?
        .build_set(refno.dbno(), None)
        .map_err(ApiError::from_domain)?;
    let result =
        tokio::task::spawn_blocking(move || aios_database::mbd::branch_query_with_diameters(&set, refno))
            .await
            .map_err(|join| {
                ApiError::from_domain(anyhow::anyhow!("centerline task aborted: {join}"))
            })?
            .map_err(crate::mbd::api_error)?;
    Ok((result, dbnum))
}

/// 规则校验专用的单根 BRAN 建链读取（允许属主为 `HVAC` 的风管 BRAN，#416）。
pub(crate) async fn query_branch_for_rule_check(
    branch: RefU64,
) -> Result<
    (
        aios_database::mbd::branch_query::BranchQueryWithDiameters,
        Option<u32>,
    ),
    SpatialApiError,
> {
    let text = RefnoEnum::from(branch).to_pdms_str();
    let refno = aios_database::model::service::parse_refno(&text)
        .map_err(|error| ApiError::bad_request(format!("refno `{text}` 无法解析：{error:#}")))?;
    let dbnum = u32::try_from(refno.dbno()).ok();
    let set = crate::mbd::service()
        .await?
        .build_set(refno.dbno(), None)
        .map_err(ApiError::from_domain)?;
    let result = tokio::task::spawn_blocking(move || {
        aios_database::mbd::branch_query_for_rule_check(&set, refno)
    })
    .await
    .map_err(|join| ApiError::from_domain(anyhow::anyhow!("rule-check bran task aborted: {join}")))?
    .map_err(crate::mbd::api_error)?;
    Ok((result, dbnum))
}

/// `GET /api/v1/spatial/centerline` 的 query 串：身份三格 + `refno`。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialCenterlineReq {
    pub include_insulation: Option<String>,
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// BRAN 的 refno，`a_b` / `a/b`
    pub refno: Option<String>,
}

fn check_read_version(
    versions: &aios_database::mbd::branch_query::BranchReadVersion,
    tree: &aios_database::model_domain::direct_tree::DirectTreeService,
) -> Result<(), SpatialApiError> {
    let store = tree.tree_store();
    let primary = versions
        .databases
        .iter()
        .any(|db| db.dbnum == versions.dbnum && db.sesno == versions.sesno && db.db_type == "DESI");
    // 设计树的 metadata 仅列出元素库。目录和字典必须从同一份 MDB 读取视图逐库核对。
    if !primary
        || versions.databases.iter().any(|db| {
            !store.metadata(db.dbnum).is_ok_and(|m| {
                m.source.sesno == db.sesno && m.db_type.eq_ignore_ascii_case(&db.db_type)
            })
        })
    {
        return Err(ApiError::precondition("目录、管道与属性会话不匹配，请刷新后重试").into());
    }
    Ok(())
}

/// GET /api/v1/spatial/centerline — 一条 BRAN 的真实中心线线段表（成员到达→离开点 + 隐式管身，
/// E3D 世界 mm，带成员 noun 与外径），给前端做「两条 BRAN 直段的平行间距」这类要真实轴线的几何
/// （spec §4.13.3）。只读库、不碰空间树；错误映射同 `source_mode=bran_centerline`。
pub async fn spatial_centerline(
    State(state): State<AppState>,
    Query(request): Query<SpatialCenterlineReq>,
) -> Result<Json<aios_database::spatial::centerline::CenterlineResponse>, SpatialApiError> {
    use aios_database::spatial::centerline::{BranCenterline, centerline_response_with_diameters};

    resolve_identity(&state, &request.identity)?;
    let raw = request
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| ApiError::bad_request("refno 必填：一条 BRAN 的 refno（a_b / a/b）"))?;
    let branch = RefU64::from_str(raw)
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| {
            ApiError::bad_request(format!("refno 格式非法（应为 a/b 或 a_b）: {raw}"))
        })?;
    let (mut query, dbnum) = query_branch(branch).await?;
    let centerline = BranCenterline::from_branch(branch, &query.result)
        .map_err(|message| SpatialApiError::from(ApiError::precondition(message)))?;
    let mut response =
        centerline_response_with_diameters(&centerline, &query.result, dbnum, &query.diameters);
    if surface_clearance::parse_flag(
        "include_insulation",
        request.include_insulation.as_deref(),
        false,
    )
    .map_err(ApiError::bad_request)?
    {
        let service = state
            .direct_tree
            .get()
            .await
            .map_err(ApiError::from_domain)?;
        let meta = service.metadata().map_err(ApiError::from_domain)?;
        check_read_version(&query.source_version, service.as_ref())?;
        let epoch = meta.epoch();
        for segment in &mut response.segments {
            if segment.implicit {
                segment.insulation = Some(aios_database::spatial::insulation::resolve(
                    service.as_ref(),
                    branch,
                    &segment.refno,
                    segment
                        .diameter_evidence
                        .as_ref()
                        .and_then(|d| d.arrive_bore_mm),
                ));
            }
        }
        if response.segments.iter().any(|s| {
            s.insulation
                .as_ref()
                .is_some_and(|v| v.source.starts_with("ISPE "))
        }) {
            let mut known = query
                .source_version
                .databases
                .iter()
                .map(|v| v.dbnum)
                .collect::<std::collections::HashSet<_>>();
            let store = service.tree_store();
            for number in store.opened_dbnums() {
                let Ok(dbnum) = u32::try_from(number) else {
                    continue;
                };
                if known.contains(&dbnum) {
                    continue;
                }
                let db = store
                    .metadata(dbnum)
                    .map_err(|_| ApiError::precondition("无法确认新增目录库版本"))?;
                if !db.db_type.eq_ignore_ascii_case("CATA") {
                    continue;
                }
                known.insert(dbnum);
                query.source_version.databases.push(
                    aios_database::mbd::branch_query::DatabaseReadVersion {
                        dbnum,
                        sesno: db.source.sesno,
                        db_type: "CATA".into(),
                    },
                );
            }
            query.source_version.databases.sort_by_key(|db| db.dbnum);
        }
        if state
            .direct_tree
            .get()
            .await
            .map_err(ApiError::from_domain)?
            .lineage_epoch()
            != epoch
        {
            return Err(ApiError::precondition("保温读取期间模型已更新，请重试").into());
        }
    }
    response.source_version = Some(query.source_version);
    Ok(Json(response))
}

/// GET /api/v1/spatial/nearby — 按点或 refno + 半径在进程内 `GLOBAL_AABB_TREE` 里找周边构件，分页
/// （spec §4.13）。只读树、不取空间串行锁；树不在 Ready / ReadyEmpty 回 503 `spatial_not_ready`。
/// `source_mode=bran_centerline` 改沿 BRAN 的真实中心线走廊取候选（计划 §3.1）。
pub async fn spatial_nearby(
    State(state): State<AppState>,
    Query(request): Query<SpatialNearbyReq>,
) -> Result<Json<query::NearbyResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let params =
        query::SpatialQueryParams::parse(&request.query).map_err(ApiError::bad_request)?;
    let centerline = prepare_centerline(params.source_mode, branch_of(&params)).await?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let response = query::nearby(&params, centerline.as_ref(), service).await?;
    Ok(Json(response))
}

/// 目标是 refno 就给它，点模式没有 refno。中心线模式下的「必须给 refno」由参数解析挡，
pub(crate) fn branch_of(params: &query::SpatialQueryParams) -> Option<RefU64> {
    match params.target {
        query::Target::Refno(refno) => Some(refno),
        query::Target::Position(_) => None,
    }
}

/// GET /api/v1/spatial/nearby/branches: loaded BRAN owners, including implicit tubes.
pub async fn spatial_nearby_branches(
    State(state): State<AppState>,
    Query(request): Query<SpatialNearbyReq>,
) -> Result<Json<aios_database::spatial::branches::NearbyBranchesResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let params =
        query::SpatialQueryParams::parse(&request.query).map_err(ApiError::bad_request)?;
    // This route has one fixed coverage contract; do not silently ignore filters.
    if request.query.source_mode.is_some()
        || request.query.nouns.is_some()
        || request.query.rooms.is_some()
        || request.query.dbnums.is_some()
        || request.query.spec_values.is_some()
        || request.query.keyword.is_some()
        || request.query.shape.is_some()
        || request.query.sort.is_some()
        || params.include_self
        || params.include_negative
    {
        return Err(ApiError::bad_request(
            "周边管道查询仅接受 BRAN refno、radius、page/per_page，默认覆盖全部已加载库",
        )
        .into());
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(
        aios_database::spatial::branches::nearby(&params, service).await?,
    ))
}

/// GET /api/v1/spatial/rooms — 在册房间清单 + 房间体制此刻的状态（spec §4.13.4；plant3d-web ADR 0067 / 计划 2026-09-20）。
/// 给抽屉「按房间过滤」画可搜索下拉：`status` 不是 `ready` / `degraded` 时清单为空、`reason` 说为什么，客户端整块收起。
/// 只过身份门、只读常驻房间模型，不看空间树状态、不碰 `GLOBAL_AABB_TREE`；名字经 `DirectTreeService::name_of` 只对在册房间补（百级）。
/// `member_counts=1`（缺省关，Spec 038）：再按库里的归属关系数出每间房的构件数（`rooms[].member_count`），并给出
/// `member_counts`（数没数成、用时、没计入的几类、还欠着重算的库）。要读库、慢几秒（样例工程 4 – 6 秒，封顶 15 秒），所以要了才数；关着时响应逐字节不变。
/// 没有清单可给（`status` 不是 `ready` / `degraded`）时不数，`member_counts` 这个键也不出现。
pub async fn spatial_rooms(
    State(state): State<AppState>,
    Query(request): Query<SpatialRoomsReq>,
) -> Result<Json<aios_database::spatial::rooms::RoomsResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let member_counts =
        aios_surface_clearance::parse_flag("member_counts", request.member_counts.as_deref(), false)
            .map_err(ApiError::bad_request)?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let (mut response, model) = tokio::task::spawn_blocking(move || {
        aios_database::spatial::rooms::list_rooms_with_model(service.as_ref())
    })
    .await
    .map_err(|join| ApiError::from_domain(anyhow::anyhow!("rooms task aborted: {join}")))?;
    if member_counts && let Some(model) = model {
        let overlay=crate::room_assignments::overlay(&state).await?;
        response.attach_panel_gaps(&model.missing_panels);
        aios_database::spatial::room_counts::attach_member_counts(
            &mut response,
            &model.map.rooms,
        )
        .await;
        overlay.finish_counts(&mut response).await?;
    }
    Ok(Json(response))
}

/// `GET /api/v1/spatial/rooms` 的 query 串：身份三格 + `member_counts=`（取值与非法值的处理同 `tubes`）。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialRoomsReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub member_counts: Option<String>,
}

/// GET /api/v1/spatial/nearby/refnos — 同参、不分页的完整命中 refno 集（spec §4.13）。
pub async fn spatial_nearby_refnos(
    State(state): State<AppState>,
    Query(request): Query<SpatialNearbyReq>,
) -> Result<Json<query::NearbyRefnosResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let params =
        query::SpatialQueryParams::parse(&request.query).map_err(ApiError::bad_request)?;
    let centerline = prepare_centerline(params.source_mode, branch_of(&params)).await?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let response = query::nearby_refnos(&params, centerline.as_ref(), service).await?;
    Ok(Json(response))
}

/// 树路由的叶子选择器原文（叶子超上限后只取一组：`unit=<单元 refno>` / `other_noun=<NOUN>`）+ `tubes=`（BRAN 单元下补直段行，
/// 缺省关；spec §4.13.5「`tubes=1`」，计划 `docs/plans/2026-09-22-room-tree-tube-segments-backend-dev-plan.md`）。
#[derive(Debug, Default, Deserialize)]
pub struct RawLeafSelector {
    pub unit: Option<String>,
    pub other_noun: Option<String>,
    pub leaf_page: Option<String>,
    pub include_intersecting_rooms: Option<String>,
    pub tubes: Option<String>,
    pub route_members: Option<String>,
}

/// `GET /api/v1/spatial/nearby/tree` 与 `rooms/{refno}/tree` 的 query 串：身份三格 + `nearby` 全部参数原文 + 叶子选择器。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialTreeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub query: query::RawSpatialQuery,
    #[serde(flatten)]
    pub leaves: RawLeafSelector,
}

pub(crate) fn tree_options(
    raw: &RawLeafSelector,
) -> Result<aios_database::spatial::tree_view::TreeOptions, SpatialApiError> {
    use aios_database::spatial::tree_view::{LeafSelector, TreeOptions};
    let only = LeafSelector::parse_request(
        raw.unit.as_deref(),
        raw.other_noun.as_deref(),
        raw.leaf_page.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    let tubes = aios_surface_clearance::parse_flag("tubes", raw.tubes.as_deref(), false)
        .map_err(ApiError::bad_request)?;
    let include_intersecting_rooms = aios_surface_clearance::parse_flag(
        "include_intersecting_rooms",
        raw.include_intersecting_rooms.as_deref(),
        false,
    )
    .map_err(ApiError::bad_request)?;
    Ok(TreeOptions {
        include_intersecting_rooms,
        only,
        tubes,
        ..TreeOptions::default()
    })
}

/// GET /api/v1/spatial/nearby/tree — 同 `nearby` 的一次查询折成房间层级树（spec §4.13.5；plant3d-web ADR 0068）：
/// `include_intersecting_rooms=1` 时补充与范围相交的房间，无需命中构件。
/// `rooms=` 可选，省略时自动归房。命中不分页、按 refno 去重，折成 房间 → 专业 → 最小交付单元类型 → 单元 → 构件；`sort` / `page` /
/// `per_page` 收下不生效。后半程（过滤 + 派生专业 / 单元根 + 折树）与 `nearby` 一样在阻塞线程上跑；`tubes=1` 时中间多一步
/// 按树里出现的 BRAN 单元读直段（spec §4.13.5「`tubes=1`」，2026-09-22），缺省关、关着时响应逐字节不变。
pub async fn spatial_nearby_tree(
    State(state): State<AppState>,
    Query(request): Query<SpatialTreeReq>,
) -> Result<Json<aios_database::spatial::tree_view::TreeResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let params =
        query::SpatialQueryParams::parse(&request.query).map_err(ApiError::bad_request)?;
    let options = tree_options(&request.leaves)?;
    let centerline = prepare_centerline(params.source_mode, branch_of(&params)).await?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let response = query::nearby_tree(
        &params,
        centerline.as_ref(),
        service,
        aios_database::model_domain::generation_root::configured_delivery_unit_types(),
        options,
    )
    .await?;
    Ok(Json(response))
}

/// GET /api/v1/spatial/rooms/{refno}/tree — 一间在册房间的房间层级树（spec §4.13.6；plant3d-web ADR 0068，给模型树
/// ROOM 标签页浏览一间房）：以房间自身的包围盒为范围（`radius` 是外扩量、缺省 0）、`rooms=` 它自己、不算它自己的面板；
/// 响应同 `nearby/tree`，`rooms[]` 恒一条。房间从没生成过面板模型（投影与树里都没有盒）→ 404，不在册 → 400。
/// `route_members=1` adds a page-local `{revision, complete, ordered, by_branch}` supplement.
/// Keys and values are `a_b` reference numbers, not additional room members. Join pages only
/// when both the room tree and the frozen source revision agree.
pub async fn spatial_room_tree(
    State(state): State<AppState>,
    Path(refno): Path<String>,
    Query(request): Query<SpatialTreeReq>,
) -> Result<Json<room_routes::RoomTreeReply>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let room = RefU64::from_str(refno.trim())
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| {
            ApiError::bad_request(format!("房间 refno 格式非法（应为 a_b）: {refno}"))
        })?;
    let params = aios_database::spatial::tree_view::room_tree_params(room, &request.query)
        .map_err(ApiError::bad_request)?;
    let options = tree_options(&request.leaves)?;
    let include_routes = aios_surface_clearance::parse_flag(
        "route_members",
        request.leaves.route_members.as_deref(),
        false,
    )
    .map_err(ApiError::bad_request)?;
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let overlay = crate::room_assignments::overlay(&state).await?;
    let response = query::nearby_tree_with_assignments(
        &params,
        None,
        service.clone(),
        aios_database::model_domain::generation_root::configured_delivery_unit_types(),
        options,
        &overlay.targets,
    )
    .await?;
    let (mut tree, route_members) = if include_routes {
        tokio::task::spawn_blocking(move || {
            let routes = room_routes::supplement(&response, &service);
            (response, Some(routes))
        })
        .await
        .map_err(|err| ApiError::from_domain(anyhow::anyhow!(err)))?
    } else {
        (response, None)
    };
    overlay.finish_tree(&mut tree).await?;
    Ok(Json(room_routes::RoomTreeReply {
        tree,
        route_members,
    }))
}

/// `GET /api/v1/spatial/nearest-clearance` 的 query 串：身份三格 + 净距参数原文。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialClearanceReq {
    pub source_insulation_mm: Option<String>,
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub query: clearance::RawClearanceQuery,
}

/// GET /api/v1/spatial/nearest-clearance — 沿 BRAN 中心线（或按源包围盒）找每组最近的目标，
/// 每条候选带可直接画尺寸的两个端点（计划 §3.2）。与 `/nearby` 同一条只读流水线。
pub async fn spatial_nearest_clearance(
    State(state): State<AppState>,
    Query(request): Query<SpatialClearanceReq>,
) -> Result<Json<clearance::ClearanceResponse>, SpatialApiError> {
    resolve_identity(&state, &request.identity)?;
    let params =
        clearance::ClearanceParams::parse(&request.query).map_err(ApiError::bad_request)?;
    let prepared = prepare_centerline_versioned(params.source_mode, Some(params.source)).await?;
    let (centerline, model_version) = match prepared {
        Some((centerline, version)) => (Some(centerline), Some(version)),
        None => (None, None),
    };
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let insulation = request
        .source_insulation_mm
        .as_deref()
        .map(|text| {
            surface_clearance::parse_f32("source_insulation_mm", text)
                .map_err(ApiError::bad_request)
        })
        .transpose()?;
    let mut centerline = centerline;
    if let Some(mm) = insulation {
        if !(0.0..=1000.0).contains(&mm) || !params.surface || centerline.is_none() {
            return Err(
                ApiError::bad_request("保温外扩仅适用于管外表面查询，厚度为 0 至 1000 mm").into(),
            );
        }
        if let Some(line) = centerline.as_mut() {
            line.segments.retain(|s| s.refno.contains('~'));
            if line.segments.is_empty()
                || line
                    .segments
                    .iter()
                    .any(|s| s.outside_diameter_mm.is_none())
            {
                return Err(ApiError::precondition("需要具有外径的直管段才能外扩搜索").into());
            }
            for seg in &mut line.segments {
                seg.outside_diameter_mm = seg.outside_diameter_mm.map(|d| d + 2.0 * mm);
            }
            line.outside_diameter_mm = line.segments[0].outside_diameter_mm;
        }
    }
    let mut response = clearance::nearest_clearance(
        &params,
        centerline.as_ref(),
        model_version,
        service.as_ref(),
    )
    .await?;
    if let Some(mm) = insulation {
        response.geometry_inputs.insulation_mm = Some(mm);
        response.geometry_inputs.outside_diameter_mm = response
            .geometry_inputs
            .outside_diameter_mm
            .map(|v| v - 2.0 * mm);
        response.source.outside_diameter_mm = response.geometry_inputs.outside_diameter_mm;
        response
            .warnings
            .push("manual_insulation: 按手填保温厚度外扩，仅为直管到目标包围盒的试算".to_string());
    }
    Ok(Json(response))
}

/// `GET /api/v1/spatial/surface-clearance` 的 query 串：身份三格 + 参数原文。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialSurfaceClearanceReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub query: surface_clearance::RawSurfaceClearanceQuery,
}

/// GET /api/v1/spatial/surface-clearance — 一对构件（典型是选中构件 × 选中的墙）用两侧真实三角
/// 网格算外表面最近距离与两侧最近点，命中墙主面时附一条沿法向的垂距射线（plant3d-web
/// 只读：网格来自磁盘 `.mesh` + `inst_relate` / `tubi_relate` 行，不碰 `GLOBAL_AABB_TREE`。
pub async fn spatial_surface_clearance(
    State(state): State<AppState>,
    Query(request): Query<SpatialSurfaceClearanceReq>,
) -> Result<Json<surface_clearance::SurfaceClearanceResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let params = surface_clearance::SurfaceClearanceParams::parse(&request.query)
        .map_err(ApiError::bad_request)?;
    // TYPE 从属性面读；读不出（零解析库 / 元素不在本 MDB）就给空串，模块里用叶子行的 `generic` 兜底。
    let nouns = match state.direct_tree.get().await {
        Ok(service) => (
            service.noun_of(params.source).unwrap_or_default(),
            service.noun_of(params.target).unwrap_or_default(),
        ),
        Err(_) => (String::new(), String::new()),
    };
    let meshes_dir = aios_database::options::meshes_dir();
    let response = surface_clearance::run(&aios_core::SUL_DB, meshes_dir, &params, nouns)
        .await
        .map_err(surface_clearance_api_error)?;
    Ok(Json(response))
}

/// `surface-clearance` / `point-to-surface` 共用的错误映射。
pub(crate) fn surface_clearance_api_error(error: surface_clearance::SurfaceClearanceError) -> ApiError {
    match error {
        surface_clearance::SurfaceClearanceError::NoModelMesh { refno, detail } => {
            ApiError::not_found(format!("{refno} 没有可用的模型网格: {detail}"))
                .with_detail(serde_json::json!({ "reason": "no_model_mesh", "refno": refno }))
        }
        surface_clearance::SurfaceClearanceError::TargetNotWall { refno, noun } => {
            ApiError::precondition(format!(
                "target_kind=wall 要求目标是墙族（{}），{refno} 是 {}",
                surface_clearance::WALL_NOUNS.join(" / "),
                if noun.is_empty() {
                    "未知类型"
                } else {
                    noun.as_str()
                }
            ))
            .with_detail(serde_json::json!({
                "reason": "target_not_wall", "refno": refno, "noun": noun,
                "wall_nouns": surface_clearance::WALL_NOUNS,
            }))
        }
        surface_clearance::SurfaceClearanceError::SharedLeavesOnly {
            source,
            target,
            trimmed_side,
        } => ApiError::precondition(format!(
            "{source} 与 {target} 在模型面上是同一批叶子（{} 侧剔除与另一侧重合的叶子后为空），没有可比的第二个表面",
            trimmed_side.as_str()
        ))
        .with_detail(serde_json::json!({
            "reason": "shared_leaves_only", "source": source, "target": target,
            "trimmed_side": trimmed_side.as_str(),
        })),
        surface_clearance::SurfaceClearanceError::Other(error) => ApiError::from_domain(error),
    }
}

/// `GET /api/v1/spatial/point-to-surface` 的 query 串：身份三格 + 参数原文。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialPointToSurfaceReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub query: surface_clearance::RawPointToSurfaceQuery,
}

/// GET /api/v1/spatial/point-to-surface — 一个世界点（mm）到构件真实三角网格外表面的最近点与法向
/// （plant3d-web #61）。网格与 `surface-clearance` 同源同缓存，目标不限墙族；错误映射相同。
pub async fn spatial_point_to_surface(
    State(state): State<AppState>,
    Query(request): Query<SpatialPointToSurfaceReq>,
) -> Result<Json<surface_clearance::PointToSurfaceResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let params = surface_clearance::PointToSurfaceParams::parse(&request.query)
        .map_err(ApiError::bad_request)?;
    let noun = match state.direct_tree.get().await {
        Ok(service) => service.noun_of(params.target).unwrap_or_default(),
        Err(_) => String::new(),
    };
    let response = surface_clearance::run_point_to_surface(
        &aios_core::SUL_DB,
        aios_database::options::meshes_dir(),
        &params,
        noun,
    )
    .await
    .map_err(surface_clearance_api_error)?;
    Ok(Json(response))
}

/// `GET /api/v1/spatial/pipe-clearance` 的 query 串：身份三格 + 参数原文。
#[derive(Debug, Default, Deserialize)]
pub struct SpatialPipeClearanceReq {
    pub include_insulation: Option<String>,
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub query: aios_database::spatial::pipe_clearance::RawPipeClearanceQuery,
}

/// GET /api/v1/spatial/pipe-clearance — 两条 BRAN 直管身之间的解析外表面净距（plant3d-web #61）：
/// 轴线与段外径都取 `branch_query`（与 `/centerline` 同源），不碰空间树与网格。错误映射同
/// `source_mode=bran_centerline`（不是 BRAN / 拼不出 422）。
pub async fn spatial_pipe_clearance(
    State(state): State<AppState>,
    Query(request): Query<SpatialPipeClearanceReq>,
) -> Result<Json<aios_database::spatial::pipe_clearance::PipeClearanceResponse>, SpatialApiError> {
    use aios_database::spatial::pipe_clearance::{self, PipeClearanceParams, PipeSide};

    resolve_identity(&state, &request.identity)?;
    let params = PipeClearanceParams::parse(&request.query).map_err(ApiError::bad_request)?;
    let (source, target) =
        tokio::try_join!(query_branch(params.source), query_branch(params.target))?;
    let version = |query: &aios_database::mbd::branch_query::BranchQueryWithDiameters| {
        clearance::ModelVersionJson {
            dbnum: query.source_version.dbnum,
            sesno: query.source_version.sesno,
        }
    };
    let mut warnings = Vec::new();
    let source_pipes = pipe_clearance::straight_pipes(
        &source.0.result,
        params.source_segment.as_deref(),
        &mut warnings,
    );
    let target_pipes = pipe_clearance::straight_pipes(
        &target.0.result,
        params.target_segment.as_deref(),
        &mut warnings,
    );
    let source_side = PipeSide {
        refno: params.source,
        pipes: &source_pipes,
        insulation_mm: params.source_insulation_mm,
        model_version: version(&source.0),
    };
    let target_side = PipeSide {
        refno: params.target,
        pipes: &target_pipes,
        insulation_mm: params.target_insulation_mm,
        model_version: version(&target.0),
    };
    if !surface_clearance::parse_flag(
        "include_insulation",
        request.include_insulation.as_deref(),
        false,
    )
    .map_err(ApiError::bad_request)?
    {
        return Ok(Json(pipe_clearance::assemble(
            source_side,
            target_side,
            warnings,
        )));
    }
    if params.source_insulation_mm.is_some() || params.target_insulation_mm.is_some() {
        return Err(ApiError::bad_request("自动解析与手填保温厚度不能同时使用").into());
    }
    let attrs = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let meta = attrs.metadata().map_err(ApiError::from_domain)?;
    check_read_version(&source.0.source_version, attrs.as_ref())?;
    check_read_version(&target.0.source_version, attrs.as_ref())?;
    let epoch = meta.epoch();
    let layers =
        |side: &PipeSide<'_>, data: &aios_database::mbd::branch_query::BranchQueryWithDiameters| {
            side.pipes
                .iter()
                .map(|p| {
                    aios_database::spatial::insulation::resolve(
                        attrs.as_ref(),
                        side.refno,
                        &p.refno,
                        data.diameters.get(&p.refno).and_then(|d| d.arrive_bore_mm),
                    )
                })
                .collect::<Vec<_>>()
        };
    let left = layers(&source_side, &source.0);
    let right = layers(&target_side, &target.0);
    if state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?
        .lineage_epoch()
        != epoch
    {
        return Err(ApiError::precondition("计算过程中保温数据已更新，请重试").into());
    }
    Ok(Json(
        pipe_clearance::assemble_insulated(source_side, &left, target_side, &right, warnings)
            .map_err(ApiError::precondition)?,
    ))
}

/// GET /api/v1/spatial/negative-nouns — 负实体 noun 清单（`TOTAL_NEG_NOUN_NAMES` 去重）。
pub async fn spatial_negative_nouns(
    State(state): State<AppState>,
    Query(identity): Query<ProjectReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &identity)?;
    Ok(Json(json!({ "nouns": query::negative_nouns() })))
}

#[cfg(test)]
mod insulation_readback {
    use super::*;

    #[tokio::test]
    #[ignore = "需要本地 AMS 目录和设计库"]
    async fn ams_layer_sessions_are_consistent() {
        let tree = aios_database::model_domain::direct_tree::DirectTreeService::open(
            "AvevaMarineSample",
            "/ALL",
        )
        .unwrap();
        let duct = RefU64::from_str("24381/100817").unwrap();
        assert!(
            matches!(query_branch(duct).await, Err(SpatialApiError::Api(e)) if e.status == StatusCode::UNPROCESSABLE_ENTITY)
        );
        for key in ["24381/146830", "24383/68047", "24381/145018"] {
            let id = RefU64::from_str(key).unwrap();
            let (input, _) = query_branch(id).await.unwrap();
            let version = &input.source_version;
            for db in &version.databases {
                let actual = tree
                    .tree_store()
                    .metadata(db.dbnum)
                    .map(|m| (m.source.sesno, m.db_type));
                assert_eq!(
                    actual.ok(),
                    Some((db.sesno, db.db_type.clone())),
                    "{} dependency {}",
                    key,
                    db.dbnum
                );
            }
            check_read_version(version, &tree).unwrap();
            let mut stale = version.clone();
            let catalogue = stale
                .databases
                .iter_mut()
                .find(|d| d.db_type == "CATA")
                .expect("目录库");
            catalogue.sesno += 1;
            assert!(check_read_version(&stale, &tree).is_err());
            let mut checked = 0;
            for m in input
                .result
                .members
                .iter()
                .filter(|m| m.refno.contains('~'))
            {
                let layer = aios_database::spatial::insulation::resolve(
                    &tree,
                    id,
                    &m.refno,
                    input.diameters.get(&m.refno).and_then(|d| d.arrive_bore_mm),
                );
                if layer.kind == "unknown" {
                    assert_eq!(layer.thickness_mm, None);
                }
                checked += 1;
            }
            println!(
                "AMS read {key} version={}@{} segments={checked}",
                version.dbnum, version.sesno
            );
            assert!(checked > 0);
        }
    }
}
