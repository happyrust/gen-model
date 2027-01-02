//! Optional, page-local supplement. It does not add leaves or change the membership revision.
use aios_core::pdms_types::RefU64;
use aios_database::{
    model_domain::direct_tree::DirectTreeService, spatial::tree_view::TreeResponse,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub struct RoomTreeReply {
    #[serde(flatten)]
    pub tree: TreeResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_members: Option<RouteMembers>,
}

#[derive(Serialize)]
pub struct RouteMembers {
    // String, not a JSON integer: browser clients must preserve the session fingerprint.
    revision: String,
    complete: bool,
    ordered: bool,
    by_branch: BTreeMap<String, Vec<String>>,
}

fn is_route(noun: &str) -> bool {
    ["BRAN", "HANG", "CWBRAN"]
        .iter()
        .any(|kind| noun.trim().eq_ignore_ascii_case(kind))
}

fn collect(
    revision: u64,
    roots: BTreeSet<RefU64>,
    mut descendants: impl FnMut(RefU64) -> anyhow::Result<Vec<RefU64>>,
) -> RouteMembers {
    let mut by_branch = BTreeMap::new();
    let mut complete = revision != 0;
    for root in roots {
        let Ok(ids) = descendants(root) else {
            complete = false;
            continue;
        };
        // subtree_refnos traverses the primary members in stored order. Keep
        // that order: sorting the IDs breaks a branch after inserts or a reroute.
        let mut seen = BTreeSet::from([root]);
        let members = ids.into_iter().filter(|id| seen.insert(*id));
        by_branch.insert(root.to_string(), members.map(|id| id.to_string()).collect());
    }
    RouteMembers {
        revision: revision.to_string(),
        complete,
        ordered: true,
        by_branch,
    }
}

pub(super) fn supplement(tree: &TreeResponse, service: &DirectTreeService) -> RouteMembers {
    let mut roots = BTreeSet::new();
    let mut loose = BTreeSet::new();
    let mut complete = !tree.truncated_candidates && (tree.leaves_inline || tree.inlined.is_some());
    for spec in tree.rooms.iter().flat_map(|room| &room.specs) {
        for unit in spec.unit_types.iter().flat_map(|group| &group.units) {
            let Some(leaves) = &unit.elements else {
                continue;
            };
            if is_route(&unit.noun) {
                if let Ok(root) = unit.refno.parse::<RefU64>() {
                    roots.insert(root);
                } else {
                    complete = false;
                }
            } else {
                loose.extend(leaves.iter().map(|leaf| leaf.refno.as_str()));
            }
        }
        for group in &spec.others.by_noun {
            loose.extend(
                group
                    .elements
                    .iter()
                    .flatten()
                    .map(|leaf| leaf.refno.as_str()),
            );
        }
    }
    // A route need not be a configured delivery unit (notably CWBRAN / CTMTRL).
    // Use primary ownership, not the model/records query scope or resolved group links.
    let mut known = BTreeMap::new();
    for raw in loose {
        let Ok(mut id) = raw.parse::<RefU64>() else {
            complete = false;
            continue;
        };
        let mut seen = BTreeSet::new();
        loop {
            if !seen.insert(id) || seen.len() > 4096 {
                complete = false;
                break;
            }
            let Some(step) = known.entry(id).or_insert_with(|| service.lineage_step(id)) else {
                complete = false;
                break;
            };
            if is_route(&step.noun) {
                roots.insert(id);
                break;
            }
            if aios_database::model_domain::generation_root::is_coarse_hierarchy_noun(&step.noun) {
                break;
            }
            let Some(parent) = step.owner else { break };
            id = parent;
        }
    }
    let mut result = collect(service.lineage_epoch(), roots, |id| {
        Ok(service
            .subtree_refnos(id)?
            .into_iter()
            .map(|r| r.refno())
            .collect())
    });
    result.complete &= complete;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires isolated AMS source files and DB_OPTION_FILE"]
    async fn r124_ams_direct_tree_route_descendants() {
        let config = std::env::var_os("DB_OPTION_FILE").expect("isolated config");
        assert!(std::path::Path::new(&config).is_file());
        let service = DirectTreeService::open("AvevaMarineSample", "/ALL").unwrap();
        let epoch = service.lineage_epoch();
        assert_ne!(epoch, 0);
        let map = aios_database::room::model::load_room_panel_map(aios_core::get_db_option())
            .await
            .expect("read AMS room panel registry");
        let room = map
            .rooms
            .iter()
            .find(|r| r.room_num == "R124")
            .expect("R124 is registered");
        assert!(!room.panels.is_empty());
        eprintln!("AMS registry {} rooms", map.rooms.len());
        for r in &map.rooms {
            if matches!(
                r.room_num.as_str(),
                "R124" | "R220" | "R320" | "R286" | "L507"
            ) {
                eprintln!(
                    "{} {} panels {:?}",
                    r.room_num,
                    r.room.refno(),
                    r.panels
                        .iter()
                        .map(|id| id.refno().to_string())
                        .collect::<Vec<_>>()
                );
            }
        }
        let mut roots = BTreeSet::new();
        for prefix in [
            "Copy-of-1RCS180",
            "Copy-of-1RCS182",
            "Copy-of-1RCS183",
            "Copy-of-1RCS301",
        ] {
            for (_, id, _) in service.search_names(prefix).unwrap() {
                let id = id.refno();
                if service.noun_of(id).is_ok_and(|name| is_route(&name)) {
                    roots.insert(id);
                }
            }
        }
        assert!(
            !roots.is_empty(),
            "no matching screenshot branches in supplied AMS"
        );
        let routes = collect(epoch, roots.clone(), |id| {
            Ok(service
                .subtree_refnos(id)?
                .into_iter()
                .map(|r| r.refno())
                .collect())
        });
        assert!(routes.complete);
        let mut checked = 0;
        for root in roots {
            let ids = &routes.by_branch[&root.to_string()];
            let expected: Vec<_> = service
                .subtree_refnos(root)
                .unwrap()
                .into_iter()
                .skip(1)
                .map(|id| id.refno().to_string())
                .collect();
            assert_eq!(ids, &expected);
            for raw in ids {
                let child = raw.parse::<RefU64>().unwrap();
                assert!(
                    service
                        .ancestors(child)
                        .unwrap()
                        .iter()
                        .any(|r| r.refno() == root)
                );
                checked += 1;
            }
        }
        assert!(checked > 0);
        eprintln!(
            "verified {} roots and {checked} descendants against primary OWNER",
            routes.by_branch.len()
        );
    }

    #[test]
    fn r124_route_supplement_excludes_root_and_deduplicates_unregistered_descendants() {
        let [root, elbow, valve, failed] = [1, 2, 3, 4].map(|i| RefU64::from_two_nums(24381, i));
        let rows = collect(12, BTreeSet::from([root, failed]), |id| {
            if id == failed {
                anyhow::bail!("missing subtree");
            }
            Ok(vec![root, valve, elbow, elbow])
        });
        assert!(!rows.complete);
        assert!(rows.ordered);
        assert_eq!(rows.by_branch.len(), 1);
        assert_eq!(
            rows.by_branch[&root.to_string()],
            [valve.to_string(), elbow.to_string()]
        );
        let empty = collect(13, BTreeSet::from([root]), |_| Ok(vec![root]));
        assert!(empty.complete && empty.by_branch[&root.to_string()].is_empty());
        assert_ne!(empty.revision, rows.revision);
    }
}
