//! Opt-in AMS regression. Run only on a separate project copy.
//! The raw ownership index and the paged history API must describe the same SITE.
use aios_database::e3d_direct::element_attributes::ElementAttributeProvider;
use aios_database::history::historical_model::source_service;
use aios_database::history::history_level::{history_level, initial_level};
use aios_database::history::history_manifest::manifest;
use aios_database::history::history_tree::{PageRequest, history_tree, tree_page};
use aios_e3d_record::db_file_header::session_chain;
use e3d_io::{ReadOnlyEngine, engine::ScanTier, refno::RefNo};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

fn id(r: RefNo) -> String {
    format!("{}_{}", r.word0, r.word1)
}
fn output() -> PathBuf {
    let dir = PathBuf::from(
        std::env::var_os("REPLAY_EVIDENCE")
            .expect("set REPLAY_EVIDENCE to an isolated output directory"),
    );
    assert!(dir.is_absolute() && dir.is_dir());
    dir
}

#[test]
#[ignore = "requires the isolated AvevaMarineSample MDB and schema"]
fn large_site_history_pages() {
    aios_database::init_host_bridges();
    let svc = source_service().unwrap();
    let dir = output();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(67108864)
        .enable_all()
        .build()
        .unwrap();
    let reader = ElementAttributeProvider::new("AvevaMarineSample", "/ALL");
    let attributes = runtime.block_on(reader.get()).unwrap();
    let mut results = vec![];
    for (db, word0, word1, expected) in [
        (7333, 23717, 2, 99546usize),
        (7997, 24381, 101405, 75969usize),
        (1112, 9304, 2, 30938usize),
    ] {
        let root = RefNo::new(word0, word1);
        assert_eq!(root.dbno(), db);
        let site_open = Instant::now();
        let file = svc.source_file(db).unwrap();
        let chain = session_chain(file).unwrap();
        let at = chain.last().unwrap().sesno;
        let preview = history_level(db, root, at, None, None, 0, 256).unwrap();
        let preview_bytes = serde_json::to_vec(&preview).unwrap();
        let first_level_ms = site_open.elapsed().as_millis();
        let first_start = Instant::now();
        let earliest = initial_level(db, root, 256).unwrap();
        let earliest_ms = first_start.elapsed().as_millis();
        assert_eq!(earliest.revision, preview.revision);
        assert_eq!(earliest.root.refno, id(root));
        assert!(earliest.sesno <= at);
        println!("AMS_EARLIEST {db} {} {earliest_ms}", earliest.sesno);
        std::fs::write(
            dir.join(format!("earliest-{}.json", id(root))),
            serde_json::to_vec(&earliest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join(format!("level-{}.json", id(root))), &preview_bytes).unwrap();
        println!(
            "AMS_PREVIEW {} first_ms={} children={}",
            id(root),
            first_level_ms,
            preview.total_children
        );
        assert_eq!(preview.root.noun, "SITE");
        assert_eq!(
            history_level(db, root, at, Some("stale"), Some(root), 0, 256)
                .unwrap_err()
                .code,
            "SOURCE_CHANGED"
        );
        let mut engine = ReadOnlyEngine::open_at(file, at).unwrap();
        let mut children = HashMap::<String, Vec<String>>::new();
        for row in engine.scan_elements(ScanTier::Header).unwrap() {
            let e = row.unwrap();
            children.entry(id(e.owner)).or_default().push(id(e.refno));
        }
        let mut raw = HashMap::new();
        let mut pending = vec![(id(root), None::<String>)];
        while let Some((key, parent)) = pending.pop() {
            if let Some(list) = children.get(&key) {
                pending.extend(list.iter().map(|x| (x.clone(), Some(key.clone()))));
            }
            assert!(raw.insert(key, parent).is_none());
        }
        println!(
            "AMS_RAW {db} {} {at} nodes={} expected={expected}",
            id(root),
            raw.len()
        );
        assert_eq!(raw.len(), expected);
        let t = Instant::now();
        let m = manifest(db, root, at, None, 0, 5000, None).unwrap();
        let mut units = m.units.clone();
        let mut cursor = m.next_offset;
        while let Some(offset) = cursor {
            let p = manifest(db, root, at, Some(&m.revision), offset, 5000, None).unwrap();
            assert_eq!(p.revision, m.revision);
            assert_eq!(p.total, m.total);
            assert_eq!(offset, units.len());
            cursor = p.next_offset;
            units.extend(p.units);
        }
        let manifest_ms = t.elapsed().as_millis();
        assert_eq!(units.len(), m.total);
        let unit_ids = units
            .iter()
            .map(|u| u.unit_refno.clone())
            .collect::<HashSet<_>>();
        assert_eq!(unit_ids.len(), units.len());
        let t = Instant::now();
        let full = history_tree(db, root, at, m.revision.clone(), &attributes).unwrap();
        let full_ms = t.elapsed().as_millis();
        println!(
            "AMS_TREE {db} {} nodes={} changes={} units={} full_ms={full_ms}",
            id(root),
            full.nodes.len(),
            full.changes.len(),
            m.total
        );
        assert_eq!(full.nodes[0].noun, "SITE");
        assert_eq!(preview.revision, full.revision);
        assert_eq!(
            serde_json::to_vec(&preview.root).unwrap(),
            serde_json::to_vec(&full.nodes[0]).unwrap()
        );
        assert_eq!(
            preview.total_children,
            full.nodes
                .iter()
                .filter(|n| n.parent.as_deref() == Some(preview.refno.as_str()))
                .count()
        );
        assert_eq!(
            serde_json::to_vec(&preview.children).unwrap(),
            serde_json::to_vec(&full.nodes[1..1 + preview.children.len()]).unwrap()
        );
        assert_eq!(full.nodes.len(), raw.len());
        let mut seen = HashSet::new();
        for node in &full.nodes {
            assert_eq!(raw.get(&node.refno), Some(&node.parent));
            if let Some(p) = &node.parent {
                assert!(seen.contains(p));
            }
            assert!(seen.insert(node.refno.clone()));
            assert_eq!(node.has_children, children.contains_key(&node.refno));
            if let Some(unit) = &node.unit {
                assert!(unit_ids.contains(unit), "unlisted {unit}");
            }
        }
        let page = |offset, limit, parent, revision| {
            tree_page(
                db,
                root,
                at,
                revision,
                &attributes,
                PageRequest {
                    offset,
                    limit,
                    parent,
                },
            )
        };
        let mut sizes = vec![];
        let mut first_byte_count = 0;
        let mut total_bytes = 0;
        let mut durations = vec![];
        for limit in [4096, 997] {
            let mut offset = Some(0);
            let mut n = 0;
            let mut c = 0;
            while let Some(pos) = offset {
                let t = Instant::now();
                let p = page(pos, limit, None, m.revision.clone()).unwrap();
                let wire = serde_json::to_vec(&p).unwrap();
                let ms = t.elapsed().as_millis();
                if limit == 4096 {
                    durations.push(ms);
                    total_bytes += wire.len();
                    if pos == 0 {
                        first_byte_count = wire.len();
                    }
                }
                assert_eq!(p.sesno, at);
                assert_eq!(p.previous, full.previous);
                assert_eq!(p.revision, m.revision);
                let meta = p.page.unwrap();
                assert_eq!(meta.offset, pos);
                assert_eq!(meta.total, raw.len());
                assert_eq!(meta.total_changes, full.changes.len());
                assert!(p.nodes.len() <= limit && p.changes.len() <= limit);
                assert_eq!(
                    serde_json::to_vec(&p.nodes).unwrap(),
                    serde_json::to_vec(&full.nodes[n..n + p.nodes.len()]).unwrap()
                );
                assert_eq!(
                    serde_json::to_vec(&p.changes).unwrap(),
                    serde_json::to_vec(&full.changes[c..c + p.changes.len()]).unwrap()
                );
                n += p.nodes.len();
                c += p.changes.len();
                if let Some(next) = meta.next_offset {
                    assert_eq!(next, pos + limit);
                }
                offset = meta.next_offset;
            }
            assert_eq!(n, raw.len());
            assert_eq!(c, full.changes.len());
            sizes.push((limit, n, c));
        }
        let mut parents = full
            .nodes
            .iter()
            .filter(|n| n.has_children)
            .collect::<Vec<_>>();
        parents.sort_by_key(|n| std::cmp::Reverse(children[&n.refno].len()));
        let mut branches = vec![];
        for node in std::iter::once(&full.nodes[0]).chain(parents.into_iter().take(5)) {
            let mut offset = Some(0);
            let mut ids = vec![];
            while let Some(pos) = offset {
                let p = page(pos, 251, Some(node.refno.clone()), m.revision.clone()).unwrap();
                assert!(p.changes.is_empty());
                assert!(
                    p.nodes
                        .iter()
                        .all(|n| n.parent.as_ref() == Some(&node.refno))
                );
                ids.extend(p.nodes.into_iter().map(|n| n.refno));
                offset = p.page.unwrap().next_offset;
            }
            assert_eq!(
                ids,
                full.nodes
                    .iter()
                    .filter(|n| n.parent.as_ref() == Some(&node.refno))
                    .map(|n| n.refno.clone())
                    .collect::<Vec<_>>()
            );
            let parent = aios_database::model::service::parse_refno(&node.refno).unwrap();
            let mut child_ids = vec![];
            let mut offset = Some(0);
            while let Some(pos) = offset {
                let level =
                    history_level(db, root, at, Some(&m.revision), Some(parent), pos, 251).unwrap();
                assert_eq!(level.total_children, ids.len());
                assert_eq!(level.previous, full.previous);
                assert!(
                    level
                        .children
                        .iter()
                        .all(|v| v.parent.as_ref() == Some(&node.refno))
                );
                child_ids.extend(level.children.into_iter().map(|v| v.refno));
                offset = level.next_offset;
            }
            assert_eq!(child_ids, ids);
            branches.push((node.refno.clone(), ids.len()));
        }
        assert_eq!(
            page(4096, 4096, None, "stale".into()).unwrap_err().code,
            "SOURCE_CHANGED"
        );
        assert_eq!(
            page(0, 1, Some("0_0".into()), m.revision.clone())
                .unwrap_err()
                .code,
            "INVALID_PAGE"
        );
        let row = json!({"earliest_ms":earliest_ms,"earliest":earliest.sesno,"first_level_ms":first_level_ms,"level_bytes":preview_bytes.len(),"level_children":preview.total_children,"db":db,"root":id(root),"session":at,"nodes":raw.len(),"changes":full.changes.len(),"units":units.len(),"manifest_ms":manifest_ms,"full_ms":full_ms,"pages":durations.len(),"times":durations,"sizes":sizes,"branches":branches,"first_bytes":first_byte_count,"total_bytes":total_bytes,"previous":full.previous});
        std::fs::write(
            dir.join(format!("tree-{}.json", id(root))),
            serde_json::to_vec(&full).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("manifest-{}.json", id(root))),
            serde_json::to_vec(&units).unwrap(),
        )
        .unwrap();
        results.push(row);
        std::fs::write(
            dir.join("site-audit.json"),
            serde_json::to_vec_pretty(&results).unwrap(),
        )
        .unwrap();
        println!("AMS_CHECKED {}", id(root));
    }
}
// Captures use the public pinned geometry service. They never generate a
// current model or access a writable project.
#[test]
#[ignore = "isolated AMS and REPLAY_EVIDENCE"]
fn ams_initial_geometry() {
    use aios_database::history::cancel::CancelToken;
    use aios_database::history::realtime::{
        RealtimeHistoryRequest, RealtimeOutcome, RealtimeQueryParams,
        query::query_manifest_geometry,
    };
    aios_database::init_host_bridges();
    let svc = source_service().unwrap();
    let dir = output();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .thread_stack_size(67108864)
        .enable_all()
        .build()
        .unwrap();
    let count = std::env::var("AMS_INITIAL_UNITS")
        .ok()
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(32);
    for (db, root) in [
        (7333, RefNo::new(23717, 2)),
        (7997, RefNo::new(24381, 101405)),
        (1112, RefNo::new(9304, 2)),
    ] {
        let at = session_chain(svc.source_file(db).unwrap())
            .unwrap()
            .last()
            .unwrap()
            .sesno;
        let started = Instant::now();
        let level = history_level(db, root, at, None, None, 0, 256).unwrap();
        let level_ms = started.elapsed().as_millis();
        let mut offset = Some(0);
        let mut all = vec![];
        while let Some(next) = offset {
            let p = manifest(db, root, at, Some(&level.revision), next, 5000, None).unwrap();
            all.extend(p.units);
            offset = p.next_offset;
        }
        let manifest_ms = started.elapsed().as_millis();
        let mut total = 0usize;
        let mut first = None;
        let mut index = vec![];
        let mut errors = vec![];
        for group in all.iter().take(count).collect::<Vec<_>>().chunks(4) {
            let mut jobs = vec![];
            for u in group {
                let req = RealtimeHistoryRequest {
                    params: RealtimeQueryParams {
                        dbnum: Some(db.to_string()),
                        unit_refno: Some(u.unit_refno.clone()),
                        sesno: Some(at.to_string()),
                        time: None,
                    },
                    if_none_match: vec![],
                };
                jobs.push((
                    u.unit_refno.clone(),
                    rt.spawn(query_manifest_geometry(
                        req,
                        CancelToken::new(),
                        level.revision.clone(),
                    )),
                ));
            }
            for (unit, job) in jobs {
                match rt.block_on(job).unwrap() {
                    Ok(RealtimeOutcome::Body(data)) => {
                        let value: serde_json::Value = serde_json::from_slice(&data.body).unwrap();
                        let n = value["instances"].as_array().unwrap().len()
                            + value["tubes"].as_array().unwrap().len();
                        total += n;
                        std::fs::write(dir.join(format!("geo-{}-{}.json", db, unit)), &data.body)
                            .unwrap();
                        index.push((unit, n));
                    }
                    Ok(_) => errors.push(format!("{unit} busy")),
                    Err(e) => errors.push(format!("{unit} {e}")),
                }
            }
            if total > 0 && first.is_none() {
                first = Some(started.elapsed().as_millis());
            }
        }
        let summary = json!({"db":db,"refno":id(root),"sesno":at,"total":all.len(),"captured":index,"errors":errors,"objects":total,
        "first_batch_ms":first,"level_ms":level_ms,"manifest_ms":manifest_ms,"elapsed_ms":started.elapsed().as_millis()});
        println!(
            "AMS_STAGE {db} objects={total} first={first:?} failures={}",
            errors.len()
        );
        std::fs::write(
            dir.join(format!("geometry-{db}.json")),
            serde_json::to_vec_pretty(&summary).unwrap(),
        )
        .unwrap();
        assert!(errors.is_empty(), "{errors:?}");
        assert!(all.is_empty() || total > 0);
    }
}
