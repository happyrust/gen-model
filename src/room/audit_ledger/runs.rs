//! 手动任务按轮隔离。报告目录由后端选择，外部只能提交数字任务编号。
use super::evidence::{Checked, Counts};
use super::*;
use sha2::{Digest, Sha256};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, serde::Serialize)]
pub struct Ticket {
    pub run_id: String,
    pub dbnum: u32,
    pub roots: usize,
}
#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct Run {
    #[serde(flatten)]
    pub ticket: Ticket,
    pub status: &'static str,
    pub generation: String,
    pub watermark: Value,
    pub started_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    #[serde(flatten)]
    pub counts: Counts,
    #[serde(skip)]
    digest: Sha256,
    pub empty_roots: usize,
    pub distinct_elements: usize,
    pub scanned_roots: usize,
    pub shared_elements: usize,
    pub processed: usize,
    pub failed_roots: usize,

    pub error: Option<String>,
    #[serde(skip)]
    pub cancel: Arc<AtomicBool>,
}

#[cfg(test)]
thread_local! {
    static REPORT_BASE:tempfile::TempDir=tempfile::tempdir().unwrap();
}

#[cfg(test)]
fn base() -> PathBuf {
    REPORT_BASE.with(|d| d.path().to_owned())
}

#[cfg(not(test))]
fn base() -> PathBuf {
    let project = &aios_core::get_db_option().project_name;
    let encoded = project
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    PathBuf::from("output/room-audit").join(format!("project-{encoded}"))
}

fn dir(id: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !id.is_empty() && id.len() <= 40 && id.bytes().all(|x| x.is_ascii_digit()),
        "无效任务编号"
    );
    Ok(base().join(id))
}

pub(super) async fn watermark(dbnum: u32) -> anyhow::Result<Value> {
    let sql = format!(
        "SELECT applied_sesno, model_sesno, state_revision, model_room_generation FROM dbnum_watermark:{dbnum};"
    );
    #[derive(serde::Deserialize, serde::Serialize)]
    struct Watermark {
        applied_sesno: Option<i64>,
        model_sesno: Option<i64>,
        state_revision: Option<i64>,
        model_room_generation: Option<String>,
    }
    let rows: Vec<Watermark> = aios_core::SUL_DB.query(sql).await?.check()?.take(0)?;
    Ok(serde_json::to_value(rows.into_iter().next())?)
}

impl Run {
    pub fn new(dbnum: u32, roots: usize, generation: String, watermark: Value) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_string();
        Self {
            ticket: Ticket {
                run_id: id,
                dbnum,
                roots,
            },
            status: "queued",
            generation,
            watermark,
            started_at_ms: chrono::Utc::now().timestamp_millis() as u64,
            finished_at_ms: None,
            counts: Counts::default(),
            digest: Sha256::new(),
            empty_roots: 0,
            distinct_elements: 0,
            scanned_roots: 0,
            shared_elements: 0,
            processed: 0,
            failed_roots: 0,

            error: None,
            cancel: Default::default(),
        }
    }

    pub fn summary(&self) -> Value {
        let mut data = json!(self);
        data["mode"] = json!("manual");
        data["schema_version"] = json!(evidence::SCHEMA_VERSION);
        data["oracle_version"] = json!(evidence::ORACLE_VERSION);
        data["predicate_version"] = json!(crate::room::predicate::PREDICATE_VERSION);
        data["findings_sha256"] = json!(hex::encode(self.digest.clone().finalize()));
        data["root_coverage"] = json!(
            (self.ticket.roots > 0)
                .then(|| self.processed.saturating_sub(self.failed_roots) as f64
                    / self.ticket.roots as f64)
        );
        evidence::set_verdict(&mut data);
        data
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = dir(&self.ticket.run_id)?;
        std::fs::create_dir_all(&path)?;
        let tmp = path.join("summary.tmp");
        std::fs::write(&tmp, serde_json::to_vec(&self.summary())?)?;
        std::fs::rename(tmp, path.join("summary.json"))?;
        Ok(())
    }

    pub fn begin(&mut self) -> anyhow::Result<()> {
        let path = dir(&self.ticket.run_id)?;
        std::fs::create_dir_all(base())?;
        std::fs::create_dir(&path)?;
        let mut file = std::fs::File::create_new(path.join("findings.jsonl"))?;
        self.emit(&mut file, &evidence::manifest(&self.summary()))
    }

    pub fn complete(&mut self) -> anyhow::Result<()> {
        self.status = "completed";
        checked(&self.ticket.run_id, self.summary())?;
        Ok(())
    }

    fn emit(&mut self, out: &mut impl Write, row: &Value) -> anyhow::Result<()> {
        let mut bytes = serde_json::to_vec(row)?;
        bytes.push(b'\n');
        out.write_all(&bytes)?;
        self.digest.update(&bytes);
        self.counts.observe(row);
        Ok(())
    }

    fn writer(&self) -> anyhow::Result<std::io::BufWriter<std::fs::File>> {
        Ok(std::io::BufWriter::new(
            std::fs::OpenOptions::new()
                .append(true)
                .open(dir(&self.ticket.run_id)?.join("findings.jsonl"))?,
        ))
    }

    pub fn library_rows(&mut self, issues: Vec<Value>) -> anyhow::Result<()> {
        let mut w = self.writer()?;
        for row in issues {
            self.emit(&mut w, &row)?;
        }
        w.flush()?;
        Ok(())
    }

    pub fn append(
        &mut self,
        root: RefNo,
        report: &AuditReport,
        stored: Option<&HashMap<String, BTreeSet<String>>>,
        missing: &BTreeSet<String>,
        note: Option<&str>,
        extra: &[Value],
    ) -> anyhow::Result<()> {
        let mut w = self.writer()?;
        let incomplete: BTreeSet<_> = extra
            .iter()
            .filter(|row| row["incomplete_input"] == true)
            .filter_map(|row| row["element"].as_str())
            .collect();
        let mut emit = |mut value: Value| -> anyhow::Result<()> {
            value["root"] = json!(root.to_string());
            if value["element"]
                .as_str()
                .is_some_and(|e| incomplete.contains(e))
                && matches!(value["status"].as_str(), Some("fail" | "unknown"))
            {
                evidence::mark_incomplete(&mut value);
            }
            self.emit(&mut w, &value)
        };
        for row in extra.iter().filter(|r| r["kind"] == "instance_sources") {
            emit(row.clone())?;
        }
        if let Some(msg) = note {
            let empty = msg == super::aggregate::EMPTY;
            emit(
                json!({"kind":if empty{"empty_root"}else{"read_failure"},"detail":msg,"status":"unknown"}),
            )?;
        }
        for v in crate::room::audit::classify_elements(report, stored, missing) {
            let outside = v.class == ElementClass::NoRoom
                && stored.is_some()
                && missing.is_empty()
                && extra.iter().any(|r| {
                    r["kind"] == "shadow_primary"
                        && r["element"] == v.element
                        && r["provisional"] == false
                        && r["status"] == "review"
                        && r["v2_primary"].is_null()
                        && r["v3_primary"].is_null()
                });
            let status = match v.class {
                ElementClass::NoRoom if outside => "info",
                ElementClass::Correct => continue,
                ElementClass::NoRoom | ElementClass::Undecidable => "unknown",
                _ => "fail",
            };
            let mut item = json!({"kind":v.class.key(),"status":status,"element":v.element,"detail":v.detail,
                "sub":v.sub,"rooms":v.room_nums});
            if outside {
                item["kind"] = json!("outside_verified");
            }
            if v.class == ElementClass::RoomModelFailed {
                item["reason"] = json!("invalid_room");
                evidence::mark_incomplete(&mut item);
            }
            emit(item)?;
        }
        for row in &report.rows {
            if row.class != AuditClass::Agree {
                emit(json!({"kind":"pair","evidence":row}))?;
            }
        }
        for (element, fields) in &report.stored_issues {
            emit(json!({"kind":"stored_fields","element":element,"fields":fields}))?;
        }
        for row in extra.iter().filter(|r| r["kind"] != "instance_sources") {
            emit(row.clone())?;
        }
        w.flush()?;
        self.processed += 1;
        self.empty_roots += usize::from(note == Some(super::aggregate::EMPTY));
        if note.is_some()
            || !report.failures.is_empty()
            || extra
                .iter()
                .any(|item| item["kind"] == "root_replay" && item["status"] == "unknown")
        {
            self.failed_roots += 1;
        }
        Ok(())
    }
}

pub fn detail(id: &str) -> anyhow::Result<Value> {
    if let Some(r) = lock().active.values().find(|r| r.ticket.run_id == id) {
        return Ok(r.summary());
    }
    let mut v: Value = strict_json::parse(&std::fs::read(dir(id)?.join("summary.json"))?)?;
    anyhow::ensure!(v["run_id"] == id, "摘要编号不符");
    if v["schema_version"] != evidence::SCHEMA_VERSION
        || v["oracle_version"] != evidence::ORACLE_VERSION
        || v["predicate_version"] != crate::room::predicate::PREDICATE_VERSION
    {
        v["legacy_read_only"] = json!(true);
        v.as_object_mut().unwrap().remove("v2_verdict");
    } else if v["v2_verdict"] == "passed" {
        // 磁盘上的摘要与明细可能在任务结束后被分别移动或截断。
        // 再次对外展示通过之前，校验原始字节和逐项结论。
        return checked(id, v).map(|report| report.summary);
    }
    if matches!(
        v["status"].as_str(),
        Some("queued" | "running" | "finalizing")
    ) {
        v["status"] = json!("interrupted");
        v["v2_verdict"] = json!("incomplete");
        v["verdict"] = json!("incomplete");
        v["confidence"] = json!("incomplete");
    }
    Ok(v)
}

pub fn history() -> anyhow::Result<Value> {
    if !base().exists() {
        return Ok(json!([]));
    }
    let mut ids = std::fs::read_dir(base())?
        .filter_map(|f| f.ok()?.file_name().into_string().ok())
        .filter(|id| dir(id).is_ok())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    Ok(Value::Array(
        ids.iter()
            .rev()
            .map(|id| {
                detail(id).unwrap_or_else(
                    |_| json!({"run_id":id,"status":"corrupt","verdict":"incomplete"}),
                )
            })
            .collect(),
    ))
}

pub fn findings(id: &str, offset: usize, limit: usize) -> anyhow::Result<Value> {
    let path = dir(id)?.join("findings.jsonl");
    let file = std::fs::File::open(path)?;
    let mut rows = vec![];
    let limit = limit.clamp(1, 500);
    for line in std::io::BufReader::new(file)
        .lines()
        .skip(offset)
        .take(limit + 1)
    {
        rows.push(strict_json::parse(line?.as_bytes())?);
    }
    let more = rows.len() > limit;
    rows.truncate(limit);
    Ok(json!({"items":rows,"has_more":more,"offset":offset}))
}

pub fn cancel(id: &str) -> anyhow::Result<Value> {
    let ledger = lock();
    let run = ledger
        .active
        .values()
        .find(|r| r.ticket.run_id == id)
        .ok_or_else(|| anyhow::anyhow!("任务已结束或不存在"))?;
    run.cancel.store(true, Ordering::Release);
    Ok(json!({"run_id":id,"status":"cancelling"}))
}

fn checked(id: &str, summary: Value) -> anyhow::Result<Checked> {
    anyhow::ensure!(summary["run_id"] == id, "摘要编号不符");
    let file = std::fs::File::open(dir(id)?.join("findings.jsonl"))?;
    evidence::check(summary, std::io::BufReader::new(file))
}

fn repair_blocker(
    durable: bool,
    enabled: bool,
    trusted: bool,
    has_stale: bool,
) -> Option<&'static str> {
    if !durable {
        Some("仅持久化库支持重算")
    } else if !enabled {
        Some("重算前需开启自动复核并重启后端")
    } else if !trusted {
        Some("复核证据不完整，请重新复核")
    } else if !has_stale {
        Some("没有可重算的过期关系")
    } else {
        None
    }
}

fn plan_for(id: &str, summary: Value) -> anyhow::Result<Value> {
    if summary["legacy_read_only"] == true || summary["status"] != "completed" {
        return Ok(
            json!({"run_id":id,"dbnum":summary["dbnum"],"scope":"whole_library",
            "can_recompute":false,"legacy_read_only":summary["legacy_read_only"] == true,
            "stale_elements":[],"other_findings":null,"repair":repair_state(id)?}),
        );
    }
    let report = checked(id, summary)?;
    let stale: BTreeSet<_> = report
        .items
        .iter()
        .filter(|r| r.3 == "stale_edge")
        .map(|r| &r.0)
        .collect();
    let blocker = repair_blocker(
        crate::options::store_mode().is_durable(),
        crate::options::room_audit(),
        report.trusted(),
        !stale.is_empty(),
    );
    Ok(
        json!({"run_id":id,"dbnum":report.summary["dbnum"],"scope":"whole_library",
        "can_recompute":blocker.is_none(), "reason":blocker,"stale_elements":stale,
        "other_findings":report.items.len()-stale.len(),"repair":repair_state(id)?}),
    )
}

pub fn repair_plan(id: &str) -> anyhow::Result<Value> {
    plan_for(id, detail(id)?)
}

fn repair_state(id: &str) -> anyhow::Result<Value> {
    let file = dir(id)?.join("repair.json");
    if !file.exists() {
        return Ok(Value::Null);
    }
    Ok(strict_json::parse(&std::fs::read(file)?)?)
}

pub fn diff(id: &str) -> anyhow::Result<Value> {
    let state = repair_state(id)?;
    let next = state["recheck"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("暂无复验"))?;
    anyhow::ensure!(
        id != next && state["status"] == "rechecking",
        "复验编号无效"
    );
    let before = checked(id, detail(id)?)?;
    let after = checked(next, detail(next)?)?;
    before.diff(&after)
}

pub async fn repair(id: String, dbnum: u32) -> anyhow::Result<Value> {
    if let Some(reason) = repair_blocker(
        crate::options::store_mode().is_durable(),
        crate::options::room_audit(),
        true,
        true,
    ) {
        anyhow::bail!(reason);
    }
    let guard = crate::store_ops::commit_locks::lock_dbnum_task(dbnum).await;
    let source = id.clone();
    let (original, plan) = tokio::task::spawn_blocking(move || {
        let original = detail(&source)?;
        let plan = plan_for(&source, original.clone())?;
        Ok::<_, anyhow::Error>((original, plan))
    })
    .await??;
    anyhow::ensure!(
        plan["dbnum"] == dbnum && plan["can_recompute"] == true,
        "无法按此报告重算指定库"
    );
    if let Some(existing) = plan["repair"].as_object() {
        return Ok(Value::Object(existing.clone()));
    }
    crate::room::gate::require_room_resident_ready().map_err(anyhow::Error::msg)?;
    let current = crate::room::edge_recompute::TaskRoomCalculator::freeze();
    anyhow::ensure!(
        current
            .frozen()
            .is_some_and(|c| original["generation"] == c.definition_version())
            && original["watermark"] == watermark(dbnum).await?,
        "复核后数据已变更，请重新复核"
    );
    anyhow::ensure!(!lock().active.contains_key(&dbnum), "该库正在复核");
    let file = dir(&id)?.join("repair.json");
    let accepted = json!({"status":"running","run_id":id,"dbnum":dbnum});
    std::fs::File::create_new(&file)?.write_all(&serde_json::to_vec(&accepted)?)?;
    tokio::spawn(async move {
        let result =
            crate::room::recompute::recompute_dbnum_room_edges_tracked(dbnum, "room_audit_repair")
                .await;
        drop(guard);
        let state = if result.stamped {
            match super::start(dbnum).await {
                Ok(run) => json!({"status":"rechecking","recheck":run.run_id}),
                Err(e) => json!({"status":"recheck_failed","error":e.to_string()}),
            }
        } else {
            json!({"status":"failed","detail":result.detail})
        };
        let temp = file.with_extension("tmp");
        if let Err(e) =
            std::fs::write(&temp, state.to_string()).and_then(|_| std::fs::rename(temp, file))
        {
            lock().last_error = Some(format!("修复状态写入失败 {e}"));
        }
    });
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plan_requires_the_write_switch_and_durable_evidence() {
        assert!(repair_blocker(true, true, true, true).is_none());
        for (d, e, t, s) in [
            (false, true, true, true),
            (true, false, true, true),
            (true, true, false, true),
            (true, true, true, false),
        ] {
            assert!(repair_blocker(d, e, t, s).is_some());
        }
    }

    #[test]
    fn only_numeric_report_paths_and_no_false_pass_on_incomplete_runs() {
        for bad in ["", "../1", "3/4", "abc", "-3", "١"] {
            assert!(dir(bad).is_err());
        }
        let mut run = Run::new(
            42,
            2,
            "g".into(),
            json!({"model_sesno":1,"applied_sesno":1,"state_revision":1}),
        );
        run.status = "completed";
        run.processed = 1;
        assert_eq!(run.summary()["verdict"], "incomplete");
        run.processed = 2;
        assert_eq!(run.summary()["verdict"], "incomplete");
        run.scanned_roots = 2;
        assert_eq!(run.summary()["verdict"], "review_required");
        run.counts.unchecked = 1;
        assert_eq!(run.summary()["verdict"], "incomplete");
        run.counts.issues = 1;
        assert_eq!(run.summary()["verdict"], "failed");
    }
    #[test]
    fn report_survives_reload_and_pages_past_preview_limit() {
        let mut run = Run::new(42, 1, "g".into(), Value::Null);
        let id = run.ticket.run_id.clone();
        run.status = "running";
        run.begin().unwrap();
        run.save().unwrap();
        assert_eq!(detail(&id).unwrap()["status"], "interrupted");
        run.library_rows(
            (0..503)
                .map(|i| json!({"kind":"test","element":i}))
                .collect(),
        )
        .unwrap();
        run.status = "completed";
        run.processed = 1;
        run.save().unwrap();
        assert_eq!(history().unwrap()[0]["status"], "completed");
        let page = findings(&id, 0, 1000).unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 500);
        assert_eq!(page["has_more"], true);
        let tail = findings(&id, 501, 500).unwrap();
        assert_eq!(tail["items"][2]["element"], 502);
        assert_eq!(tail["has_more"], false);
    }

    #[test]
    fn replay_shared_audit_contract_through_detail_and_history() {
        let cases = strict_json::parse(include_bytes!(
            "../../../tests/fixtures/room-audit/verification-v1.json"
        ))
        .unwrap();
        assert_eq!(cases["version"], 1);
        let id = cases["summary"]["run_id"].as_str().unwrap();
        let path = dir(id).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let mut summary = cases["summary"].clone();
            if let Some(patch) = case["summary_changes"].as_object() {
                summary.as_object_mut().unwrap().extend(patch.clone());
            }
            let mut text = summary.to_string();
            for edit in case["summary_edits"].as_array().into_iter().flatten() {
                let from = edit[0].as_str().unwrap();
                assert!(text.contains(from), "{name}");
                text = text.replacen(from, edit[1].as_str().unwrap(), 1);
            }
            let mut rows: Vec<_> = case["findings"]
                .as_str()
                .or(cases["findings"].as_str())
                .unwrap()
                .split_inclusive('\n')
                .collect();
            if let Some(change) = case["replace_rows"].as_object() {
                for (i, row) in change {
                    rows[i.parse::<usize>().unwrap()] = row.as_str().unwrap();
                }
            }
            std::fs::write(path.join("summary.json"), text).unwrap();
            std::fs::write(path.join("findings.jsonl"), rows.concat()).unwrap();
            let read = detail(id);
            match case["expect"].as_str().unwrap() {
                "reject" => {
                    assert!(read.is_err(), "{name} {read:?}");
                    assert_eq!(history().unwrap()[0]["status"], "corrupt", "{name}");
                    assert!(repair_plan(id).is_err(), "{name}");
                    if name.starts_with("duplicate_") && case.get("replace_rows").is_some() {
                        assert!(findings(id, 0, 500).is_err(), "{name}");
                    }
                }
                "legacy" => {
                    let view = read.unwrap();
                    assert_eq!(view["legacy_read_only"], true);
                    assert!(view.get("v2_verdict").is_none());
                    assert!(checked(id, view).is_err());
                }
                verdict => {
                    let checked =
                        checked(id, read.unwrap()).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                    assert_eq!(checked.summary["v2_verdict"], verdict, "{name}");
                    assert_eq!(checked.summary["verdict"], "review_required");
                    let mut derived = checked.summary.clone();
                    evidence::set_verdict(&mut derived);
                    assert_eq!(derived["v2_verdict"], verdict);
                }
            }
        }
    }

    #[test]
    fn a_summary_alone_cannot_restore_a_passing_verdict() {
        let mut run = Run::new(42, 1, "g".into(), Value::Null);
        run.begin().unwrap();
        let id = &run.ticket.run_id;
        let mut summary = run.summary();
        summary["status"] = json!("completed");
        summary["v2_verdict"] = json!("passed");
        let path = dir(id).unwrap().join("summary.json");
        std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();
        assert!(detail(id).is_err());
        assert_eq!(history().unwrap()[0]["status"], "corrupt");
        summary["status"] = json!("cancelled");
        std::fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();
        assert!(detail(id).is_err());
        summary["status"] = json!("completed");
        summary["schema_version"] = json!(2);
        std::fs::write(path, serde_json::to_vec(&summary).unwrap()).unwrap();
        let old = detail(id).unwrap();
        assert_eq!(old["legacy_read_only"], true);
        assert!(old.get("v2_verdict").is_none());
    }

    #[test]
    fn cancellation_is_shared_by_progress_snapshots() {
        let run = Run::new(42, 1, "g".into(), Value::Null);
        let copy = run.clone();
        copy.cancel.store(true, Ordering::Release);
        assert!(run.cancel.load(Ordering::Acquire));
        assert!(run.summary().get("cancel").is_none());
    }
}
