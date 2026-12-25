//! 浏览器总览保留未通过命名规则的候选房间。房间树仍然只消费在册清单。
use crate::{ApiError, AppState, handlers::ProjectReq};
use aios_database::room::{
    load::RoomLoadPolicy,
    model::{RoomNameMatcher, RoomNumExtractor},
    rules::current_room_rule,
    topology::{RoomHierarchy, flatten_groups_by_file, load_room_groups_from_files},
};
use axum::{
    Json,
    extract::{Query, State},
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub async fn get_overview(
    State(state): State<AppState>,
    Query(query): Query<ProjectReq>,
) -> Result<Json<Value>, ApiError> {
    state.identity.validate(
        query.project.as_deref(),
        query.mdb.as_deref(),
        query.namespace.as_deref(),
    )?;
    let tree = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let rule = current_room_rule()
        .map_err(|_| ApiError::service_unavailable("room_rule_unavailable", "无法读取房间规则"))?;
    if !rule.enabled {
        return Err(ApiError::service_unavailable(
            "rooms_disabled",
            "房间功能未启用",
        ));
    }
    let hierarchy = RoomHierarchy::from_rule(&rule.room_noun, rule.panel_depth);
    let source = load_room_groups_from_files(hierarchy, RoomLoadPolicy::Reuse)
        .await
        .map_err(ApiError::from_domain)?;
    let incomplete = !source.missing_design.is_empty();
    let groups = flatten_groups_by_file(source.by_file);
    let owed = aios_database::room::recompute::owed_dbnums_in_scope().await;
    let mut value = tokio::task::spawn_blocking(move || {
        let (registry, _) = aios_database::spatial::rooms::list_rooms_with_model(tree.as_ref());
        let mut sites = HashMap::new();
        let resolve = |id| {
            let site = crate::site_access::site_of(&tree, id).ok().flatten();
            let name = site.and_then(|s| sites.entry(s).or_insert_with(|| tree.name_of(s)).clone());
            (site, name)
        };
        assemble(
            registry,
            groups,
            Scope {
                keywords: &rule.key_words,
                owed: owed.as_deref(),
                incomplete,
                extractor: RoomNumExtractor::configured(),
                matcher: RoomNameMatcher::configured(),
            },
            resolve,
        )
    })
    .await
    .map_err(|e| ApiError::from_domain(e.into()))??;
    if crate::room_assignments::enabled(){
        value["assignment_revision"]=json!(crate::room_assignments::revision(&state).await?);
    }
    Ok(Json(value))
}

use aios_core::RefU64;
use aios_database::{room::topology::RoomGroup, spatial::rooms::RoomsResponse};
use aios_e3d_record::refno_route::refno_dbnum;

struct Scope<'a> {
    keywords: &'a [String],
    owed: Option<&'a [u32]>,
    incomplete: bool,
    extractor: RoomNumExtractor,
    matcher: RoomNameMatcher,
}

fn assemble(
    registry: RoomsResponse,
    groups: Vec<RoomGroup>,
    scope: Scope<'_>,
    mut resolve: impl FnMut(RefU64) -> (Option<RefU64>, Option<String>),
) -> Result<Value, ApiError> {
    let mut details = HashMap::new();
    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(registry.rooms.len());
    let Scope {
        keywords,
        owed,
        mut incomplete,
        extractor,
        matcher,
    } = scope;
    for item in &registry.rooms {
        let id = crate::site_access::parse_ref(&item.refno)?;
        if !seen.insert(id) {
            return Err(ApiError::conflict("在册房间参考号重复"));
        }
        let (site, name) = resolve(id);
        let dbnum = site.and_then(refno_dbnum).or(item.dbnum);
        let pending = dbnum.and_then(|n| owed.map(|dbs| dbs.contains(&n)));
        details.insert(
            item.refno.clone(),
            json!({
                "site_refno":site.map(|s|s.to_string()),
                "site_name":name,
                "valid_name":true,
                "pending_recalc":pending
            }),
        );
        let mut row = serde_json::to_value(item).map_err(|e| ApiError::from_domain(e.into()))?;
        row["dbnum"] = json!(dbnum);
        rows.push(row);
    }
    for group in groups {
        let id = group.room.refno();
        if !keywords
            .iter()
            .any(|kw| !kw.is_empty() && group.name.contains(kw))
            || !seen.insert(id)
        {
            continue;
        }
        let number = extractor.extract(&group.name);
        let valid = number.as_deref().is_some_and(|n| matcher.is_match(n));
        let pending = valid && !group.panels.is_empty();
        incomplete |= pending;
        let (site, name) = resolve(id);
        let key = id.to_string();
        details.insert(
            key.clone(),
            json!({
                "site_refno":site.map(|s|s.to_string()),
                "site_name":name,
                "valid_name":valid,
                "pending_recalc":pending
            }),
        );
        // 浏览器只显示已登记的面板数量。未在册的候选不可直接聚焦。
        rows.push(json!({
            "refno":key,"room_num":number.unwrap_or_default(),"name":group.name,
            "dbnum":refno_dbnum(site.unwrap_or(id)),"panel_count":0,"member_count":null
        }));
    }
    let status = if incomplete && registry.status == "ready" {
        "degraded"
    } else {
        registry.status
    };
    Ok(json!({
        "status":status, "reason":registry.reason,
        "rooms":rows, "definition_version":registry.definition_version, "details":details
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candidate_list_keeps_invalid_rooms_and_deduplicates_by_refno() {
        let id = RefU64::from_two_nums(24381, 3);
        let second = RefU64::from_two_nums(24381, 4);
        let site = RefU64::from_two_nums(24381, 2);
        let group = |r: RefU64, name: &str| RoomGroup {
            room: r.into(),
            name: name.to_owned(),
            panels: vec![],
        };
        let registry = RoomsResponse {
            status: "ready",
            reason: None,
            definition_version: Some("v1".into()),
            rooms: vec![],
            member_counts: None,
        };
        let rows = assemble(
            registry,
            vec![
                group(id, "/X-RM-001"),
                group(id, "/X-RM-001"),
                group(second, "/X-RM-001"),
                group(RefU64::from_two_nums(24381, 5), "/OTHER"),
            ],
            Scope {
                keywords: &["-RM".into()],
                owed: None,
                incomplete: false,
                extractor: RoomNumExtractor::from_pattern(None).unwrap(),
                matcher: RoomNameMatcher::from_pattern(Some("^[A-Z][0-9]{3}$")).unwrap(),
            },
            |r| {
                if r == id {
                    (Some(site), Some("A".to_string()))
                } else {
                    (None, None)
                }
            },
        )
        .unwrap();
        assert_eq!(rows["rooms"].as_array().unwrap().len(), 2);
        assert_eq!(
            rows["details"][id.to_string()]["site_refno"],
            site.to_string()
        );
        assert_eq!(rows["details"][second.to_string()]["valid_name"], false);
        assert!(rows["details"][second.to_string()]["site_refno"].is_null());
        assert!(rows["rooms"][1]["member_count"].is_null());
    }
}
