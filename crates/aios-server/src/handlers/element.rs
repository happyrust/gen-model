use std::str::FromStr;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState, ServiceIdentity};

#[derive(Debug, Default, Deserialize)]
pub struct ProjectReq {
    #[serde(default)]
    pub project: Option<String>,
    /// 本期执行范围照哪个 MDB 解。缺省回落到服务端配置里的 `mdb_name`。
    /// 范围既然由 MDB 定，发起方就该说清自己开的是哪个 MDB：服务端与客户端
    /// 各有一份 `DbOption.toml`，都写 `mdb_name = "ALL"` 纯属巧合，改一边不改
    #[serde(default)]
    pub mdb: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QueryReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub tool: String,
    #[serde(default = "empty_arguments")]
    pub arguments: Value,
}

#[derive(Debug, Deserialize)]
pub struct ElementAttributesReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub refno: String,
}

#[derive(Debug, Deserialize)]
pub struct ElementEnsureReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub refno: String,
    #[serde(default = "default_ensure_depth")]
    pub depth: usize,
}

pub(crate) fn default_ensure_depth() -> usize {
    1
}

/// POST /api/v1/element/attributes — complete e3d-io attributes.  Rendering is
/// blocking file work; the compatibility backup is merely queued by the service.
pub async fn element_attributes(
    State(state): State<AppState>,
    Json(req): Json<ElementAttributesReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let refno = RefU64::from_str(&req.refno)
        .map_err(|_| ApiError::bad_request(format!("refno 格式非法（应为 a/b）: {}", req.refno)))?;
    let service = state
        .element_attributes
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let response = tokio::task::spawn_blocking(move || service.read(refno))
        .await
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("attribute task failed: {error}")))?
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    serde_json::to_value(response)
        .map(Json)
        .map_err(|error| ApiError::from_domain(error.into()))
}

/// POST /api/v1/element/ensure — explicit synchronous compatibility backup.
pub async fn element_ensure(
    State(state): State<AppState>,
    Json(req): Json<ElementEnsureReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let refno = RefU64::from_str(&req.refno)
        .map_err(|_| ApiError::bad_request(format!("refno 格式非法（应为 a/b）: {}", req.refno)))?;
    let service = state
        .element_attributes
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let response = service.ensure(refno, req.depth).await.map_err(|error| {
        let message = format!("{error:#}");
        if message.contains("DATA_FACE_INGEST_OWNS_CACHE") {
            ApiError::coded(StatusCode::CONFLICT, "DATA_FACE_INGEST_OWNS_CACHE", message)
        } else if message.contains("CATALOGUE_NOT_PERSISTED") {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "CATALOGUE_NOT_PERSISTED",
                message,
            )
        } else if message.contains("ENSURE_SCOPE_TOO_LARGE") {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "ENSURE_SCOPE_TOO_LARGE",
                message,
            )
        } else {
            ApiError::from_domain_on(&state.increment, error)
        }
    })?;
    serde_json::to_value(response)
        .map(Json)
        .map_err(|error| ApiError::from_domain(error.into()))
}

/// `GET /api/v1/element/rooms?refno=…` 的 query 串：身份三格 + `refno`。
#[derive(Debug, Default, Deserialize)]
pub struct ElementRoomsReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub refno: Option<String>,
}

/// GET /api/v1/element/rooms — 一个构件的全部房间归属（契约见 `web-service-api.md` §4.13.8）。
/// 客户端（plant-ui）此前自己拼 `room_relate` 图查询，那套写法要求构件在库里有 `pe` 记录、
/// 子层有 `pe_owner` 边；平表化库里这两张表空或不全时它恒返回空，于是同一个构件后端答得出
/// R512、界面显示「无房间归属」。归属口径本来就该由服务端一处定义，这条接口把它收回来。
pub async fn element_rooms(
    State(state): State<AppState>,
    Query(request): Query<ElementRoomsReq>,
) -> Result<Json<crate::room_membership_api::ElementRoomsReply>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let raw = request
        .refno
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("缺少 refno"))?;
    let refno = RefnoEnum::from(RefU64::from_str(raw).map_err(|_| {
        ApiError::bad_request(format!(
            "refno 格式非法（应为 a/b，如 24381/100677）: {raw}"
        ))
    })?);
    let tree = state
        .direct_tree
        .get()
        .await
        .map_err(|e| ApiError::from_domain_on(&state.increment, e))?;
    let overlay=crate::room_assignments::overlay(&state).await?;
    let skip=overlay.holders();
    let mut reply=crate::room_membership_api::element_rooms(
        refno,
        tree,
        aios_database::options::data_face().is_read_through(),
        &skip,
    )
    .await
    .map_err(|error| {
        if error.is::<crate::room_membership_api::ContainerScope>() {
            ApiError::container(format!("{error:#}"))
        } else {
            ApiError::from_domain_on(&state.increment, error)
        }
    })?;
    overlay.finish_element(refno.refno(),&mut reply).await?;
    Ok(Json(reply))
}

pub(crate) fn empty_arguments() -> Value {
    json!({})
}

pub(crate) fn resolve_identity<'a>(
    state: &'a AppState,
    requested: &ProjectReq,
) -> Result<&'a ServiceIdentity, ApiError> {
    state.identity.validate(
        requested.project.as_deref(),
        requested.mdb.as_deref(),
        requested.namespace.as_deref(),
    )?;
    Ok(&state.identity)
}

pub(crate) const MAX_COLOUR_FACTS_KEYS: usize = 512;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColourFactsRequest {
    #[serde(flatten)]
    identity: ProjectReq,
    refnos: Vec<String>,
    #[serde(default)]
    expected_sessions: std::collections::BTreeMap<u32, u32>,
}

impl ColourFactsRequest {
    fn ids(&self) -> Result<Vec<RefU64>, ApiError> {
        if !(1..=MAX_COLOUR_FACTS_KEYS).contains(&self.refnos.len())
            || self.expected_sessions.len() > MAX_COLOUR_FACTS_KEYS
            || self
                .expected_sessions
                .iter()
                .any(|(&db, &s)| db == 0 || s == 0)
        {
            return Err(ApiError::bad_request(
                "配色批次应包含 1 至 512 个构件，库号与会话号必须为正数",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        self.refnos
            .iter()
            .map(|raw| {
                let id = crate::site_access::parse_ref(raw)?;
                if aios_e3d_record::refno_route::refno_dbnum(id).is_none() || !seen.insert(id) {
                    return Err(ApiError::bad_request("配色构件编号无效或重复"));
                }
                Ok(id)
            })
            .collect()
    }
}

/// POST /api/v1/model/colour-facts. Never start the attribute backup worker on a read.
pub async fn colour_facts(
    State(state): State<AppState>,
    Json(req): Json<ColourFactsRequest>,
) -> Result<Json<Value>, ApiError> {
    let identity = resolve_identity(&state, &req.identity)?;
    let ids = req.ids()?;
    let project = identity.project.clone();
    let mdb = identity.mdb.clone();
    tokio::task::spawn_blocking(move || {
        aios_database::e3d_direct::element_attributes::colour_facts(
            &project,
            &mdb,
            &ids,
            &req.expected_sessions,
        )
    })
    .await
    .map_err(|error| ApiError::from_domain(anyhow::anyhow!("colour read failed: {error}")))?
    .map(Json)
    .map_err(|e| ApiError::from_domain_on(&state.increment, e))
}

#[cfg(test)]
mod colour_facts_tests {
    use super::*;

    #[test]
    fn accepts_only_a_bounded_set_of_identifiers_and_positive_sessions() {
        let parse = |v| serde_json::from_value::<ColourFactsRequest>(v);
        let req = parse(json!({
            "project":"test", "mdb":"/ALL", "namespace":"unit",
            "refnos":["=24383/42"], "expected_sessions":{"7999":56}
        }))
        .unwrap();
        assert_eq!(req.ids().unwrap(), [RefU64::from_two_nums(24383, 42)]);
        assert_eq!(req.expected_sessions[&7999], 56);
        for refs in [
            json!([]),
            json!(["1/1", "=1/1"]),
            json!(["0/0"]),
            json!(["1/1 OR TRUE"]),
        ] {
            assert!(parse(json!({"refnos": refs})).unwrap().ids().is_err());
        }
        for n in [512, 513] {
            let refs: Vec<_> = (1..=n).map(|id| format!("1/{id}")).collect();
            assert_eq!(
                parse(json!({"refnos":refs})).unwrap().ids().is_ok(),
                n == 512
            );
        }
        for sessions in [json!({"0":4}), json!({"1":0})] {
            assert!(
                parse(json!({"refnos":["1/1"],"expected_sessions":sessions}))
                    .unwrap()
                    .ids()
                    .is_err()
            );
        }
        assert!(parse(json!({"refnos":["1/1"],"expression":"ANY"})).is_err());
        assert!(parse(json!({"refnos":["1/1"],"expected_sessions":{"1":"4"}})).is_err());
    }

    #[test]
    fn advertises_both_colour_facts_limits() {
        let capabilities = crate::handlers::model_capabilities();
        assert_eq!(capabilities["colour_facts_version"], 2);
        assert_eq!(capabilities["colour_facts_max_keys"], MAX_COLOUR_FACTS_KEYS);
    }
}
