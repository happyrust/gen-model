//! 跨多个目标的同一次人工操作先核完整范围，再按原有顺序分别执行。
use crate::{
    ApiError, AppState,
    handlers::{self, ProjectReq},
    site_access::check_batch,
};
use axum::{
    Json,
    body::to_bytes,
    extract::{Query, State},
    http::HeaderMap,
    response::IntoResponse,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Operation {
    Generate,
    Cleanup,
}

#[derive(Deserialize)]
pub struct Models {
    #[serde(flatten)]
    identity: ProjectReq,
    action: Operation,
    refnos: Vec<String>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    purge_meshes: bool,
}

fn validate(state: &AppState, identity: &ProjectReq) -> Result<(), ApiError> {
    state.identity.validate(
        identity.project.as_deref(),
        identity.mdb.as_deref(),
        identity.namespace.as_deref(),
    )
}
fn at(state: &AppState) -> ProjectReq {
    ProjectReq {
        project: Some(state.identity.project.clone()),
        mdb: Some(state.identity.mdb.clone()),
        namespace: Some(state.identity.namespace.clone()),
    }
}
fn entry(result: Result<Value, ApiError>) -> Value {
    match result {
        Ok(body) => json!({"ok":true,"body":body}),
        Err(e) => {
            json!({"ok":false,"status":e.status.as_u16(),"body":{"code":e.code,"message":e.message,"detail":e.detail}})
        }
    }
}
pub async fn models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(batch): Json<Models>,
) -> Result<Json<Value>, ApiError> {
    validate(&state, &batch.identity)?;
    let action = match batch.action {
        Operation::Generate => "generate",
        Operation::Cleanup => "cleanup",
    };
    let distinct = batch
        .refnos
        .iter()
        .map(|id| crate::site_access::parse_ref(id))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if distinct.len() != batch.refnos.len() {
        return Err(ApiError::bad_request("操作目标重复"));
    }
    check_batch(&state, &headers, action, batch.refnos.clone(), vec![]).await?;
    let mut items = Vec::with_capacity(batch.refnos.len());
    for refno in batch.refnos {
        let result = match batch.action {
            Operation::Generate => {
                handlers::model_generate(
                    State(state.clone()),
                    Json(handlers::EnsureModelReq {
                        identity: at(&state),
                        refno,
                        force: batch.force,
                    }),
                )
                .await
            }
            Operation::Cleanup => {
                handlers::model_delete_subtree(
                    State(state.clone()),
                    Query(handlers::DeleteModelSubtreeReq {
                        identity: at(&state),
                        confirm: Some(refno.clone()),
                        refno,
                        purge_meshes: batch.purge_meshes,
                    }),
                )
                .await
            }
        };
        items.push(entry(result.map(|v| v.0)));
    }
    Ok(Json(json!({"items":items})))
}

#[derive(Deserialize)]
pub struct Updates {
    #[serde(flatten)]
    identity: ProjectReq,
    lagging: Vec<u32>,
    needs_init: Vec<u32>,
}

pub async fn updates(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(batch): Json<Updates>,
) -> Result<Json<Value>, ApiError> {
    validate(&state, &batch.identity)?;
    let all: BTreeSet<_> = batch
        .lagging
        .iter()
        .chain(&batch.needs_init)
        .copied()
        .collect();
    if all.len() != batch.lagging.len() + batch.needs_init.len() {
        return Err(ApiError::bad_request("更新范围重复"));
    }
    check_batch(
        &state,
        &headers,
        "update",
        vec![],
        all.into_iter().collect(),
    )
    .await?;
    let mut items = Vec::new();
    for dbnums in [batch.lagging, batch.needs_init] {
        if dbnums.is_empty() {
            continue;
        }
        let result = handlers::update_execute(
            State(state.clone()),
            Some(Json(handlers::ExecuteReq {
                base: at(&state),
                dbnums: Some(dbnums),
                allow_degraded_rooms: false,
            })),
        )
        .await;
        match result {
            Ok(reply) => {
                let body = to_bytes(reply.into_response().into_body(), usize::MAX)
                    .await
                    .map_err(|e| ApiError::from_domain(e.into()))?;
                let value =
                    serde_json::from_slice(&body).map_err(|e| ApiError::from_domain(e.into()))?;
                items.push(entry(Ok(value)));
            }
            Err(error) => {
                items.push(entry(Err(error)));
                break;
            }
        }
    }
    Ok(Json(json!({"items":items})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_envelope_keeps_status_and_error_code() {
        let bad = entry(Err(ApiError::conflict("范围改变")));
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["status"], 409);
        assert_eq!(bad["body"]["code"], "conflict");
        let ok = entry(Ok(json!({"status":"deleted"})));
        assert_eq!(ok["body"]["status"], "deleted");
        assert!(
            serde_json::from_value::<Models>(json!({"action":"unsupported","refnos":["1/2"]}))
                .is_err()
        );
    }
}
