//! Use the single-unit dispatch for every item, so validation, pins and mesh checks
//! are identical and a failure never returns a partial batch.
use super::{
    Archive,
    routes::{self, Params, ReadSource, route_query, unavailable},
};
use crate::ApiError;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc};

struct BatchFields(serde_json::Map<String, Value>);

impl<'de> serde::Deserialize<'de> for BatchFields {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> serde::de::Visitor<'de> for Fields {
            type Value = BatchFields;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("批量请求对象")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<BatchFields, M::Error> {
                let mut fields = serde_json::Map::new();
                while let Some((k, v)) = map.next_entry::<String, Value>()? {
                    if fields.insert(k, v).is_some() {
                        return Err(serde::de::Error::custom("重复请求字段"));
                    }
                }
                Ok(BatchFields(fields))
            }
        }
        d.deserialize_map(Fields)
    }
}
const GEOMETRY: &str = "model/history/geometry";
pub(super) async fn dispatch(
    a: Option<Arc<Archive>>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let bad = || ApiError::bad_request("历史几何批量参数错误或冲突");
    let mut p: Params = routes::params(&req)?;
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, 2 * 1024 * 1024).await.map_err(|_| bad())?;
    let BatchFields(value) = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    for k in [
        "project",
        "mdb",
        "namespace",
        "dbnum",
        "sesno",
        "manifest_revision",
        "history_source",
    ]
    .into_iter()
    .chain(routes::PINS.iter().copied())
    {
        if let Some(v) = value.get(k).filter(|v| !v.is_null()) {
            let s = if let Some(s) = v.as_str() {
                s.to_owned()
            } else {
                v.as_u64().ok_or_else(bad)?.to_string()
            };
            if p.insert(k.into(), s.clone()).is_some_and(|old| old != s) {
                return Err(bad());
            }
        }
    }
    let source = routes::read_source(a.as_ref(), &mut p).await?;
    if source == ReadSource::Live
        || (source == ReadSource::Demand && a.as_ref().is_some_and(|a| a.host.is_some()))
    {
        return Ok(next
            .run(Request::from_parts(parts, Body::from(bytes)))
            .await);
    }
    let a = a.ok_or_else(bad)?;
    if source == ReadSource::Archive && !p.contains_key("archive_revision") {
        let gs = a.generations().await.map_err(unavailable)?;
        let g = routes::choose(&gs, &p)?;
        p.insert("generation".into(), g.generation);
        p.insert("archive_revision".into(), g.revision);
    }
    if p.get("manifest_revision")
        .is_none_or(|s| s.trim().is_empty())
        || !p.contains_key("dbnum")
        || !p.contains_key("sesno")
    {
        return Err(bad());
    }
    let units = value
        .get("unit_refnos")
        .and_then(Value::as_array)
        .filter(|s| (1..=16).contains(&s.len()))
        .ok_or_else(bad)?;
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for unit in units {
        let r = aios_database::model::service::parse_refno(unit.as_str().ok_or_else(bad)?)
            .map_err(|_| bad())?;
        if !seen.insert((r.word0, r.word1)) {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "INVALID_REFNO",
                "重复单元",
            ));
        }
        ids.push(format!("{}_{}", r.word0, r.word1));
    }
    let mut results = Vec::new();
    let mut remaining = 256 * 1024 * 1024;
    for id in ids {
        p.insert("unit_refno".into(), id);
        let response = if a.preview.is_some() {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(&p)
                .finish();
            let item = Request::builder()
                .method(Method::GET)
                .uri(format!("/api/v1/{GEOMETRY}?{query}"))
                .body(Body::empty())
                .map_err(|_| bad())?;
            a.demand_query(GEOMETRY.into(), p.clone(), item, None::<Next>)
                .await?
        } else {
            route_query(a.clone(), GEOMETRY.into(), p.clone()).await?
        };
        if response.status() != StatusCode::OK {
            return Ok(response);
        }
        let raw = to_bytes(response.into_body(), remaining)
            .await
            .map_err(|e| unavailable(e.into()))?;
        remaining -= raw.len();
        results.push(serde_json::from_slice::<Value>(&raw).map_err(|e| unavailable(e.into()))?);
    }
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"items":results})),
    )
        .into_response())
}
