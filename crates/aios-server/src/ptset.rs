//! `POST /api/v1/element/ptset` —— 构件的目录 P 点集（E3D 的 `PTSET`），给 plant3d-web 的
//! 测量捕捉（P-Point 吸附 / 点→线垂距的轴线）用。
//!
//! 之前浏览器端的 P-Point 只有两条来源：legacy 模型包里的 `ptsets.parquet`，或旧后端
//! `:3100` 的 `/api/pdms/ptset/{refno}`（SurrealDB `inst_relate.out.ptset`）。gen-model-v1
//! 的读透形态两样都没有——投影里只存网格与世界矩阵，`ptset` 从未落库。这条端点不走库：
//! 与 `/api/v1/element/attributes` 同一口径直读 dabacon 文件，用 e3d-model 的目录链
//! `SPRE → SCOM → PTRE → PTSE`（[`e3d_model::catalogue_point_set`]）把整个点集解出来，
//! 数字与隐式管身两端所用的 P 点是同一份求值环境算出来的。
//!
//! 响应形状（mm，局部系 + 列主序世界矩阵，前端 `ptsetTransform.ts` 原样吃）：
//!
//! ```json
//! {
//!   "source": "e3d-model",
//!   "refno": "24381/145031", "dbnum": 7997, "noun": "ELBO", "name": "/…",
//!   "catalogue": { "component": "24380/1234", "point_set": "24380/1235" },
//!   "world_transform": [16 个数], "unit": "mm",
//!   "points": [{ "number": 1, "noun": "PTAX", "pt": [x,y,z], "dir": [x,y,z], "bore": 100.0 }],
//!   "unresolved": [{ "number": 3, "reason": "P3（PTCA）方向解不出" }],
//!   "members": [ …同形，每个直属成员一条… ],   // 仅 include_members=true
//!   "source_version": { "dbnum": 7997, "sesno": 812, "databases": [ … ] },
//!   "tubi_endpoints": { … }                  // 仅 include_tubi_endpoints=true
//! }
//! ```
//!
//! `source_version`（#62）：本次读所钉的会话与读过的全部库，与 MBD v2 `meta.source_version` 同一口径
//! （[`aios_database::mbd::host::source_version`]）。前端拿 `dbnum:sesno` 当缓存失效键：会话一变，旧坐标不再复用。
//!
//! `tubi_endpoints`（#62）：隐式管身 `TUBI` 的到达 / 离开端点，直接取 [`aios_database::mbd::branch_query_with_diameters`]
//! 合成的成员——与 `/spatial/centerline`、MBD 管道同源。`point_id = TUBI:<管身 refno>:ARRIVE|LEAVE`，管身 refno
//! 是两端站名 `A~B`，跨会话只要拓扑不变就不变。请求的是 BRAN → 全部管身；是 BRAN 的直属成员 → 与它相接的管身。
//! 坐标 / 方向缺失或非有限的端点不填零，进 `unresolved` 说明。
//!
//! 状态语义：
//! - `200`：构件存在。没有 `SPRE` 链 / 目录件没有 `PTRE` 时 `catalogue` 为 `null`、`points` 为空
//!   ——那是「这个构件没有 P 点」（E3D 也不画），不是错。
//! - `400 bad_request`：refno 写法不对（接受 `a/b`、`a_b`、带 `=` 前缀）。
//! - `404 not_found`：refno 在所钉会话里不存在。
//! - `500 internal`：读库出错。
//!
//! 数据时点与 `/api/mbd/v2/pipe` 相同：目标库按 ADR-054 取**文件最新会话**（每次请求新开
//! `DbSet`），`E3dModelService` 进程内只建一次。

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use e3d_io::db_element::{DbElement, DbElementError, DbSet};
use e3d_io::refno::RefNo;
use serde::{Deserialize, Serialize};

use super::handlers::{ProjectReq, resolve_identity};
use super::{ApiError, AppState};
use aios_database::fast_model::e3d_model_service::parse_refno;
use aios_database::mbd::wire_refno;

#[derive(Debug, Deserialize)]
pub struct ElementPtsetReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub refno: String,
    /// 一并解直属成员的 P 点集。BRAN / EQUI 这类容器自身没有 `SPRE`，测量悬停在容器上时
    /// 要显示的是成员的 P 点（E3D 元素级捕捉的等价口径），前端用这一发代替逐成员请求。
    #[serde(default)]
    pub include_members: bool,
    /// 一并给隐式管身（`TUBI`）的到达 / 离开端点（BRAN 或 BRAN 直属成员才有）。
    #[serde(default)]
    pub include_tubi_endpoints: bool,
}

/// 一个 P 点，构件**局部系**，mm；`dir` 已归一化。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PtsetPointDto {
    pub number: u32,
    /// `PTAX` / `PTCA` / `PTMI`
    pub noun: String,
    pub pt: [f64; 3],
    pub dir: [f64; 3],
    /// `PBOR`，求不出为 null
    pub bore: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct UnresolvedPointDto {
    pub number: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct CatalogueRefsDto {
    /// 目录件（SCOM / SFIT），`a/b`
    pub component: String,
    /// `PTSE`，目录件没有 `PTRE` 时为 null
    pub point_set: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ElementPtsetDto {
    /// `a/b`
    pub refno: String,
    pub dbnum: u32,
    pub noun: String,
    pub name: Option<String>,
    pub catalogue: Option<CatalogueRefsDto>,
    /// 局部 → 世界，列主序 16 个数（THREE `Matrix4.fromArray` 布局，平移在 12–14），mm。
    pub world_transform: [f64; 16],
    pub unit: &'static str,
    /// `PTSE` 成员原序
    pub points: Vec<PtsetPointDto>,
    pub unresolved: Vec<UnresolvedPointDto>,
}

/// 管身端点的哪一头：`arrive` = 管身起点（上游构件的离开口），`leave` = 管身终点（下游构件的到达口）。
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TubiEnd {
    Arrive,
    Leave,
}

impl TubiEnd {
    fn key(self) -> &'static str {
        match self {
            Self::Arrive => "ARRIVE",
            Self::Leave => "LEAVE",
        }
    }
}

/// 一个管身端点，**世界系** mm（管身不是 E3D 元素，没有局部系）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TubiEndpointDto {
    /// `TUBI:<instance_refno>:ARRIVE|LEAVE`，跨会话稳定（拓扑不变时）。
    pub point_id: String,
    pub end: TubiEnd,
    /// 管身 refno `A~B`（两端站名，`branch_query` 原样）。
    pub instance_refno: String,
    /// 所属 BRAN，`a_b`。
    pub owner_refno: String,
    /// 管身在 BRAN 成员序里的位置。
    pub order: u32,
    pub position: [f64; 3],
    /// 朝外的单位方向：`arrive` 指向上游，`leave` 指向下游（与 E3D `adir` / `ldir` 同口径）。
    pub direction: [f64; 3],
    pub outside_diameter_mm: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TubiUnresolvedDto {
    pub instance_refno: String,
    pub end: TubiEnd,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TubiEndpointsDto {
    /// 管身所属 BRAN，`a_b`；请求的构件不在 BRAN 下时为 null。
    pub branch_refno: Option<String>,
    pub endpoints: Vec<TubiEndpointDto>,
    pub unresolved: Vec<TubiUnresolvedDto>,
    /// `endpoints` 为空时的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ElementPtsetResponse {
    pub source: &'static str,
    #[serde(flatten)]
    pub element: ElementPtsetDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<ElementPtsetDto>>,
    /// 本次读所钉的会话（前端缓存版本令牌）。
    pub source_version: Option<plant_mbd::MbdV2SourceVersion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tubi_endpoints: Option<TubiEndpointsDto>,
}

/// POST /api/v1/element/ptset
pub async fn element_ptset(
    State(state): State<AppState>,
    Json(req): Json<ElementPtsetReq>,
) -> Result<Json<ElementPtsetResponse>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let parsed = parse_refno(&req.refno).map_err(|error| {
        ApiError::bad_request(format!("refno `{}` 无法解析：{error:#}", req.refno))
    })?;
    let service = super::mbd::service().await?;
    let set = service
        .build_set(parsed.dbno(), None)
        .map_err(ApiError::from_domain)?;
    let options = PtsetOptions {
        include_members: req.include_members,
        include_tubi_endpoints: req.include_tubi_endpoints,
    };
    tokio::task::spawn_blocking(move || respond(&set, parsed, options))
        .await
        .map_err(|join| ApiError::from_domain(anyhow::anyhow!("ptset task aborted: {join}")))?
        .map(Json)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PtsetOptions {
    pub include_members: bool,
    pub include_tubi_endpoints: bool,
}

/// 与 `AppState` / MDB 视图无关的主体：给定一个 `DbSet` 就能答。
pub fn respond(
    set: &Arc<DbSet>,
    refno: RefNo,
    options: PtsetOptions,
) -> Result<ElementPtsetResponse, ApiError> {
    let element = set.element(refno);
    // 库没注册进这个 DbSet（refno 的 db 不在项目 / MDB 里）与索引里没有它，对调用方都是「没有这个构件」
    // ——与 `plines::respond` 同一口径；e3d-io 的 `exists()` 对未注册库 fail loud，不能直接 `?` 成 500。
    let exists = match element.exists() {
        Ok(exists) => exists,
        Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => false,
        Err(error) => return Err(db_error(error)),
    };
    if !exists {
        return Err(ApiError::not_found(format!(
            "refno {} 在所钉会话里不存在",
            wire_refno(refno)
        )));
    }
    let dto = element_dto(&element).map_err(db_error)?;
    let members = if options.include_members {
        let mut out = Vec::new();
        for member in element.members().map_err(db_error)? {
            out.push(element_dto(&member).map_err(db_error)?);
        }
        Some(out)
    } else {
        None
    };
    let tubi_endpoints = if options.include_tubi_endpoints {
        Some(tubi_endpoints_for(set, &element)?)
    } else {
        None
    };
    // 最后取：读过的全部库（含目录库、BRAN 成员链）都已打开，任一在读取期间变了就整次重读。
    let source_version =
        aios_database::mbd::host::source_version(set, refno.dbno()).map_err(source_version_error)?;
    Ok(ElementPtsetResponse {
        source: "e3d-model",
        element: dto,
        members,
        source_version: Some(source_version),
        tubi_endpoints,
    })
}

pub(crate) fn source_version_error(error: aios_database::mbd::host::HostError) -> ApiError {
    match error {
        aios_database::mbd::host::HostError::Db(error) => db_error(error),
        error @ aios_database::mbd::host::HostError::SourceChanged { .. } => {
            ApiError::precondition(error.to_string())
        }
        error => ApiError::from_domain(anyhow::anyhow!("{error}")),
    }
}

/// 请求的构件是 BRAN → 它的全部管身；是 BRAN 的直属成员 → 与它相接的管身；其余 → 空表 + 原因。
fn tubi_endpoints_for(set: &Arc<DbSet>, element: &DbElement) -> Result<TubiEndpointsDto, ApiError> {
    let noun = element.element_type().map_err(db_error)?;
    let (branch, focus) = if noun == "BRAN" {
        (element.clone(), None)
    } else {
        match element.owner().map_err(db_error)? {
            Some(owner) if owner.element_type().map_err(db_error)? == "BRAN" => {
                (owner, Some(wire_refno(element.refno())))
            }
            _ => {
                return Ok(TubiEndpointsDto {
                    branch_refno: None,
                    endpoints: Vec::new(),
                    unresolved: Vec::new(),
                    reason: Some(format!(
                        "{noun} 不是 BRAN，也不是 BRAN 的直属成员，没有管身端点"
                    )),
                });
            }
        }
    };
    let branch_refno = wire_refno(branch.refno());
    match aios_database::mbd::branch_query_with_diameters(set, branch.refno()) {
        Ok(query) => Ok(tubi_endpoints(&query.result, focus.as_deref())),
        Err(aios_database::mbd::BranchQueryError::Db(error)) => Err(db_error(error)),
        Err(error) => Ok(TubiEndpointsDto {
            branch_refno: Some(branch_refno),
            endpoints: Vec::new(),
            unresolved: Vec::new(),
            reason: Some(error.to_string()),
        }),
    }
}

/// 从 `branch_query` 的成员表取隐式管身（refno 含 `~`）的两端（纯函数）。`focus` = 只要与这个构件相接的管身。
pub fn tubi_endpoints(
    result: &plant_mbd::BranchQueryResult,
    focus: Option<&str>,
) -> TubiEndpointsDto {
    let mut endpoints = Vec::new();
    let mut unresolved = Vec::new();
    for member in &result.members {
        let Some((from, to)) = member.refno.split_once('~') else {
            continue;
        };
        if focus.is_some_and(|focus| focus != from && focus != to) {
            continue;
        }
        let od = member
            .outside_diameter
            .filter(|od| od.is_finite() && *od > 0.0);
        for (end, position, axis) in [
            (TubiEnd::Arrive, member.start, member.arrive_axis),
            (TubiEnd::Leave, member.end, member.leave_axis),
        ] {
            match endpoint_geometry(position, axis) {
                Ok((position, direction)) => endpoints.push(TubiEndpointDto {
                    point_id: format!("TUBI:{}:{}", member.refno, end.key()),
                    end,
                    instance_refno: member.refno.clone(),
                    owner_refno: member.owner_refno.clone(),
                    order: member.order,
                    position,
                    direction,
                    outside_diameter_mm: od,
                }),
                Err(reason) => unresolved.push(TubiUnresolvedDto {
                    instance_refno: member.refno.clone(),
                    end,
                    reason: reason.to_string(),
                }),
            }
        }
    }
    let reason = endpoints.is_empty().then(|| match focus {
        Some(focus) => format!("没有与 {focus} 相接的隐式管身"),
        None => "这条 BRAN 没有隐式管身".to_string(),
    });
    TubiEndpointsDto {
        branch_refno: Some(result.branch_refno.clone()),
        endpoints,
        unresolved,
        reason,
    }
}

fn endpoint_geometry(
    position: [f64; 3],
    axis: Option<[f64; 3]>,
) -> Result<([f64; 3], [f64; 3]), &'static str> {
    if !position.iter().all(|value| value.is_finite()) {
        return Err("端点坐标不是有限数");
    }
    let axis = axis.ok_or("端点方向缺失")?;
    let axis = glam::DVec3::from_array(axis);
    let length = axis.length();
    if !length.is_finite() || length <= 1e-9 {
        return Err("端点方向退化或不是有限数");
    }
    Ok((position, (axis / length).to_array()))
}

fn element_dto(element: &DbElement) -> Result<ElementPtsetDto, DbElementError> {
    let refno = element.refno();
    let set = e3d_model::catalogue_point_set(element)?;
    let world = e3d_model::transform::world_matrix(element)?;
    Ok(ElementPtsetDto {
        refno: pdms_refno(refno),
        dbnum: refno.dbno(),
        noun: element.element_type()?,
        name: element.stored_name()?,
        catalogue: set.component.map(|component| CatalogueRefsDto {
            component: pdms_refno(component),
            point_set: set.point_set.map(pdms_refno),
        }),
        world_transform: world.to_cols_array(),
        unit: "mm",
        points: set
            .points
            .iter()
            .map(|point| PtsetPointDto {
                number: point.number,
                noun: point.noun.clone(),
                pt: point.pos.to_array(),
                dir: point.dir.to_array(),
                bore: point.bore,
            })
            .collect(),
        unresolved: set
            .unresolved
            .iter()
            .map(|point| UnresolvedPointDto {
                number: point.number,
                reason: point.reason.clone(),
            })
            .collect(),
    })
}

/// `a/b`，与 `tree/*`、`model/records` 的 `generation_root` 同一写法。
fn pdms_refno(refno: RefNo) -> String {
    format!("{}/{}", refno.word0, refno.word1 as i32)
}

fn db_error(error: DbElementError) -> ApiError {
    ApiError::from_domain(error.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空库上的 refno 是 404，不是 500：前端据此负缓存。
    #[test]
    fn a_missing_refno_is_not_found() {
        let set = Arc::new(DbSet::new(Arc::new(e3d_attlib::AttlibData::default())));
        let error = respond(&set, RefNo::new(1, 1), PtsetOptions::default()).unwrap_err();
        assert_eq!(error.code, "not_found", "{}", error.message);
    }

    /// 请求体：`include_members` 缺省为 false，身份三元组可省。
    #[test]
    fn request_defaults() {
        let req: ElementPtsetReq = serde_json::from_str(r#"{"refno":"24381/145031"}"#).unwrap();
        assert_eq!(req.refno, "24381/145031");
        assert!(!req.include_members);
        assert!(!req.include_tubi_endpoints);
        let req: ElementPtsetReq = serde_json::from_str(
            r#"{"refno":"24381_145031","include_members":true,"include_tubi_endpoints":true}"#,
        )
        .unwrap();
        assert!(req.include_members);
        assert!(req.include_tubi_endpoints);
    }

    /// 响应是「构件字段平铺 + 可选 members」，前端按 `points` / `members[].points` 取。
    #[test]
    fn response_flattens_the_element_and_omits_absent_members() {
        let response = ElementPtsetResponse {
            source: "e3d-model",
            element: ElementPtsetDto {
                refno: "24381/145031".into(),
                dbnum: 7997,
                noun: "ELBO".into(),
                name: None,
                catalogue: None,
                world_transform: glam::DMat4::IDENTITY.to_cols_array(),
                unit: "mm",
                points: vec![PtsetPointDto {
                    number: 1,
                    noun: "PTAX".into(),
                    pt: [0.0, 0.0, 0.0],
                    dir: [0.0, 0.0, 1.0],
                    bore: Some(100.0),
                }],
                unresolved: vec![],
            },
            members: None,
            source_version: Some(plant_mbd::MbdV2SourceVersion {
                dbnum: 7997,
                sesno: 812,
                databases: Vec::new(),
            }),
            tubi_endpoints: None,
        };
        let json = serde_json::to_value(&response).unwrap();
        assert_eq!(json["source"], "e3d-model");
        assert_eq!(json["refno"], "24381/145031");
        assert_eq!(json["points"][0]["number"], 1);
        assert_eq!(json["world_transform"].as_array().unwrap().len(), 16);
        assert!(json.get("members").is_none());
        assert_eq!(json["source_version"]["dbnum"], 7997);
        assert_eq!(json["source_version"]["sesno"], 812);
        assert!(json.get("tubi_endpoints").is_none());
    }

    fn member(refno: &str, order: u32, start: [f64; 3], end: [f64; 3]) -> plant_mbd::BranchMember {
        let axis = glam::DVec3::from_array(end) - glam::DVec3::from_array(start);
        plant_mbd::BranchMember {
            refno: refno.into(),
            owner_refno: "24381_145018".into(),
            start,
            end,
            noun: Some(if refno.contains('~') { "TUBI" } else { "ELBO" }.into()),
            arrive_axis: Some((-axis).to_array()),
            leave_axis: Some(axis.to_array()),
            order,
            outside_diameter: Some(114.3),
            ..Default::default()
        }
    }

    fn branch() -> plant_mbd::BranchQueryResult {
        plant_mbd::BranchQueryResult {
            branch_refno: "24381_145018".into(),
            members: vec![
                member("Head~24381_145019", 0, [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0]),
                member("24381_145019", 1, [1000.0, 0.0, 0.0], [1100.0, 100.0, 0.0]),
                member(
                    "24381_145019~24381_145020",
                    2,
                    [1100.0, 100.0, 0.0],
                    [1100.0, 900.0, 0.0],
                ),
            ],
            ..Default::default()
        }
    }

    /// 每段管身两头各一个端点：`point_id` 稳定、方向朝外归一化、坐标原样（世界 mm）。
    #[test]
    fn tubi_endpoints_come_from_the_branch_query_members() {
        let dto = tubi_endpoints(&branch(), None);
        assert_eq!(dto.branch_refno.as_deref(), Some("24381_145018"));
        assert!(dto.reason.is_none());
        assert!(dto.unresolved.is_empty());
        let ids: Vec<_> = dto.endpoints.iter().map(|e| e.point_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "TUBI:Head~24381_145019:ARRIVE",
                "TUBI:Head~24381_145019:LEAVE",
                "TUBI:24381_145019~24381_145020:ARRIVE",
                "TUBI:24381_145019~24381_145020:LEAVE",
            ]
        );
        let leave = &dto.endpoints[3];
        assert_eq!(leave.end, TubiEnd::Leave);
        assert_eq!(leave.position, [1100.0, 900.0, 0.0]);
        assert_eq!(leave.direction, [0.0, 1.0, 0.0]);
        assert_eq!(leave.owner_refno, "24381_145018");
        assert_eq!(leave.order, 2);
        assert_eq!(leave.outside_diameter_mm, Some(114.3));
        assert_eq!(dto.endpoints[2].direction, [0.0, -1.0, 0.0]);
        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["endpoints"][0]["end"], "arrive");
        assert!(json.get("reason").is_none());
    }

    /// 请求的是 BRAN 的一个成员：只给与它相接的管身（两侧都算）。
    #[test]
    fn tubi_endpoints_focus_on_tubes_touching_the_member() {
        let dto = tubi_endpoints(&branch(), Some("24381_145019"));
        assert_eq!(dto.endpoints.len(), 4);
        let dto = tubi_endpoints(&branch(), Some("24381_145020"));
        assert_eq!(dto.endpoints.len(), 2);
        let dto = tubi_endpoints(&branch(), Some("24381_999"));
        assert!(dto.endpoints.is_empty());
        assert!(dto.reason.unwrap().contains("24381_999"));
    }

    /// 非有限坐标 / 退化方向不填零，进 `unresolved`。
    #[test]
    fn broken_tube_ends_are_reported_not_zero_filled() {
        let mut result = branch();
        result.members[0].start = [f64::NAN, 0.0, 0.0];
        result.members[2].leave_axis = Some([0.0, 0.0, 0.0]);
        result.members[2].arrive_axis = None;
        let dto = tubi_endpoints(&result, None);
        assert_eq!(dto.endpoints.len(), 1);
        assert_eq!(dto.endpoints[0].point_id, "TUBI:Head~24381_145019:LEAVE");
        let reasons: Vec<_> = dto
            .unresolved
            .iter()
            .map(|u| (u.instance_refno.as_str(), u.end, u.reason.as_str()))
            .collect();
        assert_eq!(
            reasons,
            [
                ("Head~24381_145019", TubiEnd::Arrive, "端点坐标不是有限数"),
                ("24381_145019~24381_145020", TubiEnd::Arrive, "端点方向缺失"),
                (
                    "24381_145019~24381_145020",
                    TubiEnd::Leave,
                    "端点方向退化或不是有限数"
                ),
            ]
        );
    }
}
