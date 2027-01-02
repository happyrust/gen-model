use super::catalog::{Catalog, Schema, compare};
use super::*;

fn schema(name: &str) -> Schema {
    Schema {
        name: name.into(),
        kind: db_table_kind::NORMAL.into(),
        inspected: true,
        plain: true,
        ..Default::default()
    }
}

fn catalog(names: &[&str]) -> Catalog {
    Catalog {
        tables: names
            .iter()
            .map(|name| (name.to_string(), schema(name)))
            .collect(),
        ..Default::default()
    }
}

#[test]
fn protect_e3d_and_site_state_but_keep_delivery_business_and_diagnostic_data() {
    let forbidden = [
        "pe",
        "pe_owner",
        "BRAN",
        "PIPE",
        "ATT_UDA",
        "USER",
        "TEAM",
        "source_noun",
        "target_noun",
        "ses",
        "ref_rev",
        "inst_info",
        "inst_geo",
        "inst_relate",
        "tubi_relate",
        "aabb",
        "trans",
        "world_trans",
        "geo_relate",
        "room_relate",
        "pbs_owner",
        "storage_version",
        "surreal_schema_meta",
        "dbnum_watermark",
        "queue_control",
        "model_publish_fragment",
        "increment_update_attempt",
        "root_dependency",
        "legacy_stage_temp",
        "legacy_export_cursor",
        "side_effect_pending",
    ];
    let business = [
        "review_tasks",
        "custom_records",
        "datacenter_version",
        "datacenter_delete",
        "rvm_check_detail",
        "rvm_check_log",
        "USER_NOTES",
    ];
    let manual = ["parse_error", "geom_error"];
    let names: Vec<_> = forbidden
        .into_iter()
        .chain(business)
        .chain(manual)
        .collect();
    let mut src = catalog(&names);
    let mut dst = catalog(&["target_only"]);
    src.nouns.insert("source_noun".into());
    dst.nouns.insert("target_noun".into());
    src.counts.insert("review_tasks".into(), 0);
    let plan = compare(&src, &dst);
    for row in &plan.rows {
        let name = row.name.as_str();
        assert_eq!(row.selected, business.contains(&name), "{name}");
        assert_eq!(
            row.eligible,
            business.contains(&name) || manual.contains(&name),
            "{name}"
        );
        assert_eq!(plan.eligible.contains_key(name), row.eligible);
        if manual.contains(&name) {
            assert!(row.reason.contains("健康"));
        }
    }
    assert_eq!(plan.rows.len(), names.len() + 1);
    assert_eq!(plan.eligible["review_tasks"].count, Some(0));
    assert_eq!(plan.eligible["custom_records"].count, None);
    let mut uncertain = catalog(&["A_B12", "long_business_table"]);
    uncertain.nouns_unknown = true;
    let plan = compare(&uncertain, &dst);
    assert!(!plan.eligible.contains_key("A_B12"));
    assert!(plan.eligible.contains_key("long_business_table"));
}

#[test]
fn missing_or_incompatible_schemas_cannot_be_selected() {
    let mut src = catalog(&[
        "plain",
        "full",
        "relation",
        "view",
        "fields",
        "unique",
        "index",
        "event",
        "drop",
        "unknown",
        "changefeed",
    ]);
    let mut dst = catalog(&["fields", "unique", "index", "event", "drop", "unknown"]);
    src.tables.get_mut("full").unwrap().full = true;
    src.tables.get_mut("relation").unwrap().kind = db_table_kind::RELATION.into();
    src.tables.get_mut("view").unwrap().kind = db_table_kind::VIEW.into();
    src.tables
        .get_mut("fields")
        .unwrap()
        .fields
        .insert("title".into(), "TYPE int".into());
    dst.tables
        .get_mut("fields")
        .unwrap()
        .fields
        .insert("title".into(), "TYPE string".into());
    src.tables
        .get_mut("unique")
        .unwrap()
        .indexes
        .insert("id_uniq".into(), "FIELDS y UNIQUE".into());
    dst.tables
        .get_mut("index")
        .unwrap()
        .indexes
        .insert("idx".into(), "FIELDS x".into());
    dst.tables.get_mut("event").unwrap().events = true;
    dst.tables.get_mut("drop").unwrap().drop_writes = true;
    dst.tables.get_mut("unknown").unwrap().inspected = false;
    src.tables.get_mut("changefeed").unwrap().plain = false;
    let plan = compare(&src, &dst);
    assert_eq!(
        plan.eligible.keys().collect::<Vec<_>>(),
        ["full", "index", "plain"]
    );
    let row = |name: &str| plan.rows.iter().find(|r| r.name == name).unwrap();
    assert_eq!(row("fields").fields, ["title"]);
    assert_eq!(row("unique").indexes, ["id_uniq"]);
    assert_eq!(row("index").indexes, ["idx"]);
    assert!(row("plain").target.is_none());
    assert_eq!(row("index").target.as_ref().unwrap().count, None);
}

#[test]
fn sessions_require_the_same_peer_and_authorization_and_expire_when_idle() {
    let sessions = Sessions::default();
    let local = SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0));
    let mut req = Request {
        method: "POST".into(),
        path: String::new(),
        raw_path: String::new(),
        site: None,
        query: vec![],
        body: vec![],
        peer: local,
        local,
        headers: vec![("Authorization".into(), nonce().unwrap())],
    };
    let key = nonce().unwrap();
    let conn = Arc::new(Connection {
        source: Source::Sample,
        destination: Destination {
            addr: String::new(),
            ns: String::new(),
            db: String::new(),
        },
    });
    sessions.lock().insert(
        key.clone(),
        Session {
            owner: owner(&req),
            peer: local.ip(),
            touched: Instant::now(),
            conn,
            plan: None,
        },
    );
    let access = |r: &Request| sessions.access(r, &key, |_| ()).is_ok();
    assert!(access(&req));
    req.peer.set_ip(std::net::Ipv6Addr::LOCALHOST.into());
    assert!(!access(&req));
    req.peer = local;
    let original = std::mem::replace(&mut req.headers[0].1, nonce().unwrap());
    assert!(!access(&req));
    req.headers[0].1 = original;
    assert!(access(&req));
    sessions.lock().get_mut(&key).unwrap().touched = Instant::now() - IDLE;
    assert!(!access(&req));
    assert!(sessions.lock().is_empty());
}
