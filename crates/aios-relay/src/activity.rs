//! 收件箱 worker 在途进度追踪器（实例归属，不再持有进程级全局静态）。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use super::clock::{Clock, SystemClock};
use super::inbound::InboxRow;
use super::store::RelayStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Judge,
    Download,
    Verify,
    Swap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InFlightActivity {
    pub inbox_id: String,
    pub from: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub sesno: Option<u32>,
    pub stage: Stage,
    pub started_at: String,
    pub attempt: u32,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
}

#[derive(Clone)]
pub struct ActivityTracker {
    slot: Arc<Mutex<Option<InFlightActivity>>>,
    clock: Arc<dyn Clock>,
}

impl Default for ActivityTracker {
    fn default() -> Self { Self::new(Arc::new(SystemClock)) }
}

impl ActivityTracker {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self { slot: Arc::new(Mutex::new(None)), clock }
    }

    fn with_slot<T>(&self, body: impl FnOnce(&mut Option<InFlightActivity>) -> T) -> T {
        let mut slot = self.slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        body(&mut slot)
    }

    pub fn begin(&self, row: &InboxRow) -> InFlightGuard {
        let activity = InFlightActivity {
            inbox_id: row.id.clone(),
            from: row.location.clone(),
            file_name: row.file_name.clone(),
            dbnum: row.dbnum,
            sesno: row.declared_sesno,
            stage: Stage::Judge,
            started_at: self.clock.now_utc().to_rfc3339(),
            attempt: row.attempts.saturating_add(1),
            bytes_done: 0,
            bytes_total: None,
        };
        let inbox_id = activity.inbox_id.clone();
        self.with_slot(|slot| *slot = Some(activity));
        InFlightGuard {
            inbox_id,
            slot: Arc::clone(&self.slot),
        }
    }

    pub fn set_stage(&self, inbox_id: &str, stage: Stage) {
        self.with_slot(|slot| {
            if let Some(current) = slot.as_mut().filter(|current| current.inbox_id == inbox_id) {
                current.stage = stage;
            }
        });
    }

    pub fn set_bytes(&self, inbox_id: &str, done: u64, total: Option<u64>) {
        self.with_slot(|slot| {
            if let Some(current) = slot.as_mut().filter(|current| current.inbox_id == inbox_id) {
                if done > current.bytes_done {
                    current.bytes_done = done;
                }
                if total.is_some() {
                    current.bytes_total = total;
                }
            }
        });
    }

    pub fn current(&self) -> Option<InFlightActivity> { self.with_slot(|slot| slot.clone()) }
}

#[must_use = "Drop 时才清掉在途登记"]
pub struct InFlightGuard {
    inbox_id: String,
    slot: Arc<Mutex<Option<InFlightActivity>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot
            .as_ref()
            .is_some_and(|current| current.inbox_id == self.inbox_id)
        {
            *slot = None;
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ActivityDiff {
    pub inserted: i64,
    pub deleted: i64,
    pub modified: i64,
}

#[derive(Debug, Clone)]
pub struct PublishedEntry {
    pub at: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub sesno_from: Option<u32>,
    pub sesno_to: Option<u32>,
    pub cba_bytes: Option<u64>,
    pub diff: Option<ActivityDiff>,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct LandedEntry {
    pub inbox_id: String,
    pub from: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub sesno: Option<u32>,
    pub received_at: String,
    pub finished_at: String,
    pub outcome: &'static str,
    pub error: Option<String>,
    pub next_retry_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ActivityDbSnapshot {
    pub queued: u64,
    pub published: Vec<PublishedEntry>,
    pub landed: Vec<LandedEntry>,
}

pub async fn read_recent(sqlite: PathBuf, archives: PathBuf, recent: u32) -> ActivityDbSnapshot {
    tokio::task::spawn_blocking(move || RelayStore::new(&sqlite).read_activity_ro(&archives, recent))
        .await
        .unwrap_or_else(|error| {
            log::warn!("collab activity 查询任务异常，按空结果返回: {error}");
            ActivityDbSnapshot::default()
        })
}

pub fn dbnum_from_file_name(file_name: &str) -> Option<u32> {
    let mut digits = String::new();
    for ch in file_name.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        if !digits.is_empty() {
            break;
        }
    }
    if digits.is_empty() { None } else { digits.parse().ok() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbound::{InboxRow, InboxState};

    fn sample(id: &str, attempts: u32) -> InboxRow {
        InboxRow {
            started_at: None,
            finished_at: None,
            settled_at: None,
            settle_attempts: 0,
            group_id: None,
            receiver: None,
            project_code: None,
            id: id.into(),
            msg_id: "msg".into(),
            location: "yi-scb".into(),
            file_name: "scb6000_0001".into(),
            dbnum: Some(6000),
            url: "http://peer/a.cba?t=hidden".into(),
            declared_hash: None,
            declared_sesno: Some(113),
            msg_timestamp: None,
            target_path: None,
            state: InboxState::Running,
            attempts,
            next_retry_at: "2026-11-24T00:00:00+00:00".into(),
            last_error: None,
            last_status: None,
            created_at: "2026-11-24T00:00:00+00:00".into(),
            updated_at: "2026-11-24T00:00:00+00:00".into(),
        }
    }

    #[test]
    fn guard_clears_only_same_inbox_and_bytes_are_monotonic() {
        let tracker = ActivityTracker::default();
        let row = sample("inbox-a", 2);
        let guard = tracker.begin(&row);
        assert_eq!(tracker.current().unwrap().stage, Stage::Judge);
        tracker.set_stage("other", Stage::Swap);
        assert_eq!(tracker.current().unwrap().stage, Stage::Judge);
        tracker.set_stage(&row.id, Stage::Download);
        tracker.set_bytes(&row.id, 10, Some(100));
        tracker.set_bytes(&row.id, 4, None);
        tracker.set_bytes(&row.id, 40, None);
        assert_eq!(tracker.current().unwrap().bytes_done, 40);
        let other_guard = tracker.begin(&sample("inbox-b", 0));
        drop(guard);
        assert_eq!(tracker.current().unwrap().inbox_id, "inbox-b");
        drop(other_guard);
        assert!(tracker.current().is_none());
    }

    #[tokio::test]
    async fn read_recent_tracks_published_landed_and_redacts_secrets() {
        use crate::config::RelayPaths;
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path().join("relay"));
        paths.ensure_dirs().unwrap();
        let store = RelayStore::new(&paths.sqlite);
        store.ensure_schema_blocking().unwrap();
        let now = chrono::Utc::now();
        let stamp = |mins: i64| (now - chrono::Duration::minutes(mins)).to_rfc3339();
        let token_url = "http://10.1.2.3/scb.cba?e=9999999999&t=SENTINEL_TOKEN";
        store
            .test_with_rw(|conn| {
                for (id, file, dbnum, sesno, state, att, err, st, c_at, u_at) in [
                    ("in-ok", "scb6047047_0001", Some(6_047_047i64), Some(113i64), "done", 1i64, None, Some("ok"), stamp(30), stamp(20)),
                    ("in-retry", "scb6047048_0001", Some(6_047_048), Some(4), "pending", 2, Some("clone_failed: http://10.1.2.3/scb.cba?e=9999999999&t=SENTINEL_TOKEN"), Some("clone_failed"), stamp(40), stamp(15)),
                    ("in-skip", "scb6047049_0001", Some(6_047_049), Some(8), "done", 1, None, Some("skipped"), stamp(50), stamp(14)),
                    ("in-dead", "scb6047050_0001", Some(6_047_050), Some(9), "dead", 12, Some("disk full"), Some("clone_failed"), stamp(60), stamp(13)),
                    ("in-fresh", "scb6047051_0001", Some(6_047_051), Some(1), "pending", 0, None, None, stamp(3), stamp(3)),
                    ("in-running", "scb6047052_0001", Some(6_047_052), Some(1), "running", 1, None, None, stamp(2), stamp(1)),
                ] {
                    conn.execute(
                        "INSERT INTO relay_inbox (id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno, msg_timestamp, target_path, state, attempts, next_retry_at, last_error, last_status, created_at, updated_at)
                         VALUES (?1, 'm', 'yi-scb', ?2, ?3, ?4, NULL, ?5, NULL, NULL, ?6, ?7, '2026-11-24T09:05:00+00:00', ?8, ?9, ?10, ?11)",
                        rusqlite::params![id, file, dbnum, token_url, sesno, state, att, err, st, c_at, u_at],
                    )?;
                }
                conn.execute(
                    "INSERT INTO e3d_sync_ledger (id, msg_id, direction, location, file_name, file_hash, sesno_from, sesno_to, sesno_seen, diff_inserted, diff_deleted, diff_modified, diff_status, verify_status, verify_detail, msg_timestamp, created_at)
                     VALUES ('pub-new', 'm', 'outbound', 'ding-scb', 'scb6047047_0001', NULL, 112, 113, 113, 3, 0, 12, 'ok', 'ok', NULL, NULL, ?1)",
                    rusqlite::params![stamp(10)],
                )?;
                conn.execute(
                    "INSERT INTO e3d_sync_ledger (id, msg_id, direction, location, file_name, file_hash, sesno_from, sesno_to, sesno_seen, diff_inserted, diff_deleted, diff_modified, diff_status, verify_status, verify_detail, msg_timestamp, created_at)
                     VALUES ('pub-in', 'm', 'inbound', 'yi-scb', 'inbound_only_9999', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 'ok', NULL, NULL, ?1)",
                    rusqlite::params![now.to_rfc3339()],
                )?;
                Ok(())
            })
            .unwrap();
        let cba_name = crate::outbound::cba_file_name("scb6047047_0001", Some(113));
        std::fs::write(paths.archives.join(cba_name), vec![7u8; 42]).unwrap();
        let snap = read_recent(paths.sqlite.clone(), paths.archives.clone(), 20).await;
        assert_eq!(snap.queued, 2);
        assert_eq!(snap.published.len(), 1);
        assert_eq!(snap.published[0].cba_bytes, Some(42));
        assert_eq!(snap.published[0].diff, Some(ActivityDiff { inserted: 3, deleted: 0, modified: 12 }));
        assert_eq!(snap.landed.len(), 4);
        let retry = snap.landed.iter().find(|e| e.inbox_id == "in-retry").unwrap();
        assert_eq!(retry.outcome, "retrying");
        assert_eq!(retry.error.as_deref(), Some("clone_failed: http://10.1.2.3/scb.cba"));
        let one = read_recent(paths.sqlite, paths.archives, 1).await;
        assert_eq!(one.published.len(), 1);
        assert_eq!(one.landed.len(), 1);
    }
}
