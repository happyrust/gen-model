// This integration check only reads a user-provided, isolated AMS copy.
#[test]
#[ignore = "requires the AMS engineering files and schema"]
fn ams_replay_reference() {
    use aios_database::history::cancel::CancelToken;
    use aios_database::history::history_manifest::manifest;
    use aios_database::history::node_diff_summary::DiffScope;
    use aios_database::history::node_versions::node_versions;
    use aios_database::history::realtime::query::query_manifest_geometry;
    use aios_database::history::realtime::{
        RealtimeHistoryRequest, RealtimeOutcome, RealtimeQueryParams,
    };
    use aios_database::model::service::parse_refno;
    aios_database::init_host_bridges();
    let root = parse_refno("24384/22399").unwrap();
    let table = node_versions(8000, root, DiffScope::Subtree, None, Some(5000)).unwrap();
    assert!(!table.truncated);
    println!("AMS table {}", table.versions.len());
    let m = manifest(8000, root, 643, None, 0, 1000, None).unwrap();
    println!("manifest {} units {}", m.sesno, m.total);
    let b = manifest(8000, root, 645, Some(&m.revision), 0, 1000, Some(643)).unwrap();
    assert!(m.units.iter().any(|u| u.unit_refno == "24384_26496"));
    assert!(!b.units.iter().any(|u| u.unit_refno == "24384_26496"));
    assert!(manifest(8000, root, 645, Some("stale"), 0, 1000, None).is_err());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(67108864)
        .enable_all()
        .build()
        .unwrap();
    let req = RealtimeHistoryRequest {
        params: RealtimeQueryParams {
            dbnum: Some("8000".into()),
            unit_refno: Some("24384_23257".into()),
            sesno: Some("643".into()),
            time: None,
        },
        if_none_match: vec![],
    };
    let result = runtime
        .block_on(query_manifest_geometry(req, CancelToken::new(), m.revision))
        .unwrap();
    assert!(matches!(result, RealtimeOutcome::Body(_)));
}

// An opt-in capture of real immutable inputs used by the WebGL replay and
// benchmark. No synthetic instances or current-model lookups are involved.
#[test]
#[ignore = "requires isolated AMS and REPLAY_EVIDENCE"]
fn ams_capture_frames() {
    use aios_database::e3d_direct::element_attributes::ElementAttributeProvider;
    use aios_database::history::cancel::CancelToken;
    use aios_database::history::history_manifest::manifest;
    use aios_database::history::history_tree::history_tree;
    use aios_database::history::node_diff_summary::DiffScope;
    use aios_database::history::node_versions::node_versions_with_attributes;
    use aios_database::history::realtime::query::query_manifest_geometry;
    use aios_database::history::realtime::{
        RealtimeHistoryRequest, RealtimeOutcome, RealtimeQueryParams,
    };
    use aios_database::model::service::parse_refno;
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::Instant;
    let dir = std::path::PathBuf::from(std::env::var_os("REPLAY_EVIDENCE").unwrap());
    assert!(dir.is_absolute() && dir.is_dir());
    let node = std::env::var("AMS_REPLAY_NODE").unwrap_or_else(|_| "24384/22399".into());
    let root = parse_refno(&node).unwrap();
    aios_database::init_host_bridges();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(67108864)
        .enable_all()
        .build()
        .unwrap();
    let provider = ElementAttributeProvider::new("AvevaMarineSample", "/ALL");
    let attributes = runtime.block_on(provider.get()).unwrap();
    let table = node_versions_with_attributes(
        8000,
        root,
        DiffScope::Subtree,
        None,
        Some(5000),
        Some(&attributes),
    )
    .unwrap();
    assert!(!table.truncated);
    fs::write(
        dir.join("versions.json"),
        serde_json::to_vec(&table).unwrap(),
    )
    .unwrap();
    let sessions: Vec<u32> = match std::env::var("AMS_REPLAY_SESSIONS") {
        Ok(csv) => csv.split(',').map(|s| s.parse::<u32>().unwrap()).collect(),
        Err(_) => table.versions.iter().map(|v| v.sesno).collect(),
    };
    let mut previous = None;
    let strategy = std::env::var("AMS_REPLAY_STRATEGY").unwrap_or_default();
    assert!(
        matches!(strategy.as_str(), "" | "direct" | "fixed"),
        "unknown replay strategy"
    );
    let mut revision = None;
    let mut failures = 0;
    let mut objects: BTreeMap<String, String> = BTreeMap::new();
    for (ordinal, sesno) in sessions.into_iter().enumerate() {
        let started = Instant::now();
        let m = manifest(8000, root, sesno, revision.as_deref(), 0, 5000, previous).unwrap();
        assert!(m.next_offset.is_none() && m.complete);
        fs::write(
            dir.join(format!("manifest-{sesno}.json")),
            serde_json::to_vec(&m).unwrap(),
        )
        .unwrap();
        let tree_start = Instant::now();
        let tree = history_tree(8000, root, sesno, m.revision.clone(), &attributes).unwrap();
        fs::write(
            dir.join(format!("tree-{sesno}.json")),
            serde_json::to_vec(&tree).unwrap(),
        )
        .unwrap();
        revision = Some(m.revision.clone());
        let manifest_ms = started.elapsed().as_millis();
        let tree_ms = tree_start.elapsed().as_millis();
        let mut next = BTreeMap::new();
        let mut jobs = Vec::new();
        for u in &m.units {
            if u.reuse_base {
                if let Some(key) = objects.get(&u.unit_refno) {
                    next.insert(u.unit_refno.clone(), key.clone());
                    continue;
                }
            }
            jobs.push(u.unit_refno.clone());
        }
        let mut errors = Vec::new();
        let mut bytes = 0;
        if std::env::var_os("AMS_MANIFEST_ONLY").is_none() {
            for group in jobs.chunks(4) {
                let mut handles = vec![];
                for unit in group {
                    let req = RealtimeHistoryRequest {
                        params: RealtimeQueryParams {
                            dbnum: Some("8000".into()),
                            unit_refno: Some(unit.clone()),
                            sesno: Some(sesno.to_string()),
                            time: None,
                        },
                        if_none_match: vec![],
                    };
                    handles.push((
                        unit,
                        runtime.spawn(query_manifest_geometry(
                            req,
                            CancelToken::new(),
                            m.revision.clone(),
                        )),
                    ));
                }
                for (unit, handle) in handles {
                    match runtime.block_on(handle).unwrap() {
                        Ok(RealtimeOutcome::Body(body)) => {
                            let key =
                                format!("{}-{}.json", unit, body.geometry_key.replace(':', "_"));
                            let file = dir.join(&key);
                            if !file.exists() {
                                fs::write(file, &body.body).unwrap();
                            }
                            bytes += body.body.len();
                            next.insert(unit.clone(), key);
                        }
                        Err(error) => {
                            errors.push(format!("{unit} {error}"));
                        }
                        Ok(_) => panic!("unexpected 304/busy"),
                    }
                }
            }
            fs::write(
                dir.join(format!("objects-{sesno}.json")),
                serde_json::to_vec(&next).unwrap(),
            )
            .unwrap();
        }
        failures += errors.len();
        assert_eq!(m.reuse_stats.reasons.values().sum::<usize>(), m.total);
        if strategy == "direct" {
            assert_eq!(jobs.len(), m.total);
        }
        let stats = serde_json::json!({
            "sesno":sesno, "units":m.total, "queries":jobs.len(), "reused":m.total-jobs.len(),
            "ms":started.elapsed().as_millis(), "manifest_ms":manifest_ms, "tree_ms":tree_ms,
            "reuse_stats":m.reuse_stats, "bytes":bytes, "errors":errors
        });
        fs::write(dir.join(format!("stats-{sesno}.json")), stats.to_string()).unwrap();
        // A reverse seek revisits the same save from a different base.
        fs::write(
            dir.join(format!("step-{ordinal:05}.json")),
            serde_json::to_vec(&serde_json::json!({
                "from": previous, "stats": stats, "objects": next,
            }))
            .unwrap(),
        )
        .unwrap();
        println!("REPLAY {stats}");
        match strategy.as_str() {
            "direct" => {}
            "fixed" if previous.is_some() => {}
            _ => {
                previous = Some(sesno);
                objects = next;
            }
        }
    }
    assert_eq!(failures, 0);
}
