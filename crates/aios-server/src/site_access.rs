//! 用户身份仅由 rs-server 签发。写请求根据自身参数重新解析范围，预检结果不作为授权凭证。
use crate::{ApiError, AppState, ServiceIdentity};
use aios_core::RefU64;
use aios_database::model_domain::direct_tree::DirectTreeService;
use aios_e3d_record::refno_route::refno_dbnum;
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, Method, StatusCode},
    middleware::Next,
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

#[derive(Serialize, Deserialize)]
struct Ticket {
    sub: String,
    aud: String,
    iss: String,
    exp: u64,
    project: String,
    mdb: String,
    namespace: String,
}

fn unauthenticated() -> ApiError {
    ApiError::coded(
        StatusCode::UNAUTHORIZED,
        "site_access.login",
        "写入需要有效的普华登录授权",
    )
}
fn unavailable() -> ApiError {
    ApiError::service_unavailable(
        "site_access.unavailable",
        "权限数据不可用，请检查授权配置或稍后重试",
    )
}
pub(crate) fn verify(headers: &HeaderMap, identity: &ServiceIdentity) -> Result<String, ApiError> {
    let jwt = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(unauthenticated)?;
    let secret = std::env::var("PLANT_SITE_TICKET_SECRET")
        .ok()
        .filter(|s| s.trim().len() >= 32)
        .ok_or_else(unavailable)?;
    decode(jwt, secret.as_bytes(), identity)
}
fn decode(jwt: &str, secret: &[u8], identity: &ServiceIdentity) -> Result<String, ApiError> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 0;
    validation.set_audience(&["plant-model"]);
    validation.set_issuer(&["rs-server"]);
    let ticket =
        jsonwebtoken::decode::<Ticket>(jwt, &DecodingKey::from_secret(secret), &validation)
            .map_err(|_| unauthenticated())?
            .claims;
    if ticket.sub.trim().is_empty()
        || ticket.project.is_empty()
        || ticket.namespace.is_empty()
        || ticket.mdb.is_empty()
    {
        return Err(unauthenticated());
    }
    identity
        .validate(
            Some(&ticket.project),
            Some(&ticket.mdb),
            Some(&ticket.namespace),
        )
        .map_err(|_| ApiError::conflict("登录项目与模型服务不一致"))?;
    Ok(ticket.sub)
}
pub(crate) fn parse_ref(s: &str) -> Result<RefU64, ApiError> {
    let raw = s.trim().strip_prefix('=').unwrap_or(s.trim());
    let result = RefU64::from_str(raw)
        .ok()
        .filter(|r| r.is_valid() && (r.to_string() == raw || r.to_slash_string() == raw));
    result.ok_or_else(|| ApiError::bad_request("无效的元素参考号"))
}
pub(crate) fn site_of(tree: &DirectTreeService, id: RefU64) -> anyhow::Result<Option<RefU64>> {
    for ancestor in tree.ancestors(id)? {
        let id = ancestor.refno();
        if tree.noun_of(id)?.eq_ignore_ascii_case("SITE") {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Check {
    action: String,
    scope: String,
    refnos: Vec<String>,
    delete_refnos: Vec<String>,
    dbnums: Vec<u32>,
    names: Vec<String>,
    project: Option<String>,
    namespace: Option<String>,
    mdb: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct Decision {
    allowed: bool,
    denied_sites: Vec<String>,
    denied_dbnums: Vec<u32>,
    unresolved: Vec<String>,
}

impl Decision {
    fn result(mut self) -> Result<Json<Value>, ApiError> {
        self.allowed = self.denied_dbnums.is_empty()
            && self.denied_sites.is_empty()
            && self.unresolved.is_empty();
        if self.allowed {
            return Ok(Json(json!(self)));
        }
        let message = if !self.unresolved.is_empty() {
            format!(
                "无法唯一确定操作目标或所属 SITE，请核对 {}",
                self.unresolved.join("、")
            )
        } else if self.denied_sites.is_empty() {
            format!("没有设计库 {:?} 的写权限", self.denied_dbnums)
        } else {
            format!(
                "无写权限，涉及 SITE {}，设计库 {:?}",
                self.denied_sites.join("、"),
                self.denied_dbnums
            )
        };
        Err(
            ApiError::coded(StatusCode::FORBIDDEN, "site_access.denied", message)
                .with_detail(json!(self)),
        )
    }
}

async fn authorize(state: &AppState, user: String, req: Check) -> Result<Json<Value>, ApiError> {
    state.identity.validate(
        req.project.as_deref(),
        req.mdb.as_deref(),
        req.namespace.as_deref(),
    )?;
    if req.action.trim().is_empty()
        || !matches!(req.scope.as_str(), "elements" | "database" | "project")
        || (req.scope == "elements"
            && req.refnos.is_empty()
            && req.names.is_empty()
            && req.delete_refnos.is_empty())
        || (req.scope == "database" && req.dbnums.is_empty())
    {
        return Err(ApiError::bad_request("必须指定有效的写入操作和非空范围"));
    }
    let deleted: BTreeSet<_> = req
        .delete_refnos
        .iter()
        .map(|r| parse_ref(r))
        .collect::<Result<_, _>>()?;
    let mut old_owners = BTreeMap::new();
    if !deleted.is_empty() {
        let ids = deleted
            .iter()
            .map(|r| r.to_table_key("datacenter_delete"))
            .collect::<Vec<_>>()
            .join(",");
        let statement = format!("SELECT VALUE [record::id(id),zone_refno,dbnum] FROM [{ids}]");
        let mut response = aios_core::SUL_DB
            .query(statement)
            .await
            .map_err(|_| unavailable())?
            .check()
            .map_err(|_| unavailable())?;
        let rows: Vec<(String, Option<aios_core::RefnoEnum>, Option<u32>)> =
            response.take(0).map_err(|_| unavailable())?;
        for (id, zone, db) in rows {
            let id = parse_ref(&id)?;
            if let Some(zone) = zone
                && db == refno_dbnum(id)
                && db == refno_dbnum(zone.refno())
            {
                old_owners.insert(id, zone.refno());
            }
        }
    }
    let tree = state.direct_tree.get().await.map_err(|_| unavailable())?;
    tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let acl = aios_database::e3d_direct::site_grants::grants(tree.project(), tree.mdb(), &user)
            .map_err(|e| {
                log::warn!("SITE 授权源不可用: {e:#}");
                unavailable()
            })?;
        let mut decision = Decision::default();
        let mut targets: BTreeSet<_> = req
            .refnos
            .iter()
            .map(|r| parse_ref(r))
            .collect::<Result<_, _>>()?;
        let mut dbs: BTreeSet<_> = req.dbnums.iter().copied().collect();
        let mut sites = BTreeMap::new();
        for raw in req.names.iter().collect::<BTreeSet<_>>() {
            let key = raw.trim().trim_start_matches('/');
            if key.is_empty() {
                return Err(ApiError::bad_request("设备名称为空"));
            }
            let mut matches = BTreeSet::new();
            for (name, r, _) in tree.search_names(key).map_err(|_| unavailable())? {
                let id = r.refno();
                if name.trim_start_matches('/').eq_ignore_ascii_case(key)
                    && matches!(
                        tree.noun_of(id).map_err(|_| unavailable())?.as_str(),
                        "EQUI" | "VALV" | "INST" | "DAMP"
                    )
                {
                    matches.insert(id);
                }
            }
            if matches.len() == 1 {
                targets.extend(matches);
            } else {
                decision.unresolved.push(raw.clone());
            }
        }
        if req.scope == "project" {
            dbs.extend(acl.scope.iter().copied());
        }
        if matches!(req.action.as_str(), "generate" | "cleanup" | "publish") {
            // 分组使用真实成员的主 OWNER。普通子树跨库时还要检查每个跨库分支的 SITE。
            let mut expanded = BTreeSet::new();
            for &id in &targets {
                let roots = if let Some(group) = tree.group_scope(id).map_err(|_| unavailable())? {
                    if !group.unresolved.is_empty() || group.members.is_empty() {
                        return Err(ApiError::conflict("分组成员未解析完整，不能写入"));
                    }
                    group.members
                } else {
                    vec![id]
                };
                for root in roots {
                    let root_db =
                        refno_dbnum(root).ok_or_else(|| ApiError::bad_request("无效的设计库"))?;
                    let children = tree
                        .subtree_refnos(root)
                        .map_err(|_| ApiError::conflict("操作范围发生变化，请重新选择"))?;
                    let mut has_site = false;
                    for child in children {
                        let child = child.refno();
                        if refno_dbnum(child) != Some(root_db) {
                            expanded.insert(child);
                        }
                        if tree
                            .noun_of(child)
                            .map_err(|_| unavailable())?
                            .eq_ignore_ascii_case("SITE")
                        {
                            has_site = true;
                            expanded.insert(child);
                        }
                    }
                    if !has_site
                        || !matches!(
                            tree.noun_of(root).map_err(|_| unavailable())?.as_str(),
                            "WORL" | "WORLD"
                        )
                    {
                        expanded.insert(root);
                    }
                }
            }
            targets = expanded;
        }
        for id in deleted {
            let Some(n) = refno_dbnum(id) else {
                decision.unresolved.push(id.to_string());
                continue;
            };
            dbs.insert(n);
            if let Some(zone) = old_owners.get(&id) {
                targets.insert(*zone);
            } else {
                targets.insert(id);
            }
        }
        for id in targets {
            match site_of(&tree, id)
                .ok()
                .flatten()
                .and_then(|site| Some((site, refno_dbnum(site)?)))
            {
                Some((site, n)) => {
                    dbs.insert(n);
                    sites.insert(site, n);
                }
                None => decision.unresolved.push(id.to_slash_string()),
            }
        }
        if dbs.is_empty() && decision.unresolved.is_empty() {
            return Err(unavailable());
        }
        decision.denied_dbnums = dbs
            .iter()
            .filter(|n| !acl.writable.contains(n))
            .copied()
            .collect();
        decision.denied_sites = sites
            .into_iter()
            .filter(|(_, n)| !acl.writable.contains(n))
            .map(|(site, _)| {
                tree.name_of(site)
                    .map(|name| format!("{name} ({site})"))
                    .unwrap_or_else(|| site.to_string())
            })
            .collect();
        log::info!(
            "SITE 写入校验 user={user:?} action={:?} dbnums={dbs:?} denied={:?} unresolved={}",
            req.action,
            decision.denied_dbnums,
            decision.unresolved.len()
        );
        decision.result()
    })
    .await
    .map_err(|_| unavailable())?
}
pub async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<Check>,
) -> Result<Json<Value>, ApiError> {
    authorize(&state, verify(&headers, &state.identity)?, req).await
}

#[derive(Debug, PartialEq)]
enum WriteScope {
    Element,
    Database,
    Query,
    Update,
    Project,
}
fn classify(method: &Method, path: &str) -> Option<WriteScope> {
    if !matches!(
        *method,
        Method::POST | Method::PUT | Method::DELETE | Method::PATCH
    ) {
        return None;
    }
    use WriteScope::*;
    match path.strip_prefix("/api/v1/")? {
        "model/subtree" => Some(Query),
        "model/generate"
        | "model/ensure"
        | "element/ensure"
        | "node/data-ingest"
        | "update/pending-units/retry" => Some(Element),
        "update/execute" => Some(Update),
        "dbnums/{dbnum}/model"
        | "dbnums/{dbnum}/model/ensure"
        | "dbnums/{dbnum}/model/rebuild"
        | "dbnums/{dbnum}/data"
        | "dbnums/{dbnum}/data/reinitialize"
        | "dbnums/{dbnum}/tree-index/reconcile" => Some(Database),
        "rooms/rebuild"
        | "rooms/rule"
        | "rooms/audit/run"
        | "rooms/audit/runs/{id}/cancel"
        | "rooms/audit/runs/{id}/repair"
        | "pbs/rebuild"
        | "queue/pause"
        | "queue/resume"
        | "project/meta/reinitialize"
        | "group/write"
        | "mesh-lod1/backfill"
        | "model/history/generate"
        | "model/history/{snapshot_key}" => Some(Project),
        _ => None,
    }
}
pub async fn guard(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let path = request
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str())
        .unwrap_or(request.uri().path())
        .to_owned();
    let Some(scope) = classify(request.method(), &path) else {
        return Ok(next.run(request).await);
    };
    #[cfg(test)]
    let user = (!crate::replay_server::allows(&request))
        .then(|| verify(request.headers(), &state.identity))
        .transpose()?;
    #[cfg(not(test))]
    let user = verify(request.headers(), &state.identity)?;
    let (parts, body) = request.into_parts();
    let mut req = Check {
        action: path.clone(),
        scope: "project".into(),
        ..Default::default()
    };
    let body = match scope {
        WriteScope::Element | WriteScope::Update => {
            let bytes = to_bytes(body, 2 * 1024 * 1024)
                .await
                .map_err(|_| ApiError::bad_request("无法读取写入范围"))?;
            let v: Value = if bytes.is_empty() {
                json!({})
            } else {
                serde_json::from_slice(&bytes).map_err(|_| ApiError::bad_request("写入请求无效"))?
            };
            if scope == WriteScope::Element {
                let id = v
                    .get("refno")
                    .or_else(|| v.get("root_refno"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ApiError::bad_request("缺少操作目标"))?;
                req.scope = "elements".into();
                req.refnos.push(id.to_string());
                if path.contains("/model/") || path.ends_with("/element/ensure") {
                    req.action = "generate".into();
                }
                if path.ends_with("/data-ingest") {
                    req.dbnums.push(
                        refno_dbnum(parse_ref(id)?)
                            .ok_or_else(|| ApiError::bad_request("未知设计库"))?,
                    );
                }
            } else if let Some(dbs) = v.get("dbnums").filter(|v| !v.is_null())
                && !aios_database::options::data_face().is_read_through()
            {
                req.dbnums = serde_json::from_value(dbs.clone())
                    .map_err(|_| ApiError::bad_request("设计库列表无效"))?;
                req.scope = "database".into();
            }
            Body::from(bytes)
        }
        WriteScope::Query => {
            req.action = "cleanup".into();
            req.scope = "elements".into();
            req.refnos =
                url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
                    .filter(|(k, _)| k == "refno")
                    .map(|(_, v)| v.into_owned())
                    .collect();
            body
        }
        WriteScope::Database => {
            let raw = parts.uri.path().split('/').nth(4).unwrap_or_default();
            req.dbnums.push(
                raw.parse()
                    .map_err(|_| ApiError::bad_request("无效的设计库号"))?,
            );
            req.scope = "database".into();
            body
        }
        WriteScope::Project => body,
    };
    // Keep the same body limits and scope parsing for isolated replays.
    #[cfg(test)]
    let Some(user) = user else {
        return Ok(next.run(Request::from_parts(parts, body)).await);
    };
    let _ = authorize(&state, user, req).await?;
    Ok(next.run(Request::from_parts(parts, body)).await)
}

pub(crate) async fn check_batch(
    state: &AppState,
    headers: &HeaderMap,
    action: &str,
    refs: Vec<String>,
    dbnums: Vec<u32>,
) -> Result<(), ApiError> {
    let scope = if refs.is_empty() {
        if dbnums.is_empty() {
            return Err(ApiError::bad_request("批量操作范围不能为空"));
        }
        if aios_database::options::data_face().is_read_through() {
            "project"
        } else {
            "database"
        }
    } else {
        "elements"
    };
    let _ = authorize(
        state,
        verify(headers, &state.identity)?,
        Check {
            action: action.into(),
            scope: scope.into(),
            refnos: refs,
            dbnums,
            ..Default::default()
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicit_denial_blocks_a_mixed_batch_and_bad_targets() {
        let answer = Decision {
            denied_dbnums: vec![102],
            denied_sites: vec!["S2".into()],
            ..Default::default()
        }
        .result()
        .unwrap_err();
        assert_eq!(answer.status, StatusCode::FORBIDDEN);
        assert_eq!(answer.detail.unwrap()["denied_dbnums"], json!([102]));
        assert!(
            Decision {
                unresolved: vec!["ambiguous".into()],
                ..Default::default()
            }
            .result()
            .is_err()
        );
        assert_eq!(Decision::default().result().unwrap().0["allowed"], true);
        assert_eq!(
            parse_ref("=24381/5").unwrap(),
            parse_ref("24381_5").unwrap()
        );
        for value in ["1/bad/2", "0/1", "abc", "", "2:1/4"] {
            assert!(parse_ref(value).is_err());
        }
    }
    #[test]
    fn only_commands_are_guarded() {
        for path in [
            "model/records",
            "model/colour-facts",
            "model/lines",
            "rooms/rule/preview",
            "update/preview",
            "query",
            "meshes/batch",
            "scene/manifest",
            "scene/instances/batch",
        ] {
            assert_eq!(classify(&Method::POST, &format!("/api/v1/{path}")), None);
        }
        for path in [
            "rooms/rebuild",
            "pbs/rebuild",
            "model/ensure",
            "model/generate",
            "node/data-ingest",
            "queue/pause",
            "update/execute",
            "dbnums/{dbnum}/model/rebuild",
        ] {
            assert!(classify(&Method::POST, &format!("/api/v1/{path}")).is_some());
        }
        assert!(classify(&Method::GET, "/api/v1/rooms/rule").is_none());
        assert!(classify(&Method::PUT, "/api/v1/rooms/rule").is_some());
        assert_eq!(
            classify(&Method::DELETE, "/api/v1/model/subtree"),
            Some(WriteScope::Query)
        );
    }
    #[test]
    fn tickets_are_signed_scoped_and_expire() {
        let identity = ServiceIdentity::new("P", "/M", "N");
        let key = [7u8; 32];
        let token = |exp| {
            jsonwebtoken::encode(
                &jsonwebtoken::Header::default(),
                &Ticket {
                    sub: "ACCOUNT".to_owned(),
                    aud: "plant-model".into(),
                    iss: "rs-server".into(),
                    project: "P".into(),
                    mdb: "/M".into(),
                    namespace: "N".into(),
                    exp,
                },
                &jsonwebtoken::EncodingKey::from_secret(&key),
            )
            .unwrap()
        };
        let s = token(jsonwebtoken::get_current_timestamp() + 60);
        assert_eq!(decode(&s, &key, &identity).unwrap(), "ACCOUNT");
        assert!(decode(&s, &[8; 32], &identity).is_err());
        assert!(decode(&token(1), &key, &identity).is_err());
        assert!(decode(&s, &key, &ServiceIdentity::new("Q", "/M", "N")).is_err());
    }
}
