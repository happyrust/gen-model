//! Read-only acceptance on a prepared pair of isolated AMS databases.
//! Environment variables describe a copy/delete transfer, with different
//! identities and independent clocks on each side.
use aios_database::e3d_direct::element_attributes::ElementAttributeProvider;
use aios_database::history::{
    cancel::CancelToken,
    historical_model::source_service,
    history_manifest::manifest,
    history_tree::{ChangeKind, PageRequest, history_tree, tree_page},
    node_diff_summary::DiffScope,
    node_versions::node_versions_with_attributes,
    realtime::{
        RealtimeHistoryRequest, RealtimeOutcome, RealtimeQueryParams,
        query::query_manifest_geometry,
    },
};
use aios_database::model::service::parse_refno;
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::{ReadOnlyEngine, RefNo, engine::ScanTier};
use serde_json::json;
use std::path::PathBuf;
fn key(r: RefNo) -> String {
    format!("{}_{}", r.word0, r.word1)
}
#[test]
#[ignore = "requires two real AMS transfer histories and the fixture description"]
fn isolated_ams_transfer() {
    aios_database::init_host_bridges();
    let dir = PathBuf::from(std::env::var_os("REPLAY_EVIDENCE").unwrap());
    let input: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("migration.json")).unwrap()).unwrap();
    let svc = source_service().unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(67108864)
        .enable_all()
        .build()
        .unwrap();
    let provider = ElementAttributeProvider::new("AvevaMarineSample", "/ALL");
    let attributes = runtime.block_on(provider.get()).unwrap();
    let mut output = vec![];
    let mut coords = vec![];
    let mut intervals = vec![];
    let mut identities = std::collections::HashSet::new();
    for side in ["source", "destination"] {
        let info = &input[side];
        let field = |k: &str| info[k].as_u64().unwrap() as u32;
        let db = field("db");
        let node = |k: &str| parse_refno(info[k].as_str().unwrap()).unwrap();
        let (root, zone, unit, leaf) = (node("root"), node("zone"), node("unit"), node("leaf"));
        assert_eq!(root.dbno(), db);
        assert_eq!(unit.dbno(), db);
        assert!(identities.insert((db, key(unit))));
        let file = svc.source_file(db).unwrap();
        let chain = session_chain(file).unwrap();
        let stamp = |n: u32| {
            chain
                .iter()
                .find(|s| s.sesno == n)
                .unwrap()
                .local_time()
                .unwrap()
        };
        let (empty, added, removed) = (field("empty"), field("added"), field("removed"));
        assert!(stamp(empty) < stamp(added) && stamp(added) < stamp(removed));
        intervals.push((stamp(added), stamp(removed)));
        let table = node_versions_with_attributes(
            db,
            root,
            DiffScope::Subtree,
            Some(empty),
            Some(5000),
            Some(&attributes),
        )
        .unwrap();
        assert!(!table.truncated);
        for (at, kind) in [(added, ChangeKind::Added), (removed, ChangeKind::Deleted)] {
            let keys = &table
                .versions
                .iter()
                .find(|s| s.sesno == at)
                .unwrap()
                .records
                .as_ref()
                .unwrap()
                .change_keys;
            assert!(keys.iter().any(|k| k.refno == key(unit) && k.kind == kind));
            assert!(keys.iter().any(|k| k.refno == key(leaf) && k.kind == kind));
        }
        let mut revision = None;
        let mut previous = None;
        for at in [empty, added, removed, added, empty] {
            let m = manifest(db, root, at, revision.as_deref(), 0, 2, previous).unwrap();
            assert!(m.exists && m.complete && m.next_offset.is_none());
            assert_eq!(m.total, usize::from(at == added));
            let tree = history_tree(db, root, at, m.revision.clone(), &attributes).unwrap();
            let mut raw = ReadOnlyEngine::open_at(file, at).unwrap();
            let mut rows = vec![];
            for e in raw.scan_elements(ScanTier::Header).unwrap() {
                let e = e.unwrap();
                if [root, zone, unit, leaf].contains(&e.refno) {
                    rows.push((e.refno, e.owner))
                }
            }
            assert_eq!(tree.nodes.len(), rows.len());
            for (r, o) in rows {
                let n = tree.nodes.iter().find(|n| n.refno == key(r)).unwrap();
                if r != root {
                    assert_eq!(n.parent, Some(key(o)));
                }
            }
            let mut offset = Some(0);
            let mut all = vec![];
            let mut changes = vec![];
            while let Some(pos) = offset {
                let p = tree_page(
                    db,
                    root,
                    at,
                    m.revision.clone(),
                    &attributes,
                    PageRequest {
                        limit: 1,
                        offset: pos,
                        parent: None,
                    },
                )
                .unwrap();
                assert_eq!(p.revision, m.revision);
                all.extend(p.nodes.into_iter().map(|n| n.refno));
                changes.extend(p.changes.into_iter().map(|c| (c.refno, c.kind)));
                offset = p.page.unwrap().next_offset;
            }
            assert_eq!(
                all,
                tree.nodes
                    .iter()
                    .map(|n| n.refno.clone())
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                changes,
                tree.changes
                    .iter()
                    .map(|n| (n.refno.clone(), n.kind))
                    .collect::<Vec<_>>()
            );
            if at == added || at == removed {
                let kind = if at == added {
                    ChangeKind::Added
                } else {
                    ChangeKind::Deleted
                };
                assert!(changes.contains(&(key(unit), kind)));
                assert!(changes.contains(&(key(leaf), kind)));
                if at == removed {
                    assert_eq!(tree.previous, Some(added));
                    assert_eq!(
                        tree.changes
                            .iter()
                            .find(|c| c.refno == key(unit))
                            .unwrap()
                            .before_owner,
                        Some(key(zone))
                    );
                    assert!(!all.contains(&key(leaf)));
                }
            }
            if at == added {
                assert_eq!(m.units[0].unit_refno, key(unit));
                assert_eq!(m.units[0].owner, Some(key(zone)));
                assert!(!m.units[0].reuse_base);
                let req = RealtimeHistoryRequest {
                    params: RealtimeQueryParams {
                        dbnum: Some(db.to_string()),
                        unit_refno: Some(key(unit)),
                        sesno: Some(at.to_string()),
                        time: None,
                    },
                    if_none_match: vec![],
                };
                let res = runtime
                    .block_on(query_manifest_geometry(
                        req,
                        CancelToken::new(),
                        m.revision.clone(),
                    ))
                    .unwrap();
                let RealtimeOutcome::Body(body) = res else {
                    panic!("missing geometry")
                };
                let body: serde_json::Value = serde_json::from_slice(&body.body).unwrap();
                let instances = body["instances"].as_array().unwrap();
                assert!(!instances.is_empty(), "empty geometry for {side}");
                let instance = instances
                    .iter()
                    .find(|i| {
                        i["source_refno"]
                            .as_str()
                            .unwrap_or_default()
                            .replace('/', "_")
                            == key(leaf)
                    })
                    .unwrap();
                coords.push(instance.clone());
                std::fs::write(
                    dir.join(format!("geometry-{db}.json")),
                    serde_json::to_vec_pretty(&body).unwrap(),
                )
                .unwrap();
            }
            std::fs::write(
                dir.join(format!("tree-{db}-{at}.json")),
                serde_json::to_vec(&tree).unwrap(),
            )
            .unwrap();
            output.push(json!({"db":db,"side":side,"at":at,"time":stamp(at).to_rfc3339(),"previous":tree.previous,"nodes":all,"units":m.total,"changes":changes}));
            previous = Some(at);
            revision = Some(m.revision);
        }
        assert_eq!(
            manifest(db, root, added, Some("stale"), 0, 1, None)
                .unwrap_err()
                .code,
            "SOURCE_CHANGED"
        );
    }
    assert_eq!(
        intervals[0].1, intervals[1].0,
        "the two halves need an explicit common transfer instant"
    );
    assert_eq!(coords.len(), 4);
    assert_eq!(coords[0], coords[1]);
    assert_eq!(coords[2], coords[3]);
    for geometry_field in [
        "generic",
        "mesh_id",
        "world_bounds",
        "world_transform",
        "local_bounds",
        "local_transform",
    ] {
        assert!(!coords[0][geometry_field].is_null());
        assert_eq!(
            coords[0][geometry_field], coords[2][geometry_field],
            "changed {geometry_field}"
        );
    }
    assert_eq!(coords[0]["source_refno"], input["copied_from"]);
    assert_eq!(coords[2]["source_refno"], input["destination"]["leaf"]);
    assert_ne!(coords[0]["source_refno"], coords[2]["source_refno"]);
    let size: [f64; 3] =
        serde_json::from_value(coords[0]["local_transform"]["scale"].clone()).unwrap();
    assert_eq!(size, [1700., 900., 410.]);
    assert_ne!(input["source"]["db"], input["destination"]["db"]);
    std::fs::write(
        dir.join("transfer-audit.json"),
        serde_json::to_vec_pretty(&output).unwrap(),
    )
    .unwrap();
    println!("Verified original AMS records, both transfer halves, delete and rewind");
}
