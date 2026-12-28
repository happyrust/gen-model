//! 每个已认证用户在一个工程范围内只有一份带修订号的个人收藏。
use crate::auth::{REVIEW_AUTH_CONFIG, TokenClaims, review_auth_middleware};
use axum::{
    Json, Router,
    extract::{Extension, Query},
    http::StatusCode,
    middleware,
    routing::get,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/api/review/clearance-favorites", get(read).post(save))
        .layer(middleware::from_fn_with_state(
            REVIEW_AUTH_CONFIG.clone(),
            review_auth_middleware,
        ))
}

#[derive(Deserialize)]
struct Scope {
    scope: String,
}
#[derive(Deserialize)]
struct Save {
    scope: String,
    revision: u64,
    payload: String,
}
#[derive(Serialize, Deserialize)]
struct Record {
    revision: u64,
    payload: String,
}
type Failure = (StatusCode, &'static str);
const DB: Failure = (StatusCode::SERVICE_UNAVAILABLE, "个人收藏服务不可用");
fn identity(claims: &TokenClaims, scope: &str) -> Result<String, Failure> {
    if !REVIEW_AUTH_CONFIG.enabled
        || claims.user_id.trim().is_empty()
        || claims.project_id.trim().is_empty()
    {
        return Err((StatusCode::FORBIDDEN, "收藏同步需要登录并启用身份验证"));
    }
    let keys: Vec<String> =
        serde_json::from_str(scope).map_err(|_| (StatusCode::BAD_REQUEST, "无效范围"))?;
    if keys.len() != 3 || keys.iter().any(|k| k.trim().is_empty() || k.len() > 256) {
        return Err((StatusCode::BAD_REQUEST, "无效项目范围"));
    }
    Ok(serde_json::json!([claims.project_id, claims.user_id, keys]).to_string())
}
async fn read(
    Extension(claims): Extension<TokenClaims>,
    Query(q): Query<Scope>,
) -> Result<Json<Record>, Failure> {
    let key = identity(&claims, &q.scope)?;
    let db = crate::db::fresh_review_db().await.map_err(|_| DB)?;
    let mut result = db
        .query("SELECT revision,payload FROM type::thing('review_clearance_favorites',$key)")
        .bind(("key", key))
        .await
        .map_err(|_| DB)?;
    let rows: Vec<Record> = result.take(0).map_err(|_| DB)?;
    Ok(Json(rows.into_iter().next().unwrap_or(Record {
        revision: 0,
        payload: "[]".into(),
    })))
}
async fn save(
    Extension(claims): Extension<TokenClaims>,
    Json(q): Json<Save>,
) -> Result<Json<Record>, Failure> {
    let key = identity(&claims, &q.scope)?;
    if q.payload.len() > 524288
        || !serde_json::from_str::<Vec<Value>>(&q.payload)
            .is_ok_and(|items| items.len() <= 500 && items.iter().all(Value::is_object))
    {
        return Err((StatusCode::BAD_REQUEST, "收藏过大或无效"));
    }
    let db = crate::db::fresh_review_db().await.map_err(|_| DB)?;
    save_on(&db, key, q).await
}

async fn save_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    key: String,
    q: Save,
) -> Result<Json<Record>, Failure> {
    let sql = if q.revision == 0 {
        "CREATE type::thing('review_clearance_favorites',$key) SET revision=1,payload=$payload RETURN AFTER"
    } else {
        "UPDATE type::thing('review_clearance_favorites',$key) SET revision=revision+1,payload=$payload WHERE revision=$revision RETURN AFTER"
    };
    let mut response = db
        .query(sql)
        .bind(("key", key))
        .bind(("payload", q.payload))
        .bind(("revision", q.revision))
        .await
        .map_err(|_| DB)?;
    let conflict = (StatusCode::CONFLICT, "收藏已更新，请重新同步");
    let records: Vec<Record> = response.take(0).map_err(|_| conflict)?;
    records.into_iter().next().map(Json).ok_or(conflict)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn concurrent_personal_favorites_keep_each_users_revision() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("favorites").use_db("favorites").await.unwrap();
        let save = |revision| Save {
            scope: String::new(),
            revision,
            payload: "[]".into(),
        };
        let first = save_on(&db, "one".into(), save(0)).await.unwrap();
        assert_eq!(first.0.revision, 1);
        assert!(save_on(&db, "one".into(), save(0)).await.is_err());
        assert_eq!(
            save_on(&db, "two".into(), save(0))
                .await
                .unwrap()
                .0
                .revision,
            1
        );
        assert_eq!(
            save_on(&db, "one".into(), save(1))
                .await
                .unwrap()
                .0
                .revision,
            2
        );
        assert!(save_on(&db, "one".into(), save(1)).await.is_err());
    }
}
