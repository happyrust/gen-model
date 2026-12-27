//! Durable queue with fenced leases. In-process notifications only reduce latency.
use super::*;
use anyhow::{Result, ensure};
use std::sync::{LazyLock, OnceLock};
use store::Job;
use tokio::sync::Notify;

static WAKE: LazyLock<Notify> = LazyLock::new(Notify::new);
static RECOVER: LazyLock<Notify> = LazyLock::new(Notify::new);
static START: OnceLock<()> = OnceLock::new();
pub(super) fn wake() {
    WAKE.notify_one();
    RECOVER.notify_one();
}
pub(super) fn start(service: Service) {
    START.get_or_init(|| {
        // TTY is serialized by design. A long export must not prevent an
        // interrupted capture from being recovered on an unrelated library.
        tokio::spawn(consume(service.clone(), false));
        tokio::spawn(consume(service, true));
    });
}

async fn consume(site: Service, recovery: bool) {
    let db = &*aios_core::SUL_DB;
    let notify = if recovery { &*RECOVER } else { &*WAKE };
    let mut last_refresh = 0;
    loop {
        if recovery && now_ms() - last_refresh > 30_000 {
            if site.refresh(db).await.is_err() {
                log::warn!("RVM 校核配置暂时不可读");
            }
            last_refresh = now_ms();
        }
        // The first policy revision is durable. After the first enable even
        // a disabled site must keep draining its pending jobs and retries.
        let policy = site.policy_on(db).await;
        let work = std::panic::AssertUnwindSafe(async {
            if policy.as_ref().is_ok_and(|p| p.revision == 0) {
                return Ok(false);
            }
            tick(&site, db, recovery).await
        })
        .catch_unwind()
        .await;
        match work {
            Ok(Ok(true)) => continue,
            Ok(Ok(false)) => {}
            _ => log::warn!("RVM 校核队列暂不可用，稍后恢复"),
        }
        let active = policy.is_ok_and(|p| p.enabled);
        let pause = if active { 3 } else { 60 };
        tokio::select! {_=notify.notified()=>{},_=tokio::time::sleep(Duration::from_secs(pause))=>{}}
    }
}

struct Lease {
    job: Job,
    token: String,
}

async fn claim(service: &Service, db: &Db, job: Job) -> Result<Option<Lease>> {
    let token = digest(format!(
        "{}:{}:{}:{}",
        job.job_key,
        job.attempt,
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let updated:Vec<String>=db.query("UPDATE type::thing('rvm_increment_job',$key)
        SET status='running', lease_id=$lease_token, lease_until=time::millis(time::now())+90000,
         started_ms=time::millis(time::now())
        WHERE site=$site AND attempt=$attempt AND status=$observed AND (status IN ['pending','capturing']
           OR (status='running' AND lease_until < time::millis(time::now()))) RETURN VALUE job_key;")
        .bind(("key",job.job_key.clone())).bind(("site",service.site.clone()))
        .bind(("attempt",job.attempt)).bind(("observed",job.status.clone())).bind(("lease_token",token.clone())).await?.check()?.take(0)?;
    Ok((!updated.is_empty()).then_some(Lease { job, token }))
}

async fn tick(site: &Service, db: &Db, recovery: bool) -> Result<bool> {
    #[derive(serde::Deserialize)]
    struct QueueEntry {
        job_key: String,
    }
    // Separate the three states so each scan can use the status index even
    // on Surreal versions that fall back to scanning for OR predicates.
    let queries = if recovery {
        "SELECT job_key, created_ms FROM rvm_increment_job WITH INDEX idx_rvm_job_status
         WHERE site=$site AND status='capturing' AND (attempt>1 OR created_ms < time::millis(time::now())-15000)
         ORDER BY created_ms LIMIT 16;"
    } else {
        "SELECT job_key, created_ms FROM rvm_increment_job WITH INDEX idx_rvm_job_status
         WHERE site=$site AND status='running' AND lease_until < time::millis(time::now())
         ORDER BY created_ms LIMIT 1;
         SELECT job_key, created_ms FROM rvm_increment_job WITH INDEX idx_rvm_job_status
         WHERE site=$site AND status='pending' ORDER BY created_ms LIMIT 1;"
    };
    let mut response = db
        .query(queries)
        .bind(("site", site.site.clone()))
        .await?
        .check()?;
    let mut keys: Vec<QueueEntry> = response.take(0)?;
    if !recovery {
        keys.extend(response.take::<Vec<QueueEntry>>(1)?);
    }
    for QueueEntry { job_key: key } in keys {
        let Some(job) = site.get_on(db, &key).await? else {
            continue;
        };
        if recovery != (job.status == "capturing") {
            continue;
        }
        if recovery {
            let Ok(_guard) = crate::store_ops::commit_locks::try_lock_dbnum_task(job.dbnum) else {
                continue;
            };
            let reason = match store::ticket(&key, &job.payload) {
                Ok(t) if t.site == site.site && t.dbnum == job.dbnum && t.end == job.end_sesno => {
                    let capture =
                        std::panic::AssertUnwindSafe(capture::persist(db, &t)).catch_unwind();
                    match tokio::time::timeout(Duration::from_secs(90), capture).await {
                        Ok(Ok(Ok(()))) => {
                            WAKE.notify_one();
                            return Ok(true);
                        }
                        Ok(Ok(Err(e))) => capture::failure_note(&e),
                        Ok(Err(_)) => "同版取证发生异常，原增量已保留",
                        Err(_) => "同版取证超时，请检查本批范围与存储负载",
                    }
                }
                _ => "批次清单不可读或与提交不一致",
            };
            if let Some(lease) = claim(site, db, job).await? {
                finish(db, &lease, "incomplete", Some(reason), None).await?;
            }
            return Ok(true);
        }
        let Some(lease) = claim(site, db, job).await? else {
            continue;
        };
        let mut run =
            std::pin::pin!(std::panic::AssertUnwindSafe(execute(&lease.job, site)).catch_unwind());
        let mut renewal = tokio::time::interval(Duration::from_secs(25));
        renewal.tick().await;
        let result = loop {
            tokio::select! {
                result=&mut run=>break result,
                _=renewal.tick()=>{
                    let renewed:Vec<String>=db.query("UPDATE type::thing('rvm_increment_job',$key)
                        SET lease_until=time::millis(time::now())+90000
                        WHERE lease_id=$lease_token AND status='running' RETURN VALUE job_key;")
                        .bind(("key",key.clone())).bind(("lease_token",lease.token.clone())).await?.check()?.take(0)?;
                    if renewed.is_empty(){return Ok(true)}
                }
            }
        };
        match result {
            Ok(Ok(result)) => finish(db, &lease, result.status, result.note, result.report).await?,
            _ => {
                finish(
                    db,
                    &lease,
                    "failed",
                    Some("校核执行异常，原增量未被修改"),
                    None,
                )
                .await?
            }
        }
        return Ok(true);
    }
    Ok(false)
}

struct Outcome {
    status: &'static str,
    note: Option<&'static str>,
    report: Option<Report>,
}
async fn execute(job: &Job, site: &Service) -> Result<Outcome> {
    let started = std::time::Instant::now();
    let local = job.clone();
    let Ok((t, mut ev)) = tokio::task::spawn_blocking(move || store::read_evidence(&local)).await?
    else {
        return Ok(Outcome {
            status: "incomplete",
            note: Some("证据不可读或摘要不一致"),
            report: None,
        });
    };
    ensure!(
        t.site == site.site && t.dbnum == job.dbnum && t.end == job.end_sesno,
        "批次归属不符"
    );
    let original_roots = ev.roots.clone();
    let ignored_metadata = ev.exclude_db_metadata(&t.scope);
    let excluded_metadata_roots: Set = original_roots.difference(&ev.roots).cloned().collect();
    if ev.elements.is_empty()
        && ev.gaps.is_empty()
        && ev.changes.is_empty()
        && ev.instances.is_empty()
        && ev.unreadable_roots.is_empty()
        && (t.changed_count == 0 || t.scope.window_recorded)
        && ev.roots.is_empty()
    {
        return Ok(Outcome {
            status: "skipped",
            note: Some(if ignored_metadata {
                "仅库元数据变化，无需导出模型"
            } else {
                "净变更为空，无需导出"
            }),
            report: None,
        });
    }
    let dir = store::dir(&t.key)?;
    let evidence_hash = job.evidence_hash.clone().unwrap_or_default();
    let (mut report, truth, mut note, t) = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut report = Report {
            evidence_sha256: evidence_hash,
            excluded_metadata_roots,
            source_sha256: digest(&t.source_token),
            ..Default::default()
        };
        let export_started = std::time::Instant::now();
        let res = if t.rules != RULES
            || t.generator != crate::model::generator_identity::generator_fingerprint()
        {
            Err("当前规则与原批次版本不一致")
        } else {
            tty::export(&t, &ev)
        };
        report.export_ms = Some(export_started.elapsed().as_millis() as u64);
        let compare_started = std::time::Instant::now();
        let (truth, note) = match res {
            Ok(truth) => {
                let bytes = serde_json::to_vec(&truth)?;
                let hash = digest(&bytes);
                store::save(&dir.join(format!("truth-{hash}.json")), &bytes)?;
                report.att_sha256 = digest(&truth.att);
                report.rvm_sha256 = truth.rvm.clone();
                report.truth_sha256 = hash;
                (truth, None)
            }
            Err(reason) => {
                report.gap("", "attributes", "TTY", reason);
                (tty::Truth::default(), Some(reason))
            }
        };
        geometry::compare(&t, &ev, &truth, &dir.join("meshes"), &mut report);
        compare::attributes(&t, &ev, &truth, &mut report, true);
        report.finish_geometry(&ev, &t, &truth);
        report.complete(&ev);
        report.compare_ms = Some(compare_started.elapsed().as_millis() as u64);
        Ok((report, truth, note, t))
    })
    .await??;
    // Freeze first-pass results before invoking the isolated executable.
    if report.findings.iter().any(|f| !f.gap) {
        let bytes = serde_json::to_vec(&report)?;
        let path = store::dir(&t.key)?.join(format!("initial-{}.json", digest(&bytes)));
        if let Ok(Ok(hash)) = tokio::task::spawn_blocking(move || store::save(&path, &bytes)).await
        {
            report.initial_sha256 = hash;
        } else {
            note = Some("首判文件写入失败，已保留判定并跳过重算");
            report.gap("", "storage", "initial", "首判文件未能单独保存");
            diagnose::attribute_causes(&t, &truth, &mut report, None);
            report.elapsed_ms = started.elapsed().as_millis() as u64;
            return Ok(Outcome {
                status: report.verdict(),
                note,
                report: Some(report),
            });
        }
    }
    let rebuild_started = std::time::Instant::now();
    diagnose::classify(&t, &truth, &mut report).await;
    report.rebuild_ms = Some(rebuild_started.elapsed().as_millis() as u64);
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(Outcome {
        status: report.verdict(),
        note,
        report: Some(report),
    })
}

async fn finish(
    db: &Db,
    lease: &Lease,
    status: &str,
    note: Option<&str>,
    report: Option<Report>,
) -> Result<()> {
    let job = &lease.job;
    let mut summary = None;
    let mut hash = None;
    let mut status = status.to_string();
    let mut note = note.map(str::to_string);
    if let Some(mut report) = report {
        let key = job.job_key.clone();
        report.evidence_bytes = tokio::task::spawn_blocking(move || {
            store::dir(&key)
                .ok()
                .and_then(|dir| store::evidence_bytes(&dir))
        })
        .await
        .ok()
        .flatten();
        // Retain the decision even when the evidence volume fills up.
        summary = Some(report.summary());
        let bytes = serde_json::to_vec(&report)?;
        let key = job.job_key.clone();
        match tokio::task::spawn_blocking(move || {
            store::save(
                &store::dir(&key)?.join(format!("report-{}.json", digest(&bytes))),
                &bytes,
            )
        })
        .await?
        {
            Ok(h) => {
                hash = Some(h);
            }
            Err(_) => {
                if status != "different" {
                    status = "failed".into();
                }
                note = Some("报告持久化失败，原始证据和判定摘要已保留".into());
            }
        }
    }
    db.query("BEGIN TRANSACTION;
        LET $saved = (UPDATE type::thing('rvm_increment_job',$key)
            SET status=$status, finished_ms=time::millis(time::now()), lease_until=NONE, lease_id=NONE,
                first_status=IF attempt=1 THEN $status ELSE first_status END,
                last_export_ms=IF $exported THEN time::millis(time::now()) ELSE last_export_ms END,
                summary=$summary, note=$note
            WHERE lease_id=$lease_token AND status='running' AND attempt=$attempt RETURN AFTER);
        IF array::len($saved) = 1 {
            CREATE type::thing('rvm_increment_attempt',[$key,$attempt])
            SET site=$saved[0].site, job_key=$key, attempt=$attempt, status=$status,
                started_ms=$saved[0].started_ms, finished_ms=$saved[0].finished_ms,
                summary=$summary, note=$note, report_hash=$hash;
        };
        COMMIT TRANSACTION;")
        .bind(("key",job.job_key.clone())).bind(("lease_token",lease.token.clone())).bind(("attempt",job.attempt))
        .bind(("exported", summary.as_ref().is_some_and(|s| s["rvm_files"].as_u64().unwrap_or_default() > 0
            && s["rvm_files"] == s["expected_roots"])))
        .bind(("status",status)).bind(("summary",summary)).bind(("note",note)).bind(("hash",hash)).await?.check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn committed_window_is_visible_before_export_and_retries_read_only_original_bytes()
    -> Result<()> {
        use aios_increment::{
            task_end::{TaskEnd, commit_with_verification_on},
            write_state::{WriteIntent, mark_writing_on},
        };
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("v").use_db("outbox").await?;
        let site = Service::new("Fixture", "ALL", "test");
        let mut t = test_ticket();
        site.configure_on(
            &db,
            Policy {
                revision: 0,
                ..t.policy.clone()
            },
        )
        .await?;
        t.key = digest(format!(
            "verification-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        // No external Design process or production data in this test.
        t.generator = "older-test-generator".into();
        let key = t.key.clone();
        let dir = store::dir(&key)?;
        let parent = dir.parent().unwrap();
        std::fs::create_dir_all(parent)?;
        let sandbox = tempfile::Builder::new()
            .prefix(&key)
            .rand_bytes(0)
            .tempdir_in(parent)?;
        assert_eq!(sandbox.path(), dir);
        let job = VerificationOutbox {
            job_key: key.clone(),
            site: site.site.clone(),
            task_id: t.task_id.clone(),
            dbnum: 8000,
            start_sesno: 725,
            end_sesno: 727,
            revision: 1,
            payload: store::encode_ticket(t.clone()).1,
        };
        db.query("CREATE dbnum_watermark:8000 SET dbnum=8000,applied_sesno=727,model_sesno=725;")
            .await?
            .check()?;
        mark_writing_on(&db, 8000, 725, 731, WriteIntent::ApplyWindow).await?;
        let end = TaskEnd {
            dbnum: 8000,
            target_sesno: 731,
            data: None,
            target_time: None,
            model: None,
            model_base_sesno: Some(725),
        };
        commit_with_verification_on(&db, &end, "test", 1024 * 1024, None, &job).await?;
        let list = site
            .list_on(
                &db,
                Filter {
                    dbnum: Some(8000),
                    sesno: Some(727),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(list["items"][0]["status"], "capturing");
        assert_eq!(list["items"][0]["end_sesno"], 727);
        assert_eq!(
            site.list_on(
                &db,
                Filter {
                    sesno: Some(728),
                    ..Default::default()
                }
            )
            .await?["total"],
            0
        );
        assert!(
            site.detail_on(&db, &key, DetailFilter::default(), true)
                .await
                .is_err()
        );
        let mut ev = Evidence::default();
        ev.elements.insert(
            "24384/12".into(),
            Element {
                deleted: true,
                ..Default::default()
            },
        );
        ev.stored.insert("24384/12".into(), Stored::default());
        let data = serde_json::to_vec(&ev)?;
        let file = dir.join(format!("{}.json", digest(&data)));
        let hash = store::save(&file, &data)?;
        let stale = site.get_on(&db, &key).await?.unwrap();
        capture::publish(&db, &t, hash.clone(), 0).await?;
        assert!(claim(&site, &db, stale).await?.is_none());
        assert!(tick(&site, &db, false).await?);
        let first = site
            .detail_on(
                &db,
                &key,
                DetailFilter {
                    attempt: Some(1),
                    ..Default::default()
                },
                true,
            )
            .await?;
        assert_eq!(first["summary"]["verdict"], "incomplete");
        assert_eq!(first["report"]["evidence_sha256"], hash);
        assert_eq!(first["attempts"][0]["attempt"], 1);
        let filtered = site
            .list_on(
                &db,
                Filter {
                    status: Some("incomplete".into()),
                    dbnum: Some(8000),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(filtered["total"], 1);
        assert_eq!(filtered["items"][0]["job_key"], key);
        assert!(first["manifest"].get("source_token").is_none());
        assert!(
            first["report"]["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["field"] == "TTY")
        );
        let filtered = site
            .detail_on(
                &db,
                &key,
                DetailFilter {
                    field: Some("ATTLIST".into()),
                    ..Default::default()
                },
                false,
            )
            .await?;
        assert_eq!(filtered["total"], 1);
        for gap in [true, false] {
            let details = site
                .detail_on(
                    &db,
                    &key,
                    DetailFilter {
                        gap: Some(gap),
                        ..Default::default()
                    },
                    false,
                )
                .await?;
            assert_eq!(details["total"].as_u64().unwrap() > 0, gap);
            assert!(
                details["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|f| f["gap"] == gap)
            );
        }
        db.query("UPDATE dbnum_watermark:8000 SET applied_sesno=731;")
            .await?
            .check()?;
        std::fs::write(&file, b"changed")?;
        assert_eq!(site.retry_on(&db, &key).await?["attempt"], 2);
        assert!(tick(&site, &db, false).await?);
        let latest = site
            .detail_on(&db, &key, DetailFilter::default(), false)
            .await?;
        assert_eq!(latest["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(latest["job"]["status"], "incomplete");
        assert!(latest["job"]["note"].as_str().unwrap().contains("摘要"));
        let old = site
            .detail_on(
                &db,
                &key,
                DetailFilter {
                    attempt: Some(1),
                    ..Default::default()
                },
                true,
            )
            .await?;
        assert_eq!(first["report"], old["report"]);
        // Another attempt may carry concrete storage errors even without
        // external TTY. An unavailable diagnosis must not hide those errors.
        std::fs::write(&file, &data)?;
        ev.stored.get_mut("24384/12").unwrap().pe = json!({"deleted":false});
        let bad = serde_json::to_vec(&ev)?;
        let bad_hash = store::save(&dir.join(format!("{}.json", digest(&bad))), &bad)?;
        let mut item = site.get_on(&db, &key).await?.unwrap();
        item.evidence_hash = Some(bad_hash);
        let result = execute(&item, &site).await?;
        assert_eq!(result.status, "different");
        let report = result.report.unwrap();
        assert_eq!(report.diagnosis_status, "unavailable");
        assert_eq!(report.samples.len(), 1);
        let initial = std::fs::read(dir.join(format!("initial-{}.json", report.initial_sha256)))?;
        assert_eq!(digest(&initial), report.initial_sha256);
        let original: Report = serde_json::from_slice(&initial)?;
        assert_eq!(original.verdict(), "different");
        assert_eq!(original.storage, report.storage);
        Ok(())
    }
    #[test]
    fn login_metadata_cannot_mask_a_design_change_or_a_model_write() {
        let mut ev = Evidence::default();
        for (id, noun, old) in [
            ("a", "DBMETA", "DBMETA"),
            ("b", "DBMDAT", "DBMDAT"),
            ("c", "EQUI", "EQUI"),
            ("d", "DBMDAT", "BOX"),
            ("e", "DBMDAT", "DBMDAT"),
        ] {
            ev.elements.insert(
                id.into(),
                Element {
                    noun: noun.into(),
                    old_noun: Some(old.into()),
                    ..Default::default()
                },
            );
            ev.changes.insert(id.into());
            ev.roots.insert(id.into());
        }
        let mut scope = Scope::default();
        scope.targets.insert("e".into());
        assert!(ev.exclude_db_metadata(&scope));
        assert_eq!(ev.changes, Set::from(["c".into(), "d".into(), "e".into()]));
        assert_eq!(ev.roots, ev.changes);
        assert_eq!(ev.elements.len(), 3);
    }

    #[test]
    fn only_standalone_unclaimed_mnum_is_outside_the_model() {
        let mut ev = Evidence::default();
        let mut scope = Scope::default();
        for key in [
            "system",
            "target",
            "converted",
            "inst",
            "parent",
            "child",
            "unreadable",
            "linked",
        ] {
            ev.elements.insert(
                key.into(),
                Element {
                    noun: "MNUM".into(),
                    old_noun: Some(if key == "converted" { "BOX" } else { "MNUM" }.into()),
                    owner: (key == "parent").then(|| "other".into()),
                    members: if key == "child" {
                        vec!["other".into()]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                },
            );
            ev.roots.insert(key.into());
            ev.root_of.insert(key.into(), key.into());
        }
        scope.targets.insert("target".into());
        ev.instances.push(Instance {
            refno: "inst".into(),
            ..Default::default()
        });
        ev.unreadable_roots.insert("unreadable".into());
        ev.stored.insert(
            "linked".into(),
            Stored {
                children: vec!["other".into()],
                ..Default::default()
            },
        );
        assert!(ev.exclude_db_metadata(&scope));
        assert_eq!(ev.roots.len(), 7);
        assert!(!ev.roots.contains("system"));
        assert!(!ev.root_of.contains_key("system"));
    }

    #[tokio::test]
    async fn recovered_lease_is_fenced_retries_append_and_sites_are_isolated() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("verify").use_db("jobs").await.unwrap();
        let site = Service::new("X", "A", "N");
        let other = Service::new("X", "B", "N");
        let key = digest("job");
        db.query(
            "CREATE type::thing('rvm_increment_job',$key) SET job_key=$key,site=$site,
            task_id='t',dbnum=8000,start_sesno=24,end_sesno=25,revision=1,payload='x',
            status='pending',attempt=1,created_ms=1;",
        )
        .bind(("key", key.clone()))
        .bind(("site", site.site.clone()))
        .await
        .unwrap()
        .check()
        .unwrap();
        assert!(other.get_on(&db, &key).await.unwrap().is_none());
        let job = site.get_on(&db, &key).await.unwrap().unwrap();
        let old = claim(&site, &db, job.clone()).await.unwrap().unwrap();
        assert!(claim(&site, &db, job.clone()).await.unwrap().is_none());
        db.query("UPDATE rvm_increment_job SET lease_until=0;")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert!(claim(&site, &db, job.clone()).await.unwrap().is_none());
        let expired = site.get_on(&db, &key).await.unwrap().unwrap();
        let live = claim(&site, &db, expired).await.unwrap().unwrap();
        finish(&db, &old, "passed", None, None).await.unwrap();
        assert_eq!(
            site.get_on(&db, &key).await.unwrap().unwrap().status,
            "running"
        );
        finish(&db, &live, "incomplete", None, None).await.unwrap();
        assert_eq!(site.retry_on(&db, &key).await.unwrap()["attempt"], 2);
        assert!(site.retry_on(&db, &key).await.is_err());
        assert!(!tick(&site, &db, false).await.unwrap());
        assert!(tick(&site, &db, true).await.unwrap());
        let items = site.list_on(&db, Filter::default()).await.unwrap();
        assert_eq!(items["total"], 1);
        assert_eq!(items["items"][0]["status"], "incomplete");
        assert!(items["items"][0].get("payload").is_none());
        let attempts: Vec<u32> = db
            .query("SELECT VALUE attempt FROM rvm_increment_attempt ORDER BY attempt;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(attempts, [1, 2]);
    }
}
