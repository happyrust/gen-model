use super::{ProjectReq, resolve_identity};
use crate::{ApiError, AppState};
use aios_database::spatial::support::{self, Operation, Params, RawSupportQuery, ResultSet};
use axum::{
    Json,
    extract::{Query, State},
};
use e3d_io::db_element::DbSet;
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Default, Deserialize)]
pub struct SupportRequest {
    #[serde(flatten)]
    identity: ProjectReq,
    #[serde(flatten)]
    query: RawSupportQuery,
}
fn api_error(error: support::Error) -> ApiError {
    match error {
        support::Error::NotFound(s) => ApiError::not_found(s),
        support::Error::Invalid(s) => ApiError::precondition(s),
        support::Error::Changed(s) => {
            ApiError::conflict(s).with_detail(serde_json::json!({"reason":"source_changed"}))
        }
        support::Error::Internal(e) => ApiError::from_domain(e),
    }
}
async fn run<T: Send + 'static>(
    state: AppState,
    req: SupportRequest,
    op: Operation,
    compute: fn(&Arc<DbSet>, &Params) -> ResultSet<T>,
) -> Result<Json<support::Response<T>>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let params = req.query.parse(op).map_err(ApiError::bad_request)?;
    let service = crate::mbd::service().await?;
    tokio::task::spawn_blocking(move || {
        let set = service.build_set(params.dbnum(), None).map_err(ApiError::from_domain)?;
        compute(&set, &params).map(Json).map_err(api_error)
    })
    .await
    .map_err(|e| ApiError::from_domain(anyhow::anyhow!("支架查询线程失败 {e}")))?
}
pub async fn spatial_support_position(
    State(state): State<AppState>,
    Query(req): Query<SupportRequest>,
) -> Result<Json<support::Response<support::Location>>, ApiError> {
    run(state, req, Operation::Position, support::get_supp_position).await
}
pub async fn spatial_support_panel(
    State(state): State<AppState>,
    Query(req): Query<SupportRequest>,
) -> Result<Json<support::Response<support::Panel>>, ApiError> {
    run(state, req, Operation::Panel, support::get_supp_panel).await
}
pub async fn spatial_support_panel_offset(
    State(state): State<AppState>,
    Query(req): Query<SupportRequest>,
) -> Result<Json<support::Response<support::Offset>>, ApiError> {
    run(state, req, Operation::Offset, support::get_position_with_panel).await
}
pub async fn spatial_pcla_component(
    State(state): State<AppState>,
    Query(req): Query<SupportRequest>,
) -> Result<Json<support::Response<support::ClampedComponent>>, ApiError> {
    run(state, req, Operation::Clamp, support::get_bran_in_pcla).await
}
pub async fn spatial_support_span(
    State(state): State<AppState>,
    Query(req): Query<SupportRequest>,
) -> Result<Json<support::Response<support::Span>>, ApiError> {
    run(state, req, Operation::Span, support::get_supp_span).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_parses_identity_and_support_fields() {
        let req = Query::<SupportRequest>::try_from_uri(
            &"/?refno=24383%2F90540&project=AMS&mdb=ALL&suppo_type=S2&radius=1200&target_nouns=BOX%2CCYLI"
                .parse()
                .unwrap(),
        )
        .unwrap()
        .0;
        assert_eq!(req.identity.project.as_deref(), Some("AMS"));
        assert_eq!(req.identity.mdb.as_deref(), Some("ALL"));
        let p = req.query.parse(Operation::Position).unwrap();
        assert_eq!(p.dbnum(), 7999);
        assert_eq!(p.radius, 1200.);
        assert_eq!(p.target_nouns, ["BOX", "CYLI"]);
    }

    #[test]
    fn support_http_errors_are_distinct() {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        for (error, expected) in [
            (support::Error::NotFound("missing".into()), StatusCode::NOT_FOUND),
            (
                support::Error::Invalid("invalid".into()),
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            (support::Error::Changed("changed".into()), StatusCode::CONFLICT),
        ] {
            assert_eq!(api_error(error).into_response().status(), expected);
        }
    }
}
