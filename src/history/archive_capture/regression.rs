use super::query;
use super::tests::{fixture, params};
use serde_json::{Value, json};

#[test]
fn diff_removed_last_unit() {
    let out = query(8000, "v1", &[724,726], "node/diff-summary",
        &params("refno=24384/22399&scope=subtree&a=724&b=726"), |at| {
        let mut f=fixture(at);
        if at==726 {
            f["nodes"].as_array_mut().unwrap().pop();
            f["nodes"][0]["members"]=json!([]);
            f["units"]=json!([]);
            f["attributes"].as_object_mut().unwrap().remove("24384_24776");
            f["changes"]=json!([{"refno":"24384_24776","noun":"EQUI","name":"B","before_path":["24384_24776","24384_22399"],"after_path":[],"before_unit":"24384_24776","after_unit":null,"before_owner":"24384_22399","after_owner":null,"kind":"deleted","impact":"tombstone","attributes":[],"delta":[]}]);
        }
        Ok(f)
    }).unwrap();

    assert_eq!(out["units"]["changed"], 1);
    assert_eq!(out["units"]["total"], 1);
}

#[test]
fn diff_ancestor_move() {
    let get = |route: &str, arg: &str| {
        query(8000,"v1",&[724,726],route,&params(arg),|at| {
        let mut f=fixture(at);
        f["nodes"][0]["members"]=json!(["24384_321"]);
        f["nodes"][1]["parent"]=json!("24384_321");
        f["nodes"].as_array_mut().unwrap().push(json!({"refno":"24384_321","unit":null,"parent":"24384_22399","noun":"ZONE","members":["24384_24776"]}));
        f["units"][0]["owner"]=json!("24384_321");
        f["attributes"]["24384_321"]=json!([{"name":"POS","value_type":"REAL","display":if at==724{"0"}else{"500"},"is_unset":false,"value":if at==724{0}else{500}}]);
        if at==726 {
            f["units"][0]["geometry"]["geometryKey"]=json!("mesh-500");
            f["changes"]=json!([{"refno":"24384_321","noun":"ZONE","before_path":["24384_321","24384_22399"],"after_path":["24384_321","24384_22399"],"before_unit":null,"after_unit":null,"kind":"modified","impact":"placement","attributes":["POS"],"delta":[]}]);
        }
        Ok(f)
    }).unwrap()
    };
    let m = get(
        "node/history-manifest",
        "refno=24384/22399&scope=subtree&sesno=726&base_sesno=724&revision=v1",
    );
    let s = get(
        "node/diff-summary",
        "refno=24384/22399&scope=subtree&a=724&b=726",
    );

    assert_eq!(m["units"][0]["reuse_base"], false);
    assert_eq!(s["units"]["changed"], 1);
}

fn foreign_fixture(at: u32) -> Value {
    let mut v = fixture(at);
    v["sources"]["7998"] = json!({"dbnum":7998,"sesno":25,"revision":"original"});
    if at == 724 {
        v["nodes"][0]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!("24382_17"));
        v["nodes"].as_array_mut().unwrap().push(json!({"refno":"24382_17","source_dbnum":7998,"noun":"EQUI","name":"foreign","parent":"24384_22399","unit":"24382_17","members":[]}));
        v["units"].as_array_mut().unwrap().push(json!({"unit_refno":"24382_17","source_dbnum":7998,"noun":"EQUI","owner":"24384_22399","geometry":{"unit_refno":"24382_17","dbnum":7998,"sesno":25,"instances":[],"tubes":[],"stats":{"failed":0},"geometryKey":"foreign-25"}}));
        v["attributes"]["24382_17"] = json!([]);
        v["changes"].as_array_mut().unwrap().push(json!({"refno":"24382_17","source_dbnum":7998,"noun":"EQUI","name":"foreign","before_path":[],"after_path":["24382_17","24384_22399"],"before_unit":null,"after_unit":"24382_17","before_owner":null,"after_owner":"24384_22399","kind":"added","impact":"delivery","attributes":[],"delta":[]}));
    }
    v
}
#[test]
fn foreign_geometry() {
    let get = |path: &str, p: &str| {
        query(8000, "v1", &[724, 726], path, &params(p), |n| {
            Ok(foreign_fixture(n))
        })
    };
    let m = get(
        "node/history-manifest",
        "refno=24384/22399&sesno=724&revision=v1",
    )
    .unwrap();
    assert_eq!(m["sources"]["7998"]["sesno"], 25);
    assert_eq!(m["units"][1]["source_dbnum"], 7998);
    let r = get(
        "model/history/geometry",
        "archive_dbnum=8000&unit_refno=24382/17&dbnum=7998&sesno=25&manifest_revision=v1",
    );

    assert_eq!(r.unwrap()["geometryKey"], "foreign-25");
}

#[test]
fn foreign_real_second_page() {
    let fetch = |p: &str| {
        query(8000, "v1", &[724, 726], "node/versions", &params(p), |n| {
            let mut v = foreign_fixture(724);
            if n == 726 {
                v["sesno"] = json!(726);
                v["previous"] = json!(724);
                v["sources"]["7998"]["sesno"] = json!(26);
                v["units"][1]["geometry"]["sesno"] = json!(26);
                v["units"][1]["geometry"]["geometryKey"] = json!("foreign-26");
                v["changes"] = json!([{"refno":"24382_17","source_dbnum":7998,"noun":"EQUI","name":"foreign","before_path":["24382_17","24384_22399"],"after_path":["24382_17","24384_22399"],"before_unit":"24382_17","after_unit":"24382_17","before_owner":"24384_22399","after_owner":"24384_22399","kind":"modified","impact":"placement","attributes":["POS"],"delta":[]}]);
            }
            Ok(v)
        })
    };
    let req = "archive_dbnum=8000&dbnum=7998&refno=24382/17&scope=subtree&limit=1";
    let first = fetch(req).unwrap();
    assert_eq!(first["truncated"], true);
    assert_eq!(first["versions"][0]["sesno"], 25);
    assert_eq!(first["versions"][0]["archive_sesno"], 724);
    assert_eq!(first["file_latest_sesno"], 26);
    let next = fetch(&format!("{req}&since_sesno=25"));

    assert_eq!(next.unwrap()["versions"][0]["sesno"], 26);
}

#[test]
fn foreign_repeated_member_requires_verified_anchor() {
    let query_at = |anchor: &str| {
        query(
            8000,
            "v1",
            &[724, 726],
            "model/history/geometry",
            &params(&format!(
                "archive_dbnum=8000&dbnum=7998&unit_refno=24382/17&sesno=25&manifest_revision=v1{anchor}"
            )),
            |n| {
                let mut row = foreign_fixture(724);
                if n == 726 {
                    row["sesno"] = json!(726);
                    row["previous"] = json!(724);
                    row["units"][1]["geometry"]["geometryKey"] = json!("other");
                }
                Ok(row)
            },
        )
    };
    assert_eq!(query_at("").unwrap_err().code, "HISTORY_INCOMPLETE");
    assert_eq!(
        query_at("&archive_sesno=724").unwrap()["geometryKey"],
        "foreign-25"
    );
    assert_eq!(
        query_at("&archive_sesno=726").unwrap()["geometryKey"],
        "other"
    );
    assert_eq!(
        query_at("&archive_sesno=725").unwrap_err().code,
        "SESSION_NOT_FOUND"
    );
    let err = query(
        8000,
        "v1",
        &[724, 726],
        "element/attributes-at",
        &params("dbnum=7998&refno=24382/17&sesno=26&archive_sesno=724"),
        |at| Ok(foreign_fixture(at)),
    )
    .unwrap_err();
    assert_eq!(err.code, "SOURCE_CHANGED");
}

#[test]
fn foreign_drill_uses_source_previous_and_keeps_the_primary_anchor() {
    let tree = query(
        8000,
        "v1",
        &[724, 726],
        "node/history-tree",
        &params("dbnum=7998&refno=24382/17&sesno=26&archive_sesno=726&revision=v1"),
        |at| {
            let mut v = foreign_fixture(724);
            if at == 726 {
                v["sesno"] = json!(726);
                v["previous"] = json!(724);
                v["previous_sources"] = v["sources"].clone();
                v["sources"]["7998"]["sesno"] = json!(26);
            }
            Ok(v)
        },
    )
    .unwrap();
    assert_eq!(tree["previous"], 25);
    assert_eq!(tree["archive_previous"], 724);
    assert_eq!(tree["sources"]["7998"]["archive_sesno"], 726);
    assert_eq!(tree["previous_sources"]["7998"]["archive_sesno"], 724);
}

#[test]
fn resolve_default_tracks_self_not_descendants() {
    use super::tests::{fixture, params};
    let resolve = |scope: &str| {
        let s = format!("refno=24384_22399&at=2026-10-25T13:48:27Z{scope}");
        super::query(
            8000,
            "x",
            &[724, 726, 727],
            "node/versions/resolve",
            &params(&s),
            |n| Ok(fixture(n)),
        )
        .unwrap()["sesno"]
            .clone()
    };
    assert_eq!(resolve(""), 724);
    assert_eq!(resolve("&scope=self"), 724);
    assert_eq!(resolve("&scope=subtree"), 727);
}

#[test]
fn proof_requires_primary_and_foreign_correspondence() {
    use serde_json::json;
    let id = "a".repeat(64);
    let mut frame = json!({"dbnum":8000,"sesno":5,"comparison_schema":2,"generator":"build",
        "source_identity":id,"sources":{"7998":{"dbnum":7998,"sesno":2}},
        "snapshot":{"primary":8000,"at":5,"generator":"build","unit_types":["EQUI"],
        "dict_order":[5100],"inputs":{"8000":{"kind":"DESI","session":5,"identity":id},
            "5100":{"kind":"DICT","session":3,"identity":id},"7998":{"kind":"DESI","session":2,"identity":id}}}});
    super::validate_proof(&frame).unwrap();
    for field in [
        "at",
        "primary",
        "generator",
        "dict_order",
        "inputs",
        "unit_types",
    ] {
        let mut broken = frame.clone();
        broken["snapshot"].as_object_mut().unwrap().remove(field);
        assert!(super::validate_proof(&broken).is_err(), "{field}");
    }
    frame["sources"]["7998"]["sesno"] = json!(4);
    assert!(super::validate_proof(&frame).is_err());
}

#[test]
fn wrong_anchor_role_is_rejected_before_loading() {
    for (route, args) in [
        ("node/history-manifest", "sesno=25&archive_base_sesno=724"),
        ("node/history-tree","sesno=25&archive_a=724"),
        ("element/attributes-at","sesno=25&archive_b=724"),
        ("node/diff-summary","a=25&b=26&archive_sesno=724"),
        ("element/attribute-diff","a=25&b=26&archive_base_sesno=724"),
    ] {
        let req = params(&format!("archive_dbnum=8000&dbnum=7998&refno=24382/17&{args}"));
        let result=query(8000,"v1",&[724,726],route,&req, |_| panic!("unexpected load for {route}"));
        assert!(result.is_err(),"{route}");
    }
}
