use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
pub(super) fn fixture(at: u32) -> Value {
    let previous = match at {
        724 => None,
        726 => Some(724),
        727 => Some(726),
        _ => unreachable!(),
    };
    let a = "24384_22399";
    let e = "24384_24776";
    let kind = if at == 724 { "added" } else { "modified" };
    let val = if at == 727 { 500 } else { 0 };
    let changes = if at == 726 {
        json!([])
    } else {
        json!([{
            "refno":e,"kind":kind,"noun":"EQUI","name":"B","impact":if at==724{"delivery"}else{"placement"},
            "before_unit":if at==724{None}else{Some(e)},"after_unit":e,"attributes":["POS"],"delta":[{"name":"POS","value_type":"REAL","before":"0","after":"500","stamp":false}],
            "before_path":if at==724{vec![]}else{vec![e,a]},"after_path":[e,a],"before_owner":a,"after_owner":a
        }])
    };
    let mut s = json!({"format":1,"dbnum":8000,"sesno":at,"previous":previous,"session_time":format!("2026-10-25T13:48:{}+00:00",at-700),
      "changes":changes,"sources":{},"nodes":[{"refno":a,"unit":null,"parent":null,"noun":"SITE","members":[e]},{"refno":e,"unit":e,"parent":a,"noun":"EQUI","members":[]}],
      "units":[{"unit_refno":e,"owner":a,"noun":"EQUI","geometry":{"unit_refno":e,"dbnum":8000,"sesno":at,"geometryKey":format!("mesh-{val}"),"instances":[],"tubes":[],"stats":{"failed":0}}}],
      "attributes":{},"user":"u","comment":"m"});
    s["attributes"][a] = json!([]);
    s["attributes"][e] = json!([{"name":"POS","value_type":"REAL","display":val.to_string(),"is_unset":false,"value":val}]);
    if at == 724 {
        s["changes"].as_array_mut().unwrap().push(json!({"refno":a,"noun":"SITE","kind":"added","impact":"delivery","before_path":[],"after_path":[a],"attributes":[],"delta":[]}));
    }
    s
}
pub(super) fn params(values: &str) -> BTreeMap<String, String> {
    values
        .split('&')
        .filter_map(|x| x.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}
fn get(route: &str, args: &str) -> Value {
    query(8000, "v1", &[724, 726, 727], route, &params(args), |n| {
        Ok(fixture(n))
    })
    .unwrap()
}

#[test]
fn offline_paging_and_real_predecessor() {
    let root = "24384_22399";
    let v = get(
        "node/versions",
        &format!("refno={root}&scope=subtree&limit=1&include_attributes=true"),
    );
    assert_eq!(v["versions"][0]["sesno"], 724);
    assert_eq!(v["truncated"], true);
    let v = get(
        "node/versions",
        &format!("refno={root}&scope=subtree&since_sesno=726&include_attributes=true"),
    );
    assert_eq!(v["versions"][0]["sesno"], 727);
    assert_eq!(v["versions"][0]["impact"], "placement");
    assert_eq!(v["versions"][0]["change_keys"][0]["attributes"][0], "POS");
    assert_eq!(v["truncated"], false);
    let t = get(
        "node/history-tree",
        &format!("refno={root}&sesno=727&revision=v1&limit=1"),
    );
    assert_eq!(t["previous"], 726);
    assert_eq!(t["total"], 2);
    assert_eq!(t["next_offset"], 1);
    assert_eq!(t["changes"][0]["refno"], "24384_24776");
    let x = get(
        "node/versions/resolve",
        &format!("refno={root}&at=2026-10-25T13:48:26Z"),
    );
    assert_eq!(x["sesno"], 724);
    let r = get("node/history-level", &format!("refno={root}"));
    assert_eq!(r["children"][0]["refno"], "24384_24776");
}

#[test]
fn offline_manifest_and_unchanged_geometry() {
    let y = get(
        "node/history-manifest",
        "refno=24384/22399&sesno=726&base_sesno=724&revision=v1",
    );
    assert_eq!(y["units"][0]["reuse_base"], true);
    let n = get(
        "node/history-manifest",
        "refno=24384/22399&sesno=727&base_sesno=726&revision=v1",
    );
    assert_eq!(n["units"][0]["reuse_base"], false);
    let g = get(
        "model/history/geometry",
        "unit_refno=24384/24776&sesno=727&manifest_revision=v1",
    );
    assert_eq!(g["geometryKey"], "mesh-500");
}

#[test]
fn offline_attribute_and_pair_endpoints() {
    let delta = get("element/attribute-diff", "refno=24384/24776&a=726&b=727");
    assert_eq!(delta["changes"][0]["before"], "0");
    assert_eq!(delta["changes"][0]["after"], "500");
    let attrs = get("element/attributes-at", "refno=24384/24776&sesno=727");
    assert_eq!(attrs["attributes"][0]["value"], 500);
    let summary = get("node/diff-summary", "refno=24384/22399&a=726&b=727");
    assert_eq!(summary["units"]["changed"], 1);
    assert_eq!(summary["groups"][0]["unit_root"], "24384/24776");
    let own = get("element/attribute-history", "refno=24384/24776");
    assert_eq!(own["entries"][1]["changes"][0]["after"], "500");
    let model = get("model/versions", "refno=24384/24776");
    assert_eq!(model["versions"][1]["impact_kind"], "placement")
}

#[test]
fn offline_rejects_stale_pin_missing_snapshot_bad_refno() {
    let req = |s: &str| {
        query(
            8000,
            "v1",
            &[724, 726, 727],
            "node/history-tree",
            &params(s),
            |n| Ok(fixture(n)),
        )
        .unwrap_err()
        .code
    };
    assert_eq!(
        req("refno=24384/22399&revision=old&sesno=727"),
        "SOURCE_CHANGED"
    );
    assert_eq!(
        req("refno=24384/22399&revision=v1&sesno=725"),
        "SESSION_NOT_FOUND"
    );
    assert_eq!(
        req("refno=24385/22399&revision=v1&sesno=727"),
        "INVALID_REFNO"
    );
    let err = query(
        8000,
        "v1",
        &[724, 727],
        "node/history-tree",
        &params("refno=24384/22399&revision=v1&sesno=727"),
        |n| Ok(fixture(n)),
    )
    .unwrap_err();
    assert_eq!(err.code, "HISTORY_INCOMPLETE");
}

#[test]
fn deletion_replays_previous_and_absence_not_live_geometry() {
    let get = |route: &str, arg: &str| {
        query(8000, "v1", &[724, 726, 727], route, &params(arg), |at| {
            let mut row = fixture(at);
            if at == 727 {
                let deleted = row["nodes"].as_array_mut().unwrap().pop().unwrap();
                row["nodes"][0]["members"] = json!([]);
                row["attributes"]
                    .as_object_mut()
                    .unwrap()
                    .remove("24384_24776");
                row["units"] = json!([]);
                row["changes"] = json!([{"refno":deleted["refno"],"noun":"EQUI","name":"B","before_path":["24384_24776","24384_22399"],"after_path":[],"before_unit":"24384_24776","after_unit":null,"before_owner":"24384_22399","after_owner":null,"kind":"deleted","impact":"tombstone","attributes":[],"delta":[]}]);
            }
            Ok(row)
        })
    };
    let tree = get(
        "node/history-tree",
        "refno=24384_22399&sesno=727&revision=v1",
    )
    .unwrap();
    assert_eq!(tree["total"], 1);
    assert_eq!(tree["previous"], 726);
    assert_eq!(tree["changes"][0]["kind"], "deleted");
    let m = get("node/history-manifest", "refno=24384_24776&sesno=727").unwrap();
    assert_eq!(m["exists"], false);
    assert_eq!(m["total"], 0);
    let own = "refno=24384/24776&sesno=727&revision=v1&scope=self";
    let t = get("node/history-tree", own).unwrap();
    assert_eq!(t["total"], 0);
    assert_eq!(t["total_changes"], 1);
    assert_eq!(t["changes"][0]["kind"], "deleted");
    assert_eq!(t["previous"], 726);
    let m = get("node/history-manifest", own).unwrap();
    assert_eq!(m["exists"], false);
    assert_eq!(m["total"], 0);
    let attr = get("element/attributes-at", "refno=24384/24776&sesno=727").unwrap();
    assert_eq!(attr["exists"], false);
    let previous = get("element/attribute-diff", "refno=24384/24776&a=726&b=727").unwrap();
    assert_eq!(previous["kind"], "deleted");
    assert_eq!(previous["changes"][0]["before"], "0");
    assert!(previous["changes"][0]["after"].is_null());
    assert_eq!(
        get("model/history/geometry", "unit_refno=24384_24776&sesno=727")
            .unwrap_err()
            .code,
        "REFNO_NOT_FOUND"
    );
    assert_eq!(
        get("model/history/geometry", "unit_refno=24384_24776&sesno=726").unwrap()["geometryKey"],
        "mesh-0"
    );
}

#[test]
fn move_out_of_original_scope_stays_visible_to_both_subtrees() {
    let moved = |root: &str| {
        query(8000,"v1",&[724,726,727],"node/versions",&params(&format!("refno={root}&scope=subtree&include_attributes=true&since_sesno=726")),|at|{
            let mut row=fixture(at);
            row["nodes"].as_array_mut().unwrap().push(json!({"refno":"24384_500","noun":"SITE","name":"to","unit":null,"parent":null,"members":[]}));
            if at==727{
                let c=&mut row["changes"][0];c["kind"]=json!("reparented");c["after_path"]=json!(["24384_24776","24384_500"]);c["after_owner"]=json!("24384_500");
            }
            Ok(row)
        }).unwrap()
    };
    let from = moved("24384_22399");
    let to = moved("24384_500");
    assert_eq!(from["versions"][0]["change_keys"][0]["kind"], "left");
    assert_eq!(to["versions"][0]["change_keys"][0]["kind"], "entered");
    assert_eq!(from["versions"][0]["units_changed"], 1);
    assert_eq!(to["versions"][0]["units_changed"], 1);
}

#[test]
fn foreign_member_uses_its_own_pinned_save() {
    let foreign = |route: &str, p: &str| {
        query(8000, "v1", &[724, 726, 727], route, &params(p), |at| {
            let mut v = fixture(at);
            if at == 727 {
                v["sources"]["7998"] = json!({"dbnum":7998,"sesno":25,"revision":"original"});
                v["nodes"][0]["members"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("24382_17"));
                v["nodes"].as_array_mut().unwrap().push(json!({"refno":"24382_17","source_dbnum":7998,"noun":"EQUI","name":"foreign","parent":"24384_22399","unit":"24382_17","members":[]}));
                v["units"].as_array_mut().unwrap().push(json!({"unit_refno":"24382_17","source_dbnum":7998,"noun":"EQUI","owner":"24384_22399","geometry":{"unit_refno":"24382_17","dbnum":7998,"sesno":25,"instances":[],"tubes":[],"stats":{"failed":0},"geometryKey":"foreign-25"}}));
            }
            Ok(v)
        })
    };
    let m = foreign(
        "node/history-manifest",
        "refno=24384/22399&sesno=727&revision=v1",
    )
    .unwrap();
    assert_eq!(m["sources"]["7998"]["sesno"], 25);
    assert_eq!(m["sources"]["7998"]["revision"], "v1");
    assert_eq!(m["units"][1]["source_dbnum"], 7998);
    let own = "refno=24384/22399&sesno=727&revision=v1&scope=self";
    assert_eq!(foreign("node/history-manifest", own).unwrap()["total"], 0);
    assert_eq!(foreign("node/history-tree", own).unwrap()["total"], 1);
    let g = foreign(
        "model/history/geometry",
        "unit_refno=24382/17&dbnum=7998&sesno=25&manifest_revision=v1",
    )
    .unwrap();
    assert_eq!(g["geometryKey"], "foreign-25");
    assert_eq!(
        foreign(
            "model/history/geometry",
            "unit_refno=24382/17&dbnum=7998&sesno=727&manifest_revision=v1"
        )
        .unwrap_err()
        .code,
        "HISTORY_INCOMPLETE"
    );
}
#[test]
fn reject_missing_nodes_and_attributes_in_an_archived_save() {
    let raw = |route: &str, args: &str| {
        query(8000, "v1", &[724, 726, 727], route, &params(args), |at| {
            let mut v = fixture(at);
            v["attributes"] = json!({});
            v["nodes"][0]["members"] = json!(["24384_777"]);
            Ok(v)
        })
    };
    assert_eq!(
        raw(
            "node/history-tree",
            "refno=24384/22399&sesno=727&revision=v1"
        )
        .unwrap_err()
        .code,
        "HISTORY_INCOMPLETE"
    );
    assert_eq!(
        raw("element/attributes-at", "refno=24384/24776&sesno=727")
            .unwrap_err()
            .code,
        "HISTORY_INCOMPLETE"
    );
}

#[test]
fn self_scope_keeps_only_the_selected_record_and_its_unit() {
    let read = |route, query_text: &str| {
        query(
            8000,
            "v1",
            &[724, 726, 727],
            route,
            &params(query_text),
            |at| {
                let mut v = fixture(at);
                v["nodes"][0]["has_children"] = json!(true);
                v["nodes"][1]["members"] = json!(["24384_24800"]);
                v["nodes"].as_array_mut().unwrap().push(json!({
                    "refno":"24384_24800","parent":"24384_24776","noun":"BOX",
                    "unit":"24384_24776","members":[],"has_children":false
                }));
                Ok(v)
            },
        )
    };
    let manifest = "node/history-manifest";
    let tree = "node/history-tree";
    let parent = "refno=24384/22399&sesno=727&revision=v1";
    let own = format!("{parent}&scope=self");
    let list = read(manifest, &own).unwrap();
    assert_eq!(list["scope"], "self");
    assert_eq!(list["exists"], true);
    assert_eq!(list["total"], 0);
    assert_eq!(list["units"], json!([]));
    let page = read(tree, &own).unwrap();
    assert_eq!(page["scope"], "self");
    assert_eq!(page["total"], 1);
    assert_eq!(page["total_changes"], 0);
    assert_eq!(page["nodes"][0]["has_children"], false);
    assert_eq!(page["nodes"][0]["refno"], "24384_22399");
    assert_eq!(page["previous"], 726);
    assert_eq!(
        read(tree, &format!("{own}&parent_refno=24384/22399")).unwrap()["total"],
        0
    );
    for id in ["24384_24776", "24384_24800"] {
        let arg = format!("refno={id}&sesno=727&revision=v1&scope=self");
        let m = read(manifest, &arg).unwrap();
        assert_eq!(m["total"], 1);
        assert_eq!(m["units"][0]["unit_refno"], "24384_24776");
        let t = read(tree, &arg).unwrap();
        assert_eq!(t["total"], 1);
        assert_eq!(t["nodes"][0]["unit"], "24384_24776");
        assert_eq!(t["nodes"][0]["refno"], id);
        assert_eq!(t["nodes"][0]["has_children"], false);
        assert!(t["nodes"][0]["parent"].is_null());
    }
    for route in [manifest, tree] {
        let all = read(route, parent).unwrap();
        assert_eq!(all["scope"], "subtree");
        assert_eq!(
            all,
            read(route, &format!("{parent}&scope=subtree")).unwrap()
        );
        assert_eq!(
            read(route, &format!("{parent}&scope=bad"))
                .unwrap_err()
                .code,
            "INVALID_FIELD"
        );
        assert_eq!(
            read(route, &format!("{own}&offset=2")).unwrap_err().code,
            "INVALID_PAGE"
        );
    }
    assert_eq!(read(tree, parent).unwrap()["total"], 3);
    assert_eq!(read(manifest, parent).unwrap()["total"], 1);
}

#[test]
fn self_scope_does_not_require_descendant_records_for_a_container() {
    for route in ["node/history-tree", "node/history-manifest"] {
        let row = query(
            8000,
            "v1",
            &[724, 726, 727],
            route,
            &params("refno=24384/22399&sesno=727&revision=v1&scope=self"),
            |at| {
                let mut f = fixture(at);
                f["nodes"][0]["members"] = json!(["24384_777"]);
                Ok(f)
            },
        )
        .unwrap();
        assert_eq!(row["scope"], "self");
    }
}

#[test]
fn self_scope_reads_unit_membership_at_the_requested_save() {
    let read = |at: u32, base: u32| {
        let p = format!("refno=24384/24800&sesno={at}&base_sesno={base}&revision=v1&scope=self");
        query(8000, "v1", &[724, 726, 727], "node/history-manifest", &params(&p), |n| {
            let mut v = fixture(n);
            v["nodes"].as_array_mut().unwrap().push(json!({
                "refno":"24384_24777","parent":"24384_22399","noun":"EQUI","unit":"24384_24777","members":[]
            }));
            v["units"].as_array_mut().unwrap().push(json!({
                "unit_refno":"24384_24777","noun":"EQUI","owner":"24384_22399","geometry":{"geometryKey":"moved"}
            }));
            if n != 724 {
                let unit = if n == 727 { "24384_24777" } else { "24384_24776" };
                v["nodes"].as_array_mut().unwrap().push(json!({
                    "refno":"24384_24800","parent":unit,"noun":"BOX","unit":unit,"members":[]
                }));
            }
            Ok(v)
        }).unwrap()
    };
    assert_eq!(read(724, 727)["total"], 0);
    let before = read(726, 727);
    let after = read(727, 726);
    assert_eq!(before["units"][0]["unit_refno"], "24384_24776");
    assert_eq!(after["units"][0]["unit_refno"], "24384_24777");
    assert_eq!(before["units"][0]["reuse_base"], false);
    assert_eq!(after["units"][0]["reuse_base"], false);
}
