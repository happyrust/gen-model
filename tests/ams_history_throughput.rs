//! Read-only cold-process benchmark. Keep input selection and the reference
//! payloads identical across builds. Output is for the local test run only.
use aios_database::{
    e3d_direct::element_attributes::ElementAttributeProvider,
    history::{
        cancel::CancelToken,
        historical_model::source_service,
        history_manifest::manifest,
        node_diff_summary::DiffScope,
        node_versions::node_versions_with_attributes,
        realtime::{
            RealtimeHistoryRequest, RealtimeOutcome, RealtimeQueryParams,
            query::{BatchOutcome, query_manifest_geometry, query_manifest_geometry_batch},
        },
    },
};
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::RefNo;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Instant};

#[test]
#[ignore = "requires isolated AMS, schema and REPLAY_EVIDENCE"]
fn history_throughput() {
    let dir = PathBuf::from(std::env::var_os("REPLAY_EVIDENCE").unwrap());
    assert!(dir.is_absolute() && dir.is_dir());
    aios_database::init_host_bridges();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(67108864)
        .enable_all()
        .build()
        .unwrap();
    let svc = source_service().unwrap();
    let provider = ElementAttributeProvider::new("AvevaMarineSample", "/ALL");
    let attrs = rt.block_on(provider.get()).unwrap();
    let count = std::env::var("AMS_BENCH_UNITS")
        .ok()
        .map(|n| n.parse::<usize>().unwrap())
        .unwrap_or(128);
    let batch = std::env::var("AMS_BENCH_BATCH")
        .ok()
        .map(|v| v.parse::<usize>().unwrap())
        .unwrap_or(1);
    assert!((1..=16).contains(&batch));
    let capture = std::env::var_os("AMS_BENCH_CAPTURE").is_some();
    let mut results = vec![];
    for (db, root) in [
        (7333, RefNo::new(23717, 2)),
        (7997, RefNo::new(24381, 101405)),
        (1112, RefNo::new(9304, 2)),
        (8000, RefNo::new(24384, 22399)),
    ] {
        let at = session_chain(svc.source_file(db).unwrap())
            .unwrap()
            .last()
            .unwrap()
            .sesno;
        let start = Instant::now();
        let table = node_versions_with_attributes(
            db,
            root,
            DiffScope::Subtree,
            None,
            Some(5000),
            Some(&attrs),
        )
        .unwrap();
        let cold = start.elapsed().as_millis();
        assert!(!table.cached && !table.truncated && !table.versions.is_empty());
        let wire = serde_json::to_vec(&table).unwrap();
        let size = wire.len();
        let encoded = start.elapsed().as_millis();
        let mut data: Value = serde_json::from_slice(&wire).unwrap();
        let stats = data["stats"].take();
        data.as_object_mut().unwrap().remove("elapsed_ms");
        fs::write(
            dir.join(format!("timeline-{db}.json")),
            serde_json::to_vec(&data).unwrap(),
        )
        .unwrap();
        println!(
            "BENCH table {db} {cold}ms {size} bytes {} saves {stats}",
            table.versions.len()
        );
        let start = Instant::now();
        let m = manifest(db, root, at, None, 0, 5000, None).unwrap();
        let mut units = m.units;
        let mut cursor = m.next_offset;
        while let Some(offset) = cursor {
            let next = manifest(db, root, at, Some(&m.revision), offset, 5000, None).unwrap();
            assert_eq!(offset, units.len());
            assert_eq!(m.total, next.total);
            units.extend(next.units);
            cursor = next.next_offset;
        }
        assert_eq!(units.len(), m.total);
        let manifest_ms = start.elapsed().as_millis();
        let selected = &units[..count.min(units.len())];
        let mut geometry = vec![];
        let mut first_ms = None;
        let start = Instant::now();
        let mut requests = 0;
        let mut objects = 0;
        let mut index = vec![];

        let mut pos = 0;
        while pos < selected.len() {
            let end = selected
                .len()
                .min(pos + if pos == 0 { 4 } else { batch * 4 });
            let group = &selected[pos..end];
            let mut tasks = vec![];
            for chunk in group.chunks(if pos == 0 { 1 } else { batch }) {
                let ids: Vec<_> = chunk.iter().map(|u| u.unit_refno.clone()).collect();
                let revision = m.revision.clone();
                requests += 1;
                tasks.push(rt.spawn(async move {
                    if ids.len() == 1 {
                        let req = RealtimeHistoryRequest {
                            params: RealtimeQueryParams {
                                dbnum: Some(db.to_string()),
                                unit_refno: Some(ids[0].clone()),
                                sesno: Some(at.to_string()),
                                time: None,
                            },
                            if_none_match: vec![],
                        };
                        let RealtimeOutcome::Body(body) =
                            query_manifest_geometry(req, CancelToken::new(), revision)
                                .await
                                .unwrap()
                        else {
                            panic!("expected single body")
                        };
                        vec![body]
                    } else {
                        let BatchOutcome::Items(items) = query_manifest_geometry_batch(
                            db,
                            at,
                            revision,
                            ids,
                            CancelToken::new(),
                        )
                        .await
                        .unwrap() else {
                            panic!("unexpected busy response")
                        };
                        items
                    }
                }));
            }
            let bodies: Vec<_> = tasks
                .into_iter()
                .flat_map(|task| rt.block_on(task).unwrap())
                .collect();
            assert_eq!(group.len(), bodies.len());
            for (unit, body) in group.iter().zip(bodies) {
                let value: Value = serde_json::from_slice(&body.body).unwrap();
                let n = value["instances"].as_array().unwrap().len()
                    + value["tubes"].as_array().unwrap().len();
                objects += n;
                if capture {
                    fs::write(
                        dir.join(format!("geo-{}-{}.json", db, unit.unit_refno)),
                        &body.body,
                    )
                    .unwrap();
                    index.push((&unit.unit_refno, n));
                }
                assert_eq!(value["unit_refno"], unit.unit_refno);
                assert_eq!(value["sesno"], at);
                assert_eq!(value["dbnum"], db);
                assert_eq!(value["stats"]["failed"], 0);
                geometry.push(json!([
                    unit.unit_refno,
                    value["geometryKey"],
                    value["instances"].as_array().unwrap().len(),
                    value["tubes"].as_array().unwrap().len()
                ]));
            }
            pos = end;
            first_ms.get_or_insert(start.elapsed().as_millis());
        }
        let geo_ms = start.elapsed().as_millis();
        assert_eq!(geometry.len(), selected.len());
        if capture {
            let summary = json!({"db":db,"refno":format!("{}_{}",root.word0,root.word1),"sesno":at,
                "total":units.len(),"captured":index,"errors":[],"objects":objects,"requests":requests,
                "first_batch_ms":first_ms,"elapsed_ms":geo_ms});
            fs::write(
                dir.join(format!("geometry-{db}.json")),
                serde_json::to_vec(&summary).unwrap(),
            )
            .unwrap();
        }
        fs::write(
            dir.join(format!("units-{db}.json")),
            serde_json::to_vec(&geometry).unwrap(),
        )
        .unwrap();
        println!("BENCH geometry {db} {} units {geo_ms}ms", geometry.len());
        results.push(json!({"db":db,"at":at,"saves":table.versions.len(),"stats":stats,"cold_ms":cold,"encoded_ms":encoded,"bytes":size,"manifest_ms":manifest_ms,"queries":geometry.len(),"geometry_ms":geo_ms,"first_ms":first_ms,"batch":batch,"requests":requests,"objects":objects}));
        fs::write(
            dir.join("measure.json"),
            serde_json::to_vec_pretty(&results).unwrap(),
        )
        .unwrap();
    }
}

// A cold tail must reproduce the suffix of the full, searchable timeline,
// even when a node leaves and comes back or has no geometry at the endpoint.
#[test]
#[ignore = "requires isolated AMS and schema"]
fn ams_cold_tails_match_full_history() {
    use aios_database::history::node_versions::forget_all_tables;
    aios_database::init_host_bridges();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(64 * 1024 * 1024)
        .enable_all()
        .build()
        .unwrap();
    let provider = ElementAttributeProvider::new("AvevaMarineSample", "/ALL");
    let attrs = rt.block_on(provider.get()).unwrap();
    let root = RefNo::new(24384, 22399);
    let svc = source_service().unwrap();
    let chain = session_chain(svc.source_file(8000).unwrap()).unwrap();
    let get = |since| {
        node_versions_with_attributes(
            8000,
            root,
            DiffScope::Subtree,
            since,
            Some(5000),
            Some(&attrs),
        )
        .unwrap()
    };
    forget_all_tables();
    let full = get(None);
    assert!(!full.truncated && !full.versions.is_empty());
    assert!(
        full.versions
            .iter()
            .any(|r| r.records.as_ref().is_some_and(|s| s.metadata_nodes > 0))
    );
    let expected_tails = [
        chain[chain.len() / 2].sesno,
        643,
        chain.last().unwrap().sesno,
    ]
    .map(|at| (at, get(Some(at))));
    for (at, expected) in expected_tails {
        assert!(expected.cached && !expected.truncated);
        forget_all_tables();
        let tail = get(Some(at));
        assert!(!tail.cached && !tail.truncated);
        assert_eq!(tail.versions, expected.versions, "cold tail after {at}");
        assert_eq!(tail.versions, get(Some(at)).versions);
        println!("AMS_TAIL after {at}: {} rows", tail.versions.len());
    }
}
