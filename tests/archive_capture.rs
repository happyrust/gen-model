//! Opt-in capture on an isolated, read-only AMS copy.
#[test]
#[ignore = "Requires isolated AMS project, templates, mesh directory and ARCHIVE_TEST_DIR"]
fn capture_real_ams() {
    use aios_database::e3d_direct::element_attributes::ElementAttributeProvider;
    use aios_database::history::archive_capture::{capture, inspect};
    let out = std::path::PathBuf::from(std::env::var_os("ARCHIVE_TEST_DIR").unwrap());
    assert!(out.is_dir() && out.is_absolute());
    aios_database::init_host_bridges();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(64 * 1024 * 1024)
        .enable_all()
        .build()
        .unwrap();
    let provider = ElementAttributeProvider::new("AvevaMarineSample", "/ALL");
    let attributes = rt.block_on(provider.get()).unwrap();
    let dbnum = 8000;
    let s = inspect(dbnum).unwrap();
    eprintln!(
        "{} sessions, head {:?}, chain {:?}..{:?}",
        s.sessions.len(),
        &s.generation[0..8],
        s.sessions.first(),
        s.sessions.last()
    );

    // Independently freeze the source membership in depth-first order instead of
    // baking in counts from one particular revision of the AMS sample.
    let source = aios_database::history::historical_model::source_service().unwrap();
    let mut reference = std::collections::BTreeMap::new();
    for &at in &[687u32, 688, 726, 727] {
        if !s.sessions.contains(&at) {
            continue;
        }
        let set = source.build_set(8000, Some(at)).unwrap();
        let types = aios_database::model_domain::generation_root::configured_delivery_unit_types();
        let mut ids = std::collections::BTreeSet::new();
        let mut units = std::collections::BTreeSet::new();
        let mut stack = vec![(e3d_io::refno::RefNo::new(24384, 22399), false)];
        while let Some((id, in_unit)) = stack.pop() {
            assert_eq!(aios_e3d_record::refno_route::refno_dbnum_of(id), Some(8000));
            let e = set.element(id);
            let key = format!("{}_{}", id.word0, id.word1);
            assert!(ids.insert(key.clone()));
            let is_unit = !in_unit
                && aios_database::model_domain::generation_root::is_delivery_unit_noun(
                    &e.element_type().unwrap(),
                    &types,
                );
            if is_unit {
                units.insert(key);
            }
            for child in e.member_refnos().unwrap() {
                stack.push((child, in_unit || is_unit));
            }
        }
        assert!(ids.len() > 2000 && units.len() > 400);
        reference.insert(at, serde_json::json!({"nodes":ids,"units":units}));
    }
    std::fs::write(
        out.join("ams-members.json"),
        serde_json::to_vec(&reference).unwrap(),
    )
    .unwrap();
    let at =
        std::env::var("ARCHIVE_TEST_SESSIONS").unwrap_or_else(|_| "1,5,687,688,726,727".into());
    let mut previous: Option<serde_json::Value> = None;
    for n in at.split(',') {
        let stamp = n.parse().unwrap();
        let timer = std::time::Instant::now();
        let row = if previous.is_some() {
            rt.block_on(aios_database::history::archive_capture::capture_after(
                dbnum,
                stamp,
                &attributes,
                previous.as_ref(),
            ))
            .unwrap()
        } else {
            rt.block_on(capture(dbnum, stamp, &attributes)).unwrap()
        };
        let pos = s.sessions.iter().position(|&v| v == stamp).unwrap();
        assert_eq!(
            row["previous"].as_u64(),
            pos.checked_sub(1).map(|i| s.sessions[i] as u64)
        );
        assert_eq!(row["revision"], s.revision);
        let count = |k: &str| row[k].as_array().unwrap().len();
        eprintln!(
            "session {n} nodes={} changes={} units={} meshes={} elapsed={:?}",
            count("nodes"),
            count("changes"),
            count("units"),
            count("meshes"),
            timer.elapsed()
        );
        let file = std::fs::File::create(out.join(format!("sample-{n}.json"))).unwrap();
        serde_json::to_writer(std::io::BufWriter::new(file), &row).unwrap();
        if std::env::var_os("ARCHIVE_TEST_COMPARE_FULL").is_some()
            && previous
                .as_ref()
                .is_some_and(|p| p["sesno"] == row["previous"])
        {
            let baseline = rt.block_on(capture(dbnum, stamp, &attributes)).unwrap();
            for k in [
                "nodes",
                "units",
                "attributes",
                "diagnostics",
                "changes",
                "meshes",
            ] {
                assert!(
                    baseline[k] == row[k],
                    "incremental output differs for {stamp} {k}"
                );
            }
        }
        previous = Some(row);
    }
}

#[test]
#[ignore = "Requires samples from capture_real_ams; runs without E3D, service or database"]
fn offline_real_ams() {
    use aios_database::history::archive_capture::query_shared;
    use serde_json::Value;
    use std::{collections::BTreeMap, sync::Arc};
    let dir = std::path::PathBuf::from(std::env::var_os("ARCHIVE_TEST_DIR").unwrap());
    let read = |at| {
        Arc::new(
            serde_json::from_slice::<Value>(
                &std::fs::read(dir.join(format!("sample-{at}.json"))).unwrap(),
            )
            .unwrap(),
        )
    };
    let rows = [
        (687, read(687)),
        (688, read(688)),
        (726, read(726)),
        (727, read(727)),
    ]
    .into_iter()
    .collect::<BTreeMap<_, _>>();
    let q = |route: &str, args: &str| {
        let p = args
            .split('&')
            .filter_map(|x| x.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect::<BTreeMap<_, _>>();
        query_shared(8000, "test", [726_u32, 727].as_slice(), route, &p, |at| {
            Ok(rows[&at].clone())
        })
        .unwrap()
    };
    let t = q(
        "node/history-tree",
        "refno=24384/22399&sesno=727&revision=test&limit=4096",
    );
    assert_eq!(t["previous"], 726);
    let reference: Value =
        serde_json::from_slice(&std::fs::read(dir.join("ams-members.json")).unwrap()).unwrap();
    let check_refs = |items: &Value, key: &str, expected: &Value| {
        let mut actual = items
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node[key].as_str().unwrap())
            .collect::<Vec<_>>();
        actual.sort_unstable();
        assert_eq!(serde_json::json!(actual), *expected);
    };
    check_refs(&t["nodes"], "refno", &reference["727"]["nodes"]);
    assert_eq!(
        t["total"],
        reference["727"]["nodes"].as_array().unwrap().len()
    );
    // In this AMS lineage the BRAN gets a new member at 727. The 500 mm
    // equipment move is at 688, not 727. Keep both independent checks.
    assert_eq!(t["total_changes"], 2);
    let changes = t["changes"].as_array().unwrap();
    assert!(
        changes
            .iter()
            .any(|c| c["refno"] == "24384_26526" && c["kind"] == "modified")
    );
    assert!(
        changes
            .iter()
            .any(|c| c["refno"] == "24384_26546" && c["kind"] == "added")
    );
    let pose = |route: &str, args: &str| {
        let p = args
            .split('&')
            .filter_map(|x| x.split_once('='))
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        query_shared(8000, "test", &[687, 688], route, &p, |at| {
            Ok(rows[&at].clone())
        })
        .unwrap()
    };
    let a = pose(
        "element/attributes-at",
        "refno=24384/24776&sesno=687&manifest_revision=test",
    );
    assert!(a["attributes"].as_array().unwrap().len() > 1);
    let entry = pose(
        "element/attribute-diff",
        "refno=24384/24776&a=687&b=688&manifest_revision=test",
    );
    assert!(
        entry["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "POS" && x["before"] != x["after"])
    );
    let m = q(
        "node/history-manifest",
        "refno=24384/22399&sesno=727&base_sesno=726&revision=test",
    );
    let num = m["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x["reuse_base"] == true)
        .count();
    eprintln!(
        "nodes={} units={} reused={} attr delta={}",
        t["total"], m["total"], num, entry["changes"]
    );
    check_refs(&m["units"], "unit_refno", &reference["727"]["units"]);
    assert_eq!(
        m["total"],
        reference["727"]["units"].as_array().unwrap().len()
    );
    assert_eq!(num + 1, reference["727"]["units"].as_array().unwrap().len());
    assert!(
        m["units"]
            .as_array()
            .unwrap()
            .iter()
            .any(|u| u["unit_refno"] == "24384_26526" && u["reuse_base"] == false)
    );
    let ga = pose(
        "model/history/geometry",
        "unit_refno=24384/24776&sesno=687&manifest_revision=test",
    );
    let gb = pose(
        "model/history/geometry",
        "unit_refno=24384/24776&sesno=688&manifest_revision=test",
    );
    let z = |g: &Value| {
        g["instances"][0]["world_transform"]["translation"][2]
            .as_f64()
            .unwrap()
    };
    assert!((z(&gb) - z(&ga) - 500.).abs() < 0.001);
    let sum = q(
        "node/diff-summary",
        "refno=24384/22399&a=726&b=727&scope=subtree",
    );
    eprintln!("A/B comparison {}", sum["units"]);
    assert_eq!(sum["units"]["changed"], 1);
    let v = q(
        "node/versions",
        "refno=24384/22399&include_attributes=true&scope=subtree",
    );
    assert_eq!(v["versions"][0]["sesno"], 727);
    assert_eq!(v["versions"][0]["impact"], "mesh");
    assert_eq!(sum["units"]["total"], m["total"]);
    assert_eq!(sum["units"]["unchanged"], num);
    let moved = pose(
        "node/versions",
        "refno=24384/24776&include_attributes=true&scope=self",
    );
    let last = moved["versions"].as_array().unwrap().last().unwrap();
    assert_eq!(last["sesno"], 688);
    assert_eq!(last["impact"], "placement");
}
