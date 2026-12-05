//! `/api/v1/dbnums/{dbnum}/tree-index*`：层级索引表 `tree_idx` 的对拍与手动对账（ADR-114）。
//!
//! - `GET  /dbnums/{dbnum}/tree-index[?root=<ref0>_<ref1>]`：只读对拍。索引里的行与按 `pe` 行算出来应有的行差在哪；
//!   带 `root` 时再把这个节点的子树用两种办法各取一遍（走索引、沿 `pe_owner` 走），报各自的个数、用时和差在哪。
//! - `POST /dbnums/{dbnum}/tree-index/reconcile`：现在就对一遍账，不等水位行下一次被写。幂等。
//!
//! 两条都不改 `pe` / `pe_owner`，也不改水位。

use std::collections::HashSet;
use std::time::Instant;

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};

use super::handlers::{ProjectReq, resolve_identity};
use super::{ApiError, AppState};
use aios_database::data_interface::tree_idx::{self, Reconciled};

#[derive(Debug, Default, Deserialize)]
pub struct TreeIndexCheckReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 可选：再对拍这个节点的子树，写成 `ref0_ref1` 或 `ref0/ref1`。
    #[serde(default)]
    pub root: Option<String>,
}

fn parse_refno(text: &str) -> Option<RefU64> {
    let (ref0, ref1) = text.trim().split_once(['_', '/'])?;
    Some(RefU64::from_two_nums(
        ref0.trim().parse().ok()?,
        ref1.trim().parse().ok()?,
    ))
}

fn ensure_ingest_face() -> Result<(), ApiError> {
    if aios_database::options::data_face().is_read_through() {
        return Err(ApiError::bad_request(
            "读透形态不建层级索引：库里的 pe 行只是缓存，不全",
        ));
    }
    Ok(())
}

fn sample(refnos: &HashSet<RefU64>, other: &HashSet<RefU64>) -> (usize, Vec<String>) {
    let mut only = refnos
        .difference(other)
        .map(|refno| refno.to_string())
        .collect::<Vec<_>>();
    only.sort();
    (only.len(), only.into_iter().take(5).collect())
}

/// 同一个节点的子树两种取法各取一遍：走索引、沿 `pe_owner` 按层走。
async fn compare_subtree(root: RefU64) -> anyhow::Result<Value> {
    let started = Instant::now();
    let by_index = tree_idx::subtree_on(&SUL_DB, root).await?;
    let index_ms = started.elapsed().as_millis() as u64;
    let started = Instant::now();
    // 对拍的另一边必须是纯沿边走的那一版：平常取子树的入口自己会先问索引，拿它来比等于索引比索引。
    let by_edges = aios_database::data_interface::helper::collect_pe_subtree_refnos_by_edges_from(
        &SUL_DB,
        &[RefnoEnum::from(root)],
    )
    .await?
    .into_iter()
    .map(|refno| refno.refno())
    .collect::<HashSet<_>>();
    let edges_ms = started.elapsed().as_millis() as u64;
    let Some(by_index) = by_index else {
        return Ok(json!({
            "root": root.to_string(),
            "index_usable": false,
            "by_edges": by_edges.len(),
            "edges_ms": edges_ms,
        }));
    };
    let by_index = by_index.into_iter().collect::<HashSet<_>>();
    let (only_index, only_index_sample) = sample(&by_index, &by_edges);
    let (only_edges, only_edges_sample) = sample(&by_edges, &by_index);
    Ok(json!({
        "root": root.to_string(),
        "index_usable": true,
        "by_index": by_index.len(),
        "by_edges": by_edges.len(),
        "index_ms": index_ms,
        "edges_ms": edges_ms,
        "only_index": only_index,
        "only_index_sample": only_index_sample,
        "only_edges": only_edges,
        "only_edges_sample": only_edges_sample,
    }))
}

/// GET /api/v1/dbnums/{dbnum}/tree-index — 层级索引的只读对拍（ADR-114）。
pub async fn dbnum_tree_index_check(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Query(req): Query<TreeIndexCheckReq>,
) -> Result<Json<Value>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    ensure_ingest_face()?;
    let parity = tree_idx::check_dbnum_on(&SUL_DB, dbnum)
        .await
        .map_err(ApiError::from_domain)?;
    let subtree = match req.root.as_deref() {
        None => Value::Null,
        Some(text) => {
            let root = parse_refno(text).ok_or_else(|| {
                ApiError::bad_request(format!("root 要写成 ref0_ref1，收到的是 {text}"))
            })?;
            compare_subtree(root).await.map_err(ApiError::from_domain)?
        }
    };
    Ok(Json(json!({
        "parity": parity,
        "subtree": subtree,
        "last_reconcile": tree_idx::last_reconciles()
            .into_iter()
            .find(|last| last.dbnum == dbnum),
    })))
}

/// POST /api/v1/dbnums/{dbnum}/tree-index/reconcile — 现在就把这个库的层级索引对一遍账（ADR-114）。
pub async fn dbnum_tree_index_reconcile(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Query(req): Query<ProjectReq>,
) -> Result<Json<Value>, ApiError> {
    resolve_identity(&state, &req)?;
    ensure_ingest_face()?;
    let outcome = tree_idx::reconcile_dbnum_on(&SUL_DB, dbnum)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(match outcome {
        Reconciled::Done(report) => json!({ "outcome": "done", "report": report }),
        Reconciled::Skipped(reason) => json!({ "outcome": "skipped", "reason": reason }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_is_written_as_two_numbers() {
        let expected = RefU64::from_two_nums(24381, 101405);
        assert_eq!(parse_refno("24381_101405"), Some(expected));
        assert_eq!(parse_refno(" 24381/101405 "), Some(expected));
        assert_eq!(parse_refno("24381"), None);
        assert_eq!(parse_refno("a_b"), None);
    }
}
