//! `GET /api/v1/node/model-status`（spec §4.5.3，ADR-099）：一个节点的模型状态与生成预检。
//!
//! 只读、不落库。判定、文件侧的计算与缓存都在 [`aios_database::fast_model::node_model_status`]，这里只做四件事：
//! 解 `refno`、拿到直连树、给「数据」一块备好房间初始化门与执行范围的取法（[`LiveProbes`]）、
//! 把那边的三种失败按码映到 HTTP。
//!
//! `POST /api/v1/node/data-ingest`（Spec 041，ADR-103）：人确认后带出节点所属库。同一套解析、取法与错误映射；
//! 只读检查走到 `would_enqueue` 才扫描入队（人工执行那份扫描的节点来源），其余结论原样回 200。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use e3d_io::refno::RefNo;
use serde::Deserialize;

use aios_database::data_interface::batch_scheduler::NodeOrigin;
use aios_database::data_interface::batch_worker::BatchFailurePeek;
use aios_database::data_interface::direct_tree::DirectTreeService;
use aios_database::data_interface::node_generate_ingest::{GateRefusal, Probes, QueueFact, ScopeFact};
use aios_database::data_interface::tidb_manager::AiosDBManager;
use aios_database::fast_model::node_model_status::{NodeDataIngest, NodeModelStatus, NodeStatusError};
use crate::handlers::{ProjectReq, resolve_identity};
use crate::{ApiError, AppState};

/// 生成预检的查询串，也是新接口的请求体：身份 + 一个节点。
#[derive(Debug, Deserialize)]
pub struct NodeModelStatusReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// `a/b` / `a_b`，任意节点。收成 `Option` 是为了缺参时回本服务的错误形状，而不是框架的纯文本。
    #[serde(default)]
    pub refno: Option<String>,
}

/// 计算那一侧的失败码 → HTTP 状态。码沿用版本表那一族（spec §4.15）。
pub(crate) fn status_error(error: NodeStatusError) -> ApiError {
    let status = match error.code {
        "REFNO_NOT_FOUND" => StatusCode::NOT_FOUND,
        "SOURCE_NOT_FOUND" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::coded(status, error.code, error.message)
}

fn invalid_refno(message: impl Into<String>) -> ApiError {
    ApiError::coded(StatusCode::BAD_REQUEST, "INVALID_REFNO", message)
}

/// 「数据」一块的生产取法。房间初始化门不放宽（`allow_degraded = false`），执行范围按请求的 MDB 解，
/// 再过扫描入队用的同一个谓词（监听 / 调试限定、别的项目）：预检说「可以排」的，扫描不会因为范围再把它划掉。
struct LiveProbes<'a> {
    mgr: &'a AiosDBManager,
    project: &'a str,
    mdb: &'a str,
}

impl Probes for LiveProbes<'_> {
    fn queue(&self, dbnum: u32) -> QueueFact {
        aios_database::data_interface::node_generate_ingest::live_queue_fact(dbnum)
    }

    fn failure(&self, dbnum: u32, file_latest_sesno: u32) -> Option<BatchFailurePeek> {
        aios_database::data_interface::node_generate_ingest::live_failure_fact(dbnum, file_latest_sesno)
    }

    fn room_gate(&self) -> Result<(), GateRefusal> {
        crate::handlers::check_room_init_gate(false)
            .map_err(|error| GateRefusal::room_init(error.code, error.message))
    }

    async fn scope(&self, db_type: &str, dbnum: u32) -> ScopeFact {
        match self.mgr.update_scope(Some(self.mdb)).await {
            Ok(scope) => match self.mgr.exclusion(&scope, self.project, db_type, dbnum) {
                None => ScopeFact::Admitted,
                Some(exclusion) => ScopeFact::OutOfScope(exclusion.detail),
            },
            Err(error) => ScopeFact::Unresolved(format!("{error:#}")),
        }
    }

    fn data_incremental(&self) -> bool {
        aios_database::options::data_incremental()
    }
}

/// 进程内复用（供 HTTP 与 Python 绑定同源调用）：按给定 `AiosDBManager` 组装生产取法后执行节点模型状态与预检。
pub async fn node_model_status_for_manager(
    mgr: &AiosDBManager,
    tree: Arc<DirectTreeService>,
    node: RefNo,
    project: &str,
    mdb: &str,
) -> Result<NodeModelStatus, NodeStatusError> {
    let probes = LiveProbes { mgr, project, mdb };
    aios_database::fast_model::node_model_status::node_model_status(tree, node, &probes).await
}

/// GET /api/v1/node/model-status?refno=a/b
pub async fn node_model_status(
    State(state): State<AppState>,
    Query(req): Query<NodeModelStatusReq>,
) -> Result<Json<NodeModelStatus>, ApiError> {
    let identity = resolve_identity(&state, &req.identity)?;
    let node = parse_node(req.refno.as_deref())?;
    let tree = direct_tree(&state).await?;
    node_model_status_for_manager(&state.mgr, tree, node, &identity.project, &identity.mdb)
        .await
        .map(Json)
        .map_err(status_error)
}

/// POST /api/v1/node/data-ingest，请求体 `{"refno": "a/b", "project"?, "mdb"?}`。开关关、本形态不入库、排不了都回 200，
/// 结论在 `data_ingest.libraries[0]` 里（`action` / `reason` / `message`）。
pub async fn node_data_ingest(
    State(state): State<AppState>,
    Json(req): Json<NodeModelStatusReq>,
) -> Result<Json<NodeDataIngest>, ApiError> {
    let identity = resolve_identity(&state, &req.identity)?;
    let node = parse_node(req.refno.as_deref())?;
    let origin = NodeOrigin {
        refno: format!("{}/{}", node.word0, node.word1),
        requested_at: chrono::Local::now().to_rfc3339(),
        prerequisites: Vec::new(),
    };
    let tree = direct_tree(&state).await?;
    let probes = LiveProbes {
        mgr: &state.mgr,
        project: &identity.project,
        mdb: &identity.mdb,
    };
    aios_database::fast_model::node_model_status::node_data_ingest(tree, node, &probes, |dbnum| {
        state
            .mgr
            .enqueue_node_generation_ingest(&identity.project, &identity.mdb, dbnum, origin)
    })
    .await
    .map(Json)
    .map_err(status_error)
}

fn parse_node(refno: Option<&str>) -> Result<RefNo, ApiError> {
    let raw = refno
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .ok_or_else(|| invalid_refno("缺少 refno（a/b 或 a_b）"))?;
    aios_database::fast_model::e3d_model_service::parse_refno(raw)
        .map_err(|error| invalid_refno(format!("{error:#}")))
}

async fn direct_tree(state: &AppState) -> Result<Arc<DirectTreeService>, ApiError> {
    state.direct_tree.get().await.map_err(|error| {
        ApiError::coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "SOURCE_NOT_FOUND",
            format!("{error:#}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(code: &'static str) -> NodeStatusError {
        NodeStatusError {
            code,
            message: "why".to_owned(),
        }
    }

    /// 三种失败各回各的状态，码原样带出去（spec §4.5.3 的错误表）。
    #[test]
    fn computation_errors_map_to_their_http_statuses() {
        for (code, status) in [
            ("REFNO_NOT_FOUND", StatusCode::NOT_FOUND),
            ("SOURCE_NOT_FOUND", StatusCode::SERVICE_UNAVAILABLE),
            ("internal", StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            let api = status_error(error(code));
            assert_eq!(api.status, status, "{code}");
            assert_eq!(api.code, code);
            assert_eq!(api.message, "why");
        }
        let api = invalid_refno("bad");
        assert_eq!(api.status, StatusCode::BAD_REQUEST);
        assert_eq!(api.code, "INVALID_REFNO");
    }

    /// 查询串里没有 `refno` 也解得出请求体：缺参由 handler 回 `INVALID_REFNO`，不落到框架的纯文本 400。
    #[test]
    fn a_missing_refno_still_deserializes() {
        let req: NodeModelStatusReq = serde_json::from_str("{}").expect("空查询");
        assert_eq!(req.refno, None);
        let req: NodeModelStatusReq =
            serde_json::from_str(r#"{"refno":"24381/535","project":"AMS"}"#).expect("带身份");
        assert_eq!(req.refno.as_deref(), Some("24381/535"));
    }

    /// 新接口与预检同一套记录号解析：缺、空都回 `INVALID_REFNO`。
    #[test]
    fn both_endpoints_parse_the_refno_the_same_way() {
        for raw in [None, Some(""), Some("  ")] {
            let error = parse_node(raw).expect_err("缺 refno");
            assert_eq!(error.status, StatusCode::BAD_REQUEST, "{raw:?}");
            assert_eq!(error.code, "INVALID_REFNO");
        }
        assert!(parse_node(Some(" 24381/535 ")).is_ok());
    }

    /// 新接口只挂在 POST 上、只挂一次。
    #[test]
    fn the_new_endpoint_is_routed_once_as_a_post() {
        let routes = include_str!("lib.rs");
        assert!(routes.contains(
            "\"/api/v1/node/data-ingest\",\n            post(node_model_status::node_data_ingest),"
        ));
        assert_eq!(routes.matches("\"/api/v1/node/data-ingest\"").count(), 1);
    }
}
