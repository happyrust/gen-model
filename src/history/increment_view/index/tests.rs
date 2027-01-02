use super::super::fixture;
use super::*;
use crate::e3d_direct::direct_store::DbPin;
use crate::model_domain::cata_closure::InMemoryCataLocator;
use std::path::PathBuf;

async fn database() -> anyhow::Result<Surreal<Any>> {
    use surrealdb::engine::any::connect;
    if let Ok(addr) = std::env::var("AIOS_CHANGE_TEST_DB") {
        use surrealdb::opt::auth::Root;
        let db = connect(addr).await?;
        let password = std::env::var("AIOS_CHANGE_TEST_PASSWORD")?;
        db.signin(Root {
            username: "root",
            password: &password,
        })
        .await?;
        db.use_ns("increment_index_tests")
            .use_db("validation")
            .await?;
        return Ok(db);
    }
    let db = connect("mem://").await?;
    db.use_ns("increment_index_tests")
        .use_db("validation")
        .await?;
    Ok(db)
}

fn changes() -> Rows {
    [
        ("EQUI", "/PUMP-001", ChangeType::Added, None),
        ("EQUI", "/PUMP-002", ChangeType::Modified, Some("/旧泵-001")),
        ("PIPE", "/PUMP-003", ChangeType::Deleted, None),
        ("EQUI", "/PUMP-004", ChangeType::Modified, Some("/PUMP-003")),
        ("EQUI", "中文名称/引号'&", ChangeType::Deleted, None),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (noun, name, change_type, old))| {
        let key = (24384, i as u32 + 1);
        let event = Event {
            refno: key_text(key),
            name: name.to_owned(),
            noun: noun.to_owned(),
            change_type,
            modified_at: None,
        };
        (
            event,
            Link {
                key,
                previous_name: old.map(str::to_owned),
                ancestors: vec![key, (24384, 99)],
                reason: "元数据变化".into(),
            },
        )
    })
    .collect()
}

fn manifest(count: usize) -> Manifest {
    Manifest {
        a: 3,
        b: 7,
        saved_at: None,
        count,
        directory: None,
        old_sites: vec![],
        new_sites: vec![],
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indexed_rows_are_atomic_and_searchable() -> anyhow::Result<()> {
    let db = database().await?;
    let index = ChangeIndex::new(db, "P", "ALL", "N");
    index.install().await?;
    index.install().await?;
    let temp = tempfile::NamedTempFile::new()?;
    let file = temp.path();
    let fp = source_fingerprint(file)?;
    let win = digest(&("test", &fp));
    let rows = changes();
    let cancel = CancelToken::new();
    let stop = CancelToken::new();
    stop.cancel();
    assert!(
        index
            .publish(&win, manifest(rows.len()), &rows, file, &fp, &stop)
            .await
            .is_err()
    );
    assert!(
        index
            .publish(&win, manifest(rows.len()), &rows, file, "stale", &cancel)
            .await
            .is_err()
    );
    assert!(index.manifest(&win).await?.is_none());
    for _ in 0..2 {
        index
            .publish(&win, manifest(rows.len()), &rows, file, &fp, &cancel)
            .await?;
    }
    let q = ViewQuery::default();
    let (_, all) = index.load(&win, &q).await?.unwrap();
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|(e, _)| e.modified_at.is_none()));
    for (name, noun, kind, expected) in [
        ("旧泵-", "equi", Some(ChangeType::Modified), vec![2]),
        ("pUmP", " eqUI ", Some(ChangeType::Modified), vec![2, 4]),
        ("pump-003", "", None, vec![3, 4]),
        ("中文名", "EQUI", Some(ChangeType::Deleted), vec![5]),
        ("'&", "", None, vec![5]),
        ("qwerty", "", None, vec![]),
        ("", "pipe", None, vec![3]),
    ] {
        let mut q = ViewQuery {
            name_contains: Some(name.into()),
            noun: Some(noun.into()),
            change_type: kind,
            ..Default::default()
        };
        q.normalize().unwrap();
        let (_, hits) = index.load(&win, &q).await?.unwrap();
        let mut full = ViewReport::default();
        for (event, link) in hits {
            full.items.push(Item {
                name: event.name,
                noun: event.noun,
                category: match event.change_type {
                    ChangeType::Added => Category::Added,
                    ChangeType::Modified => Category::Modified,
                    ChangeType::Deleted => Category::Deleted,
                },
                renamed_from: link.previous_name,
                renamed_to: None,
                can_locate: None,
                old_refno: Some(event.refno),
                new_refno: None,
                reasons: vec![link.reason],
            });
        }
        full.count();
        let actual: Vec<u32> = full
            .page(&q, vec![])
            .items
            .iter()
            .map(|i| checked_key(i.old_refno.as_ref().unwrap(), 8000).unwrap().1)
            .collect();
        assert_eq!(actual, expected, "{q:?}");
    }
    Ok(())
}

fn service(file: &Path, root: PathBuf) -> E3dModelService {
    E3dModelService::from_source_files(
        vec![DbPin {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: file.to_owned(),
            sesno: None,
        }],
        InMemoryCataLocator::from_parts(Default::default(), Default::default()),
        root,
    )
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db8000_persisted_windows_match_baseline() -> anyhow::Result<()> {
    let fixture_dir = std::env::var_os("AIOS_DB8000_TWO_DELETE_FIXTURE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete")
        });
    let extracted = fixture::verify_and_extract(&fixture_dir)?;
    let file = std::env::var_os("AIOS_CHANGE_TEST_FILE")
        .map(PathBuf::from)
        .unwrap_or(extracted.path_for_role("parent_deleted")?);
    let index = ChangeIndex::new(database().await?, "P", "ALL", "N");
    index.install().await?;
    let phase = std::env::var("AIOS_CHANGE_TEST_STAGE").unwrap_or_default();
    let root = extracted.root.clone();
    let run = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let service = service(&file, root);
        let chain = session_chain(&file)?;
        let fp = source_fingerprint(&file)?;
        let handle = Handle::current();
        let cancel = CancelToken::new();
        let start = Instant::now();
        for (a, b) in [(24, 25), (25, 26)] {
            let win = index.window(&file, 8000, a, b)?;
            let other = ChangeIndex::new(index.db.clone(), "P", "OTHER", "N");
            assert_ne!(win, other.window(&file, 8000, a, b)?);
            let stamp = chain.iter().find(|s| s.sesno == b).unwrap();
            if phase != "read" {
                let (manifest, rows) = materialize(&service, &file, 8000, a, stamp, &cancel)?;
                ensure!(
                    rows.iter()
                        .all(|(e, _)| e.modified_at == stamp.local_time().map(Into::into))
                );
                handle.block_on(index.publish(&win, manifest, &rows, &file, &fp, &cancel))?;
            }
            let (_, rows) = handle
                .block_on(index.load(&win, &ViewQuery::default()))?
                .context("未命中已发布窗口")?;
            ensure!(!rows.is_empty());
            let r = ViewReport {
                a: Some(a),
                b: Some(b),
                last_save: stamp.rfc3339(),
                ..Default::default()
            };
            let page = index
                .page(
                    &file,
                    &ViewQuery {
                        dbnum: 8000,
                        ..Default::default()
                    },
                    &r,
                    &cancel,
                )?
                .unwrap();
            ensure!(page.total == rows.len());
            println!(
                "window {a}-{b} events={} time={:?}",
                rows.len(),
                stamp.rfc3339()
            );
        }
        println!(
            "phase={phase} build_or_read_ms={}",
            start.elapsed().as_millis()
        );
        if let Some(dir) = std::env::var_os("AIOS_CHANGE_TEST_EXPORT") {
            let target = PathBuf::from(dir);
            std::fs::create_dir_all(&target)?;
            for (label, noun, change_type) in [
                ("all", None, None),
                (
                    "filtered",
                    Some("EQUI".to_string()),
                    Some(ChangeType::Deleted),
                ),
            ] {
                let q = ViewQuery {
                    dbnum: 8000,
                    a: Some(24),
                    b: Some(26),
                    view: View::Saves,
                    root_refno: Some("24384/24778".into()),
                    noun,
                    change_type,
                    ..Default::default()
                };
                let report = read_with_cancel(q, 26, &service, &cancel, Some(&index))?;
                std::fs::write(
                    target.join(format!("{label}.json")),
                    serde_json::to_vec_pretty(&report)?,
                )?;
            }
        }
        // 先由全新的服务句柄读一遍，单列无内存缓存的首屏耗时。
        let restarted = ChangeIndex::new(index.db.clone(), "P", "ALL", "N");
        let first = Instant::now();
        let cold_query = ViewQuery {
            dbnum: 8000,
            view: View::Saves,
            a: Some(24),
            b: Some(26),
            root_refno: Some("24384/24778".into()),
            noun: Some("EQUI".into()),
            change_type: Some(ChangeType::Deleted),
            ..Default::default()
        };
        let cold = read_with_cancel(cold_query, 26, &service, &cancel, Some(&restarted))?;
        ensure!(
            cold.total == 1
                && restarted
                    .verified_hits
                    .load(std::sync::atomic::Ordering::Relaxed)
                    == 2
        );
        println!("DB8000 cold_us={}", first.elapsed().as_micros());
        let before_hits = index
            .verified_hits
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut direct = vec![];
        let mut indexed = vec![];
        let query = ViewQuery {
            dbnum: 8000,
            root_refno: Some("24384/24778".into()),
            view: View::Saves,
            a: Some(24),
            b: Some(26),
            ..Default::default()
        };
        for i in 0..30 {
            let mut q = query.clone();
            match i % 6 {
                0 => q.limit = Some(1),
                1 => q.noun = Some(" equi ".to_string()),
                2 => q.change_type = Some(ChangeType::Deleted),
                3 => q.name_contains = Some("unmatched".into()),
                4 => {
                    q.noun = Some("EQUI".into());
                    q.change_type = Some(ChangeType::Deleted);
                }
                _ => q.root_refno = None,
            }
            loop {
                let before = Instant::now();
                let expected = read_with_cancel(q.clone(), 26, &service, &cancel, None).unwrap();
                direct.push(before.elapsed().as_micros());
                let before = Instant::now();
                let actual =
                    read_with_cancel(q.clone(), 26, &service, &cancel, Some(&index)).unwrap();
                indexed.push(before.elapsed().as_micros());
                assert_eq!(
                    serde_json::to_value(&expected)?,
                    serde_json::to_value(&actual)?
                );
                let Some(token) = expected.saves.unwrap().continuation else {
                    break;
                };
                q.continuation = Some(token);
            }
        }
        let hits = index
            .verified_hits
            .load(std::sync::atomic::Ordering::Relaxed)
            - before_hits;
        ensure!(hits >= 2 * 30, "应命中所有保存窗口，实际 {hits}");
        println!("DB8000 verified_hits={hits}");
        for (name, mut samples) in [("direct", direct), ("indexed", indexed)] {
            samples.sort_unstable();
            println!(
                "DB8000 {name} samples={} p50_us={} p95_us={}",
                samples.len(),
                samples[samples.len() / 2],
                samples[samples.len() * 95 / 100]
            );
        }
        Ok(())
    })
    .await?;
    drop(extracted);
    run
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replayed_batches_keep_all_matches() -> anyhow::Result<()> {
    let db = database().await?;
    let index = ChangeIndex::new(db, "P", "ALL", "N");
    index.install().await?;
    let tmp = tempfile::NamedTempFile::new()?;
    let file = tmp.path();
    let fp = source_fingerprint(file)?;
    let win = digest(&("multi", &fp));
    let cancel = CancelToken::new();
    let empty = digest(&("empty", &fp));
    index
        .publish(&empty, manifest(0), &vec![], file, &fp, &cancel)
        .await?;
    assert!(
        index
            .load(&empty, &ViewQuery::default())
            .await?
            .unwrap()
            .1
            .is_empty()
    );
    let rows: Rows = (1..=267)
        .map(|id| {
            let key = (24384, id);
            (
                Event {
                    refno: key_text(key),
                    name: format!("/PUMP-{id:03}"),
                    noun: "EQUI".into(),
                    modified_at: None,
                    change_type: ChangeType::Modified,
                },
                Link {
                    key,
                    previous_name: Some(format!("/MOTOR-{id:03}")),
                    reason: "元数据变化".into(),
                    ancestors: vec![key],
                },
            )
        })
        .collect();
    index
        .publish(&win, manifest(rows.len()), &rows, file, &fp, &cancel)
        .await?;
    let q = ViewQuery {
        noun: Some("EQUI".into()),
        name_contains: Some("motor".into()),
        change_type: Some(ChangeType::Modified),
        ..Default::default()
    };
    let (_, found) = index.load(&win, &q).await?.unwrap();
    assert_eq!(found.len(), 267);
    assert!(
        found
            .iter()
            .zip(&rows)
            .all(|((a, _), (b, _))| a.refno == b.refno)
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ams8000_saves_compare_every_indexed_page() -> anyhow::Result<()> {
    use std::fs::File;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sessions/ams8000-room-structure-chain");
    let manifest: serde_json::Value =
        serde_json::from_reader(File::open(root.join("manifest.json"))?)?;
    let archive = root.join(manifest["archive"]["path"].as_str().unwrap());
    ensure!(fixture::sha256_file(&archive)? == manifest["archive"]["sha256"]);
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("ams8000_0001");
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    std::io::copy(
        &mut zip.by_name("final/ams8000_0001")?,
        &mut File::create(&file)?,
    )?;
    ensure!(fixture::sha256_file(&file)? == manifest["final"]["sha256"]);
    let index = ChangeIndex::new(database().await?, "AMS", "ALL", "N");
    index.install().await?;
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let service = service(&file, temp.path().to_owned());
        let chain = session_chain(&file)?;
        let handle = Handle::current();
        let fp = source_fingerprint(&file)?;
        let cancel = CancelToken::new();
        let end = chain
            .iter()
            .position(|s| s.sesno == 1945)
            .context("缺少保存 1945")?;
        let begin = end.saturating_sub(3);
        ensure!(end > begin);
        let start = Instant::now();
        let mut count = 0;
        for pair in chain[begin..=end].windows(2) {
            let (a, b) = (pair[0].sesno, pair[1].sesno);
            let window = index.window(&file, 8000, a, b)?;
            let (manifest, rows) = materialize(&service, &file, 8000, a, &pair[1], &cancel)?;
            count += rows.len();
            handle.block_on(index.publish(&window, manifest, &rows, &file, &fp, &cancel))?;
            ensure!(
                handle
                    .block_on(index.load(&window, &ViewQuery::default()))?
                    .context("窗口未完成")?
                    .1
                    .len()
                    == rows.len()
            );
        }
        println!(
            "AMS8000 windows={} rows={} build_ms={}",
            end - begin,
            count,
            start.elapsed().as_millis()
        );
        let mut base_times = vec![];
        let mut index_times = vec![];
        // 首次预热独立记时，避免把不同的预热次序混入重复查询的延迟分布。
        let warm = ViewQuery {
            dbnum: 8000,
            view: View::Saves,
            a: Some(chain[begin].sesno),
            b: Some(1945),
            noun: Some("EQUI".into()),
            change_type: Some(ChangeType::Added),
            ..Default::default()
        };
        let start_cold = Instant::now();
        let indexed_first = read_with_cancel(warm.clone(), 1945, &service, &cancel, Some(&index))?;
        println!("AMS8000 cold_us={}", start_cold.elapsed().as_micros());
        let orig_first = read_with_cancel(warm, 1945, &service, &cancel, None)?;
        ensure!(serde_json::to_value(orig_first)? == serde_json::to_value(indexed_first)?);
        let hit_baseline = index
            .verified_hits
            .load(std::sync::atomic::Ordering::Relaxed);
        for i in 0..40 {
            let mut q = ViewQuery {
                dbnum: 8000,
                a: Some(chain[begin].sesno),
                b: Some(1945),
                view: View::Saves,
                limit: Some(30),
                ..Default::default()
            };
            match i % 5 {
                0 => q.name_contains = Some("suite".into()),
                1 => {
                    q.noun = Some("EQUI".into());
                    q.change_type = Some(ChangeType::Added);
                }
                2 => {
                    q.site = Some("/AIOS-SUITE-8000".into());
                    q.name_contains = Some("AIOS".into());
                }
                3 => q.name_contains = Some("not-present".into()),
                _ => q.noun = Some("BOX".into()),
            }
            loop {
                let before = Instant::now();
                let original = read_with_cancel(q.clone(), 1945, &service, &cancel, None)?;
                base_times.push(before.elapsed().as_micros());
                let before = Instant::now();
                let actual = read_with_cancel(q.clone(), 1945, &service, &cancel, Some(&index))?;
                index_times.push(before.elapsed().as_micros());
                ensure!(
                    serde_json::to_value(&original)? == serde_json::to_value(&actual)?,
                    "AMS8000 查询结果不一致 {q:?}"
                );
                let Some(token) = original.saves.unwrap().continuation else {
                    break;
                };
                q.continuation = Some(token);
            }
        }
        let hits = index
            .verified_hits
            .load(std::sync::atomic::Ordering::Relaxed)
            - hit_baseline;
        println!("AMS8000 verified_hits={hits}");
        ensure!(hits >= (end - begin) * 32, "大部分查询应命中持久化索引");
        for (label, mut samples) in [("direct", base_times), ("indexed", index_times)] {
            samples.sort_unstable();
            println!(
                "AMS8000 {label} samples={} p50_us={} p95_us={}",
                samples.len(),
                samples[samples.len() / 2],
                samples[samples.len() * 95 / 100]
            );
        }
        Ok(())
    })
    .await??;
    Ok(())
}

/// 大于热缓存上限的窗口必须走词段与类型求交。分页与统计必须对同一候选集生效。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_window_uses_disk_postings_and_preserves_old_name_scope() -> anyhow::Result<()> {
    let index = ChangeIndex::new(database().await?, "large", "ALL", "N");
    index.install().await?;
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete");
    let extracted = fixture::verify_and_extract(&fixture_dir)?;
    let file = extracted.path_for_role("parent_deleted")?;
    let win = index.window(&file, 8000, 24, 25)?;
    let fp = source_fingerprint(&file)?;
    let cancel = CancelToken::new();
    let rows: Rows = (1..=640u32)
        .map(|id| {
            let key = (24384, id);
            let event = Event {
                refno: key_text(key),
                name: format!("/R-{id:04}"),
                noun: if id % 2 == 0 { "EQUI" } else { "PIPE" }.to_owned(),
                modified_at: None,
                change_type: if id % 3 == 0 {
                    ChangeType::Deleted
                } else {
                    ChangeType::Modified
                },
            };
            let link = Link {
                key,
                previous_name: (id % 5 == 0 && id % 3 != 0).then(|| format!("/泵房-MOTOR-{id:04}")),
                ancestors: vec![key, (24384, 9000 + id % 4)],
                reason: "元数据变化".to_owned(),
            };
            (event, link)
        })
        .collect();
    let mut state = manifest(rows.len());
    (state.a, state.b) = (24, 25);
    let started = Instant::now();
    index
        .publish(&win, state, &rows, &file, &fp, &cancel)
        .await?;
    let build = started.elapsed().as_millis();
    let mut query = ViewQuery {
        dbnum: 8000,
        view: View::Saves,
        name_contains: Some("泵房-motor".into()),
        noun: Some(" equi ".into()),
        change_type: Some(ChangeType::Modified),
        root_refno: Some("24384/9000".into()),
        limit: Some(7),
        ..Default::default()
    };
    query.normalize()?;
    let expected: Vec<String> = (1..=640u32)
        .filter(|id| id % 20 == 0 && id % 3 != 0)
        .map(|id| format!("24384/{id}"))
        .collect();
    let (_, candidates) = index.load(&win, &query).await?.context("缺少大窗口")?;
    ensure!(candidates.len() < rows.len() && candidates.len() >= expected.len());
    let candidate_count = candidates.len();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let report=ViewReport{dbnum:8000, a:Some(24),b:Some(25),..query.empty_report()};
        let mut found=Vec::new();
        let mut latencies=Vec::new();
        loop {
            let start=Instant::now();
            let page=index.page(&file,&query,&report,&cancel)?.context("未读到已发布大窗口")?;
            latencies.push(start.elapsed().as_micros());
            ensure!(page.total==expected.len() && page.modified==page.total && page.added+page.deleted==0);
            found.extend(page.items.into_iter().map(|row|row.new_refno.unwrap()));
            let Some(cursor)=page.next_cursor else {break};
            ensure!(cursor>query.cursor);
            query.cursor=cursor;
        }
        ensure!(found==expected);
        ensure!(index.recent.lock().unwrap().iter().all(|entry|entry.rows.is_none()));
        println!("LARGE rows=640 candidates={candidate_count} matched={} pages={} build_ms={build} first_us={}",
            expected.len(),latencies.len(),latencies[0]);
        Ok(())
    }).await??;
    drop(extracted);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_resume_follows_watermark_and_skips_published_windows() -> anyhow::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete");
    let extracted = fixture::verify_and_extract(&directory)?;
    let file = extracted.path_for_role("parent_deleted")?;
    let index = ChangeIndex::new(database().await?, "replay", "ALL", "N");
    index.install().await?;
    let root = extracted.root.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let svc = service(&file, root);
        let rt = Handle::current();
        let chain = session_chain(&file)?;
        let first = chain
            .iter()
            .position(|s| s.sesno == 25)
            .context("缺少保存 25")?;
        let latest = chain
            .iter()
            .position(|s| s.sesno == 26)
            .context("缺少保存 26")?;
        ensure!(first + 1 == latest);
        let prev = index.window(&file, 8000, 24, 25)?;
        let future = index.window(&file, 8000, 25, 26)?;
        let (source, left, incomplete) =
            index.step_on_source(&svc, 8000, 25, None, CancelToken::new())?;
        ensure!(!incomplete && left == first - 1);
        ensure!(rt.block_on(index.manifest(&prev))?.is_some());
        ensure!(rt.block_on(index.manifest(&future))?.is_none());
        let (source, left, incomplete) =
            index.step_on_source(&svc, 8000, 26, Some((source, 25, left)), CancelToken::new())?;
        ensure!(!incomplete && left == first);
        ensure!(rt.block_on(index.manifest(&future))?.is_some());
        // 重启丢弃内存进度后，已发布的两个保存窗口都应跳过。
        let restarted = ChangeIndex::new(index.db.clone(), "replay", "ALL", "N");
        let (_, resumed, incomplete) =
            restarted.step_on_source(&svc, 8000, 26, None, CancelToken::new())?;
        ensure!(!incomplete && resumed < left);
        let request = ViewQuery {
            dbnum: 8000,
            view: View::Saves,
            a: Some(24),
            b: Some(26),
            ..Default::default()
        };
        let err =
            read_with_cancel(request, 25, &svc, &CancelToken::new(), Some(&restarted)).unwrap_err();
        ensure!(err.code == "SESSION_NOT_FOUND");
        ensure!(source == source_fingerprint(&file)?);
        Ok(())
    })
    .await??;
    drop(extracted);
    Ok(())
}

#[path = "scale.rs"]
mod scale;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn directory_boundaries_missing_block_and_old_manifest() -> anyhow::Result<()> {
    let index = ChangeIndex::new(database().await?, "page-boundary", "ALL", "T");
    index.install().await?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete");
    let extracted = fixture::verify_and_extract(&directory)?;
    let file = extracted.path_for_role("parent_deleted")?;
    let fp = source_fingerprint(&file)?;
    let win = index.window(&file, 8000, 24, 25)?;
    let cancel = CancelToken::new();
    let rows: Rows = (1..=4131u32)
        .map(|id| {
            let key = (24384, id);
            let event = Event {
                refno: key_text(key),
                name: format!("/M-{id}"),
                noun: if id % 7 == 0 { "EQUI" } else { "PIPE" }.into(),
                change_type: match id % 3 {
                    0 => ChangeType::Added,
                    1 => ChangeType::Modified,
                    _ => ChangeType::Deleted,
                },
                modified_at: None,
            };
            (
                event,
                Link {
                    key,
                    previous_name: (id % 3 == 1).then(|| format!("/旧名-{id}")),
                    ancestors: vec![(24384, 6000 + id % 2), key],
                    reason: "test".into(),
                },
            )
        })
        .collect();
    let mut m = manifest(rows.len());
    (m.a, m.b) = (24, 25);
    let mut legacy = serde_json::to_value(&m)?;
    legacy.as_object_mut().unwrap().remove("directory");
    let old: Manifest = serde_json::from_value(legacy)?;
    ensure!(old.directory.is_none());
    index.publish(&win, m, &rows, &file, &fp, &cancel).await?;
    let current = index.manifest(&win).await?.context("未发布")?;
    let dir = current.directory.as_ref().context("缺少目录")?;
    let all = ViewQuery {
        dbnum: 8000,
        view: View::Saves,
        ..Default::default()
    };
    for (name, noun, change, scope, cursor, limit) in [
        (None, None, None, None, 2045, 9),
        (None, None, None, None, 2048, 100),
        (None, None, None, None, 4000, 120),
        (None, None, None, None, 4095, 2),
        (None, None, None, None, 4130, 1),
        (None, None, None, None, usize::MAX, 100),
        (None, None, None, None, 4103, 100),
        (None, None, None, None, 4131, 100),
        (None, None, Some(ChangeType::Deleted), None, 680, 11),
        (None, None, Some(ChangeType::Modified), None, 1361, 500),
        (
            Some("旧名"),
            Some("EQUI"),
            Some(ChangeType::Modified),
            Some((24384, 6001)),
            22,
            23,
        ),
        (Some("M-"), Some("PIPE"), None, None, 1998, 110),
        (None, Some("NOTHERE"), None, None, 0, 100),
    ] {
        let q = ViewQuery {
            noun: noun.map(str::to_owned),
            change_type: change,
            name_contains: name.map(str::to_owned),
            cursor,
            limit: Some(limit),
            ..all.clone()
        };
        let mut out = q.empty_report();
        let scope: Vec<Key> = scope.into_iter().collect();
        let actual = index
            .indexed_page(&win, &current, dir, &q, &scope, &mut out, &cancel)
            .await?;
        let expected: Vec<_> = rows
            .iter()
            .filter(|(e, l)| {
                noun.is_none_or(|v| v == e.noun)
                    && change.is_none_or(|v| v == e.change_type)
                    && name.is_none_or(|v| {
                        e.name.contains(v)
                            || l.previous_name.as_ref().is_some_and(|o| o.contains(v))
                    })
                    && scope.iter().all(|v| l.ancestors.contains(v))
            })
            .collect();
        assert_eq!(expected.len(), out.total);
        let count = |kind| {
            expected
                .iter()
                .filter(|(e, _)| e.change_type == kind)
                .count()
        };
        assert_eq!(
            (out.added, out.modified, out.deleted),
            (
                count(ChangeType::Added),
                count(ChangeType::Modified),
                count(ChangeType::Deleted)
            )
        );
        assert!(
            actual.iter().map(|(_, l)| l.key).eq(expected
                .iter()
                .skip(cursor)
                .take(limit)
                .map(|(_, l)| l.key))
        );
        assert_eq!(
            out.next_cursor,
            (cursor.saturating_add(actual.len()) < expected.len())
                .then_some(cursor.saturating_add(actual.len()))
        );
    }
    let stop = CancelToken::new();
    stop.cancel();
    assert!(
        index
            .indexed_page(
                &win,
                &current,
                dir,
                &all,
                &[],
                &mut all.empty_report(),
                &stop
            )
            .await
            .is_err()
    );
    index
        .db
        .query("DELETE type::thing('element_change_page',[$win,0])")
        .bind(("win", win.clone()))
        .await?
        .check()?;
    assert!(
        index
            .indexed_page(
                &win,
                &current,
                dir,
                &all,
                &[],
                &mut all.empty_report(),
                &cancel
            )
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_rebuilds_a_pre_directory_window_and_does_not_pin_old_manifest()
-> anyhow::Result<()> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/issues/issue-019-cross-session-parent-child-delete");
    let extracted = fixture::verify_and_extract(&directory)?;
    let file = extracted.path_for_role("parent_deleted")?;
    let index = ChangeIndex::new(database().await?, "upgrade", "ALL", "test");
    index.install().await?;
    let win = index.window(&file, 8000, 25, 26)?;
    index.db
        .query("UPSERT type::thing('element_change_window',$win) CONTENT {a:25,b:26,count:600,old_sites:[],new_sites:[]}")
        .bind(("win", win.clone()))
        .await?
        .check()?;
    let root = extracted.root.clone();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let service = service(&file, root);
        let (_, old, _) = index.lookup(&file, 8000, 25, 26, None)?.unwrap();
        assert!(old.directory.is_none() && old.count == 600);
        let (_, _, incomplete) =
            index.step_on_source(&service, 8000, 26, None, CancelToken::new())?;
        ensure!(!incomplete);
        let (_, updated, _) = index.lookup(&file, 8000, 25, 26, None)?.unwrap();
        assert_eq!(updated.count, 2);
        Ok(())
    })
    .await??;
    drop(extracted);
    Ok(())
}
