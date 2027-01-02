//! 按实际保存链运行。仅在显式指定独立测试库和只读文件时写入测试命名空间。
use super::*;
use std::sync::atomic::Ordering;

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "需要独立的临时 RocksDB 和本地设计库副本"]
async fn check_installed_history_index() -> anyhow::Result<()> {
    let path = PathBuf::from(std::env::var("AIOS_INDEX_FILES")?);
    let phase = std::env::var("AIOS_INDEX_PHASE")?;
    let ids = std::env::var("AIOS_INDEX_DBS")?;
    ensure!(
        matches!(phase.as_str(), "write" | "read"),
        "只接受 write 或 read"
    );
    ensure!(
        std::env::var_os("AIOS_CHANGE_TEST_DB").is_some(),
        "请提供单独的验收实例"
    );
    let db = database().await?;
    let idx = ChangeIndex::new(db, "AMS-site-validation", "ALL", "test");
    idx.install().await?;
    let cancel = CancelToken::new();
    tokio::task::spawn_blocking(move || run_scale_check(path, &phase, &ids, idx, cancel)).await??;
    Ok(())
}

fn run_scale_check(
    path: PathBuf,
    phase: &str,
    ids: &str,
    idx: ChangeIndex,
    cancel: CancelToken,
) -> anyhow::Result<()> {
    let rt = Handle::current();
    for id in ids.split(',') {
        let dbnum = id.parse::<u32>()?;
        let file = path.join(format!("ams{dbnum}_0001"));
        ensure!(file.metadata()?.permissions().readonly());
        let head = aios_e3d_record::db_file_header::DbFileHeader::read(&file)?;
        ensure!(u32::try_from(head.dbnum)? == dbnum);
        let svc = E3dModelService::from_source_files(
            vec![DbPin {
                dbnum: head.dbnum,
                db_type: head.db_type,
                file: file.clone(),
                sesno: None,
            }],
            InMemoryCataLocator::from_parts(Default::default(), Default::default()),
            path.clone(),
        )?;
        let chain = session_chain(&file)?;
        let applied = chain.last().context("无保存")?.sesno;
        let start = Instant::now();
        ensure!(chain.len() >= 2, "至少需要两次保存");
        let mut pos = chain.len() - 1;
        let mut missing = 0usize;
        let fp = source_fingerprint(&file)?;
        println!(
            "BEGIN db={dbnum} first={} last={applied} count={} size={}",
            chain[0].sesno,
            pos,
            file.metadata()?.len()
        );
        let mut progress = None;
        if phase != "read" {
            while pos > 0 {
                let elapsed = Instant::now();
                let (source, remaining, incomplete) =
                    idx.step_on_source(&svc, dbnum, applied, progress, cancel.clone())?;
                ensure!(remaining < pos);
                if incomplete {
                    missing += 1;
                }
                progress = Some((source, applied, remaining));
                if remaining % 10 == 0 || incomplete || elapsed.elapsed().as_secs() >= 1 {
                    println!(
                        "STEP db={dbnum} b={} remaining={remaining} incomplete={incomplete} ms={}",
                        chain[remaining + 1].sesno,
                        elapsed.elapsed().as_millis()
                    );
                }
                pos = remaining;
            }
        }
        let built = start.elapsed().as_millis();
        let mut max_rows = 0;
        let mut events = 0;
        let mut actual = 0;
        let mut largest = 0;
        let mut deleted = None;
        let mut renamed = None;

        for (i, pair) in chain.windows(2).enumerate().rev() {
            let win = idx.window(&file, dbnum, pair[0].sesno, pair[1].sesno)?;
            let Some(meta) = rt.block_on(idx.manifest(&win))? else {
                continue;
            };
            actual += 1;
            events += meta.count;
            if meta.count > max_rows {
                largest = i + 1;
                max_rows = meta.count;
            }
            if meta.count > 0 && meta.count <= 1024 && (deleted.is_none() || renamed.is_none()) {
                let (_, rows) = rt
                    .block_on(idx.load(&win, &ViewQuery::default()))?
                    .context("清单缺失")?;
                for (e, link) in rows {
                    if e.change_type == ChangeType::Deleted && !e.name.is_empty() {
                        deleted = Some((i + 1, e.name.clone(), e.noun.clone()));
                    }
                    if let Some(old) = link.previous_name
                        && !old.is_empty()
                    {
                        renamed = Some((i + 1, old, e.noun.clone()));
                    }
                }
            }
        }
        println!(
            "COVER db={dbnum} applied={applied} expected={} published={actual} events={events} largest={max_rows} pos={largest} missing={missing} build_ms={built} audit_ms={} deleted={} renamed={}",
            chain.len() - 1,
            start.elapsed().as_millis() - built,
            deleted.is_some(),
            renamed.is_some()
        );
        ensure!(actual == chain.len() - 1 && missing == 0, "未完全回填");
        if largest == 0 {
            continue;
        }
        let top = chain.len() - 1;
        let queries = [
            ("latest", top, String::new(), String::new(), None),
            ("largest", largest, String::new(), String::new(), None),
            ("name", largest, "PUMP".into(), String::new(), None),
            ("noun", largest, String::new(), "EQUI".into(), None),
            (
                "combined",
                largest,
                "P".into(),
                "EQUI".into(),
                Some(ChangeType::Added),
            ),
            (
                "deleted",
                deleted.as_ref().map_or(top, |e| e.0),
                deleted.as_ref().map_or(String::new(), |e| e.1.clone()),
                deleted.as_ref().map_or(String::new(), |e| e.2.clone()),
                Some(ChangeType::Deleted),
            ),
            (
                "renamed",
                renamed.as_ref().map_or(top, |e| e.0),
                renamed.as_ref().map_or(String::new(), |e| e.1.clone()),
                renamed.as_ref().map_or(String::new(), |e| e.2.clone()),
                Some(ChangeType::Modified),
            ),
        ];
        for (kind, at, name, noun, change) in queries {
            if (kind == "deleted" && deleted.is_none()) || (kind == "renamed" && renamed.is_none())
            {
                continue;
            }
            let q = ViewQuery {
                dbnum,
                a: Some(chain[at - 1].sesno),
                b: Some(chain[at].sesno),
                view: View::Saves,
                limit: Some(100),
                name_contains: (!name.is_empty()).then_some(name),
                noun: (!noun.is_empty()).then_some(noun),
                change_type: change,
                ..Default::default()
            };
            let cold = ChangeIndex::new(idx.db.clone(), "AMS-site-validation", "ALL", "test");
            let started = Instant::now();
            let first = read_with_cancel(q.clone(), applied, &svc, &cancel, Some(&cold))?;
            let cold_us = started.elapsed().as_micros();
            let started = Instant::now();
            let reference = read_with_cancel(q.clone(), applied, &svc, &cancel, None)?;
            let original_us = started.elapsed().as_micros();
            let expected = serde_json::to_value(&reference)?;
            ensure!(
                serde_json::to_value(&first)? == expected,
                "原始结果不一致 {dbnum} {kind}"
            );
            let mut latencies = Vec::new();
            let n = 20;
            for _ in 0..n {
                let started = Instant::now();
                let got = read_with_cancel(q.clone(), applied, &svc, &cancel, Some(&cold))?;
                latencies.push(started.elapsed().as_micros());
                ensure!(
                    serde_json::to_value(&got)? == expected,
                    "重复查询不一致 {dbnum} {kind}"
                );
            }
            latencies.sort_unstable();
            ensure!(
                cold.verified_hits.load(Ordering::Relaxed) == n + 1,
                "索引回退 db={dbnum} kind={kind}"
            );
            println!(
                "QUERY db={dbnum} label={kind} a={} b={} returned={} total={} first_us={cold_us} original_us={original_us} p95_us={} checks={} hits={} parity=ok",
                chain[at - 1].sesno,
                chain[at].sesno,
                first.items.len(),
                first
                    .saves
                    .as_ref()
                    .unwrap()
                    .groups
                    .iter()
                    .map(|g| g.total)
                    .sum::<usize>(),
                latencies[n * 95 / 100],
                n + 1,
                cold.verified_hits.load(Ordering::Relaxed)
            );
        }
        ensure!(source_fingerprint(&file)? == fp);
        println!(
            "END db={dbnum} seconds={} complete={}",
            start.elapsed().as_secs(),
            actual == chain.len() - 1
        );
    }
    Ok(())
}
