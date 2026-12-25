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
    let at = std::env::var("ARCHIVE_TEST_SESSIONS").unwrap_or_else(|_| "1,5,726,727".into());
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
    let rows = [(726, read(726)), (727, read(727))]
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
    assert_eq!(t["total"], 2575);
    assert_eq!(t["total_changes"], 1);
    let a = q(
        "element/attributes-at",
        "refno=24384/24776&sesno=726&manifest_revision=test",
    );
    assert!(a["attributes"].as_array().unwrap().len() > 1);
    let entry = q(
        "element/attribute-diff",
        "refno=24384/24776&a=726&b=727&manifest_revision=test",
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
    assert_eq!(m["total"], 526);
    assert_eq!(num, 525);
    let ga = q(
        "model/history/geometry",
        "unit_refno=24384/24776&sesno=726&manifest_revision=test",
    );
    let gb = q(
        "model/history/geometry",
        "unit_refno=24384/24776&sesno=727&manifest_revision=test",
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
    assert_eq!(v["versions"][0]["impact"], "placement");
}
