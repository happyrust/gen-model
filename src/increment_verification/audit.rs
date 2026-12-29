//! Reconcile the original task history, not the current page of verification jobs.
use super::*;
use crate::store_ops::task_history_log::TaskHistory;
use serde::{Deserialize, Serialize};

const LIMIT: usize = 200;
const ISSUE_LIMIT: usize = 20;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Delivery {
    Expected,
    Partial,
    Deferred,
    Skipped,
    Unknown,
    Unconfirmed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub site: String,
    pub dbnum: u32,
    pub revision: Option<u64>,
    pub end_sesno: Option<i32>,
    pub job_key: Option<String>,
    pub delivery: Delivery,
    pub reason: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct Audit {
    window_limit: usize,
    expected: usize,
    registered: usize,
    passed: usize,
    missing: usize,
    duplicates: usize,
    unknown: usize,
    partial: usize,
    deferred: usize,
    skipped: usize,
    pending: usize,
    different: usize,
    incomplete: usize,
    failed: usize,
    expected_roots: u64,
    verified_roots: u64,
    oldest_pending_ms: i64,
    evidence_bytes: Option<u64>,
    free_bytes: Option<u64>,
    space_alert: bool,
    backlog_alert: bool,
    issues: Vec<Value>,
}

impl Audit {
    fn issue(&mut self, row: &Value, reason: &str) {
        if self.issues.len() < ISSUE_LIMIT {
            self.issues
                .push(json!({"task_id":row["task_id"],"dbnum":row["dbnum"],"reason":reason}));
        }
    }
    fn reconcile(records: &[Value], jobs: &[Value]) -> Self {
        let mut audit = Self {
            window_limit: LIMIT,
            ..Default::default()
        };
        let mut grouped = Map::<Vec<&Value>>::new();
        for j in jobs {
            if let Some(id) = j["task_id"].as_str() {
                grouped.entry(id.to_owned()).or_default().push(j);
            }
        }
        for row in records {
            let task = row["task_id"].as_str().unwrap_or_default();
            match row["delivery"].as_str() {
                Some("deferred") => {
                    audit.deferred += 1;
                    continue;
                }
                Some("skipped") => {
                    audit.skipped += 1;
                    continue;
                }
                Some("partial") => {
                    audit.partial += 1;
                    audit.issue(row, "部分生成根未交付，详见原任务");
                    if row["job_key"].is_null() {
                        continue;
                    }
                }
                Some("expected") => {}
                _ => {
                    audit.unknown += 1;
                    audit.issue(
                        row,
                        row["reason"].as_str().unwrap_or("校核范围或提交无法确认"),
                    );
                    continue;
                }
            }
            let candidates = grouped.get(task).map(Vec::as_slice).unwrap_or_default();
            let matches = |j: &Value| {
                row["job_key"].is_string()
                    && j["job_key"] == row["job_key"]
                    && j["dbnum"] == row["dbnum"]
                    && j["end_sesno"] == row["end_sesno"]
                    && j["revision"] == row["revision"]
            };
            if candidates.len() == 1
                && matches(candidates[0])
                && candidates[0]["status"] == "skipped"
            {
                audit.skipped += 1;
                continue;
            }
            audit.expected += 1;
            if candidates.len() > 1 {
                audit.duplicates += 1;
                audit.issue(row, "同一原任务有重复登记");
                continue;
            }
            let Some(j) = candidates.first().filter(|j| matches(j)) else {
                audit.missing += 1;
                audit.issue(
                    row,
                    row["reason"].as_str().unwrap_or("校核漏登或提交身份不符"),
                );
                continue;
            };
            audit.registered += 1;
            if j["first_status"] == "passed" && row["delivery"] == "expected" {
                audit.passed += 1;
            }
            let summary = &j["summary"];
            let expected = summary["expected_roots"]
                .as_u64()
                .or_else(|| j["expected_roots"].as_u64())
                .unwrap_or_default();
            audit.expected_roots = audit.expected_roots.saturating_add(expected);
            audit.verified_roots = audit.verified_roots.saturating_add(
                summary["verified_roots"]
                    .as_u64()
                    .unwrap_or_default()
                    .min(expected),
            );
            if let Some(n) = summary["evidence_bytes"].as_u64() {
                audit.evidence_bytes =
                    Some(audit.evidence_bytes.unwrap_or_default().saturating_add(n));
            }
            match j["status"].as_str() {
                Some("different") => audit.different += 1,
                Some("incomplete") => audit.incomplete += 1,
                Some("failed") => audit.failed += 1,
                Some("capturing" | "pending" | "running") => {
                    audit.pending += 1;
                    audit.oldest_pending_ms = audit.oldest_pending_ms.max(
                        now_ms().saturating_sub(j["created_ms"].as_i64().unwrap_or_else(now_ms)),
                    );
                }
                _ => {}
            }
        }
        audit.backlog_alert = audit.pending >= 10 || audit.oldest_pending_ms >= 300_000;
        audit
    }
}

impl Service {
    pub(super) async fn audit_on(
        &self,
        db: &Db,
        history: &TaskHistory,
    ) -> anyhow::Result<(Value, Option<i64>)> {
        let records = history.verification_expectations(&self.site, LIMIT);
        let ids = records
            .iter()
            .filter_map(|r| r["task_id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let mut response = db.query("SELECT task_id, dbnum, job_key, end_sesno, revision, status, created_ms,
            first_status, expected_roots, summary FROM rvm_increment_job WHERE site=$site AND task_id IN $ids;
            SELECT VALUE last_export_ms FROM rvm_increment_job WHERE site=$site AND last_export_ms != NONE ORDER BY last_export_ms DESC LIMIT 1;")
            .bind(("site",self.site.clone())).bind(("ids",ids)).await?.check()?;
        let jobs: Vec<Value> = response.take(0)?;
        let export: Vec<i64> = response.take(1)?;
        let audit = Audit::reconcile(&records, &jobs);
        Ok((serde_json::to_value(audit)?, export.first().copied()))
    }
}

impl Receipt {
    pub(crate) fn unknown(site: String, dbnum: u32, end_sesno: Option<i32>) -> Self {
        Self {
            site,
            dbnum,
            revision: None,
            end_sesno,
            job_key: None,
            delivery: Delivery::Unknown,
            reason: Some("策略或监控范围未知".into()),
        }
    }
}
impl Frozen {
    pub(crate) fn receipt(&self, job: &FrozenBatch, end_sesno: Option<i32>) -> Receipt {
        Receipt {
            site: self.site.site.clone(),
            dbnum: job.dbnum,
            revision: Some(self.policy.revision),
            end_sesno,
            job_key: None,
            delivery: Delivery::Expected,
            reason: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_skips_and_malformed_identifiers_cannot_hide_a_missing_job() {
        let m = json!({"task_id":"origin","dbnum":7,"end_sesno":88,"revision":4,"delivery":"expected","job_key":"x"});
        let mut j = m.clone();
        j["status"] = json!("skipped");
        j["revision"] = json!(2);
        let audit = Audit::reconcile(std::slice::from_ref(&m), &[j]);
        assert_eq!(
            (
                audit.expected,
                audit.registered,
                audit.missing,
                audit.skipped
            ),
            (1, 0, 1, 0)
        );
        let mut good = m.clone();
        good["first_status"] = json!("passed");
        good["status"] = json!("incomplete");
        good["expected_roots"] = json!(2);
        let audit = Audit::reconcile(&[m], &[good]);
        assert_eq!(
            (
                audit.registered,
                audit.passed,
                audit.incomplete,
                audit.expected_roots
            ),
            (1, 1, 1, 2)
        );
    }

    #[tokio::test]
    async fn empty_history_and_unconfigured_store_are_not_an_error() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("empty").use_db("empty").await?;
        let service = Service::new("Empty", "M", "NS");
        let log = TaskHistory::open(dir.path());
        let (data, last) = service.audit_on(&db, &log).await?;
        assert_eq!(data["expected"], 0);
        assert!(last.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn history_is_the_denominator_and_retries_do_not_overwrite_first_verdict()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("v").use_db("reconcile").await?;
        let service = Service::new("Project", "M", "NS");
        let log = TaskHistory::open(dir.path());
        for (id, delivery) in [
            ("ok", "expected"),
            ("none", "expected"),
            ("twice", "expected"),
            ("late", "deferred"),
            ("unknown", "unknown"),
            ("empty", "skipped"),
            ("other", "expected"),
            ("pending", "expected"),
            ("bad", "partial"),
        ] {
            let receipt = json!({"site":if id=="other" {"other"} else {service.site.as_str()},
                "revision":1,"dbnum":8000,"end_sesno":727,"job_key":id,"delivery":delivery});
            log.record_value(id,json!({"task_id":id,"kind":"data_batch","state":"succeeded",
                "created_at":"2026-12-18T00:00:00Z", "result":{"rvm_verification":receipt, "units":[1]}}));
        }
        let log = TaskHistory::open(dir.path());
        for (id, key, status) in [
            ("ok", "ok", "passed"),
            ("twice", "twice", "passed"),
            ("twice", "dup", "passed"),
            ("pending", "pending", "pending"),
            ("bad", "bad", "incomplete"),
        ] {
            db.query("CREATE rvm_increment_job SET task_id=$task, dbnum=8000, job_key=$key, end_sesno=727,
                revision=1, status=$state, first_status='incomplete', site=$site, created_ms=123,
                summary={ expected_roots:2, verified_roots:1, evidence_bytes:100 }, last_export_ms=456;")
                .bind(("task",id)).bind(("key",key)).bind(("state",status)).bind(("site",service.site.clone())).await?.check()?;
        }
        let (v, latest) = service.audit_on(&db, &log).await?;
        assert_eq!(latest, Some(456));
        assert_eq!(v["expected"], 5);
        assert_eq!(v["registered"], 3);
        assert_eq!(v["duplicates"], 1);
        assert_eq!(v["passed"], 0);
        assert_eq!(v["missing"], 1);
        assert_eq!(v["deferred"], 1);
        assert_eq!(v["skipped"], 1);
        assert_eq!(v["partial"], 1);
        assert_eq!(v["unknown"], 1);
        assert_eq!(v["backlog_alert"], true);
        assert_eq!(v["pending"], 1);
        assert_eq!(v["incomplete"], 1);
        assert_eq!(v["verified_roots"], 3);
        assert_eq!(v["expected_roots"], 6);
        assert_eq!(v["evidence_bytes"], 300);
        let (other, latest) = Service::new("X", "Y", "Z").audit_on(&db, &log).await?;
        assert_eq!(other["expected"], 0);
        assert_eq!(latest, None);
        Ok(())
    }
}
