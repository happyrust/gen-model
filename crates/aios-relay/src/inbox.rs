//! 收件箱（relay-hardening P0-1）：订阅端「收到 → 落盘」之间的持久队列 + 重试 worker。
//! 所有持久化细节经 [`RelayStore`] 完成。

use std::time::Duration;

use chrono::Utc;
use serde::Serialize;

use super::runtime::SharedContext;
use super::store::{Direction, InboxSettlement, LedgerRow, RelayStore, VerifyStatus};

pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const BACKOFF_BASE_SECS: u64 = 2;
pub const BACKOFF_MAX_SECS: u64 = 300;
pub const MANIFEST_MSG_PREFIX: &str = "manifest:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxState {
    Pending,
    Running,
    Done,
    Dead,
    Superseded,
}

impl InboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            InboxState::Pending => "pending",
            InboxState::Running => "running",
            InboxState::Done => "done",
            InboxState::Dead => "dead",
            InboxState::Superseded => "superseded",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(InboxState::Pending),
            "running" => Some(InboxState::Running),
            "done" => Some(InboxState::Done),
            "dead" => Some(InboxState::Dead),
            "superseded" => Some(InboxState::Superseded),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxItem {
    pub msg_id: String,
    pub location: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub url: String,
    pub declared_hash: Option<String>,
    pub declared_sesno: Option<u32>,
    pub msg_timestamp: Option<String>,
    pub target_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InboxRow {
    pub id: String,
    pub msg_id: String,
    pub location: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub url: String,
    pub declared_hash: Option<String>,
    pub declared_sesno: Option<u32>,
    pub msg_timestamp: Option<String>,
    pub target_path: Option<String>,
    pub state: InboxState,
    pub attempts: u32,
    pub next_retry_at: String,
    pub last_error: Option<String>,
    pub last_status: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Queued { id: String, superseded: usize },
    Duplicate { id: String },
    Refreshed { id: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InboxCounts {
    pub pending: usize,
    pub running: usize,
    pub retrying: usize,
    pub dead: usize,
    pub done: usize,
}

pub fn backoff_secs(attempts: u32) -> u64 {
    let pow = 1u64 << attempts.min(20);
    pow.saturating_mul(BACKOFF_BASE_SECS).min(BACKOFF_MAX_SECS)
}

pub async fn enqueue_at(sqlite_path: std::path::PathBuf, items: Vec<InboxItem>) -> Vec<EnqueueOutcome> {
    if items.is_empty() {
        return Vec::new();
    }
    let result = tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).enqueue_inbox_blocking(&items, Utc::now())
    })
    .await;
    match result {
        Ok(Ok(outcomes)) => outcomes,
        Ok(Err(error)) => {
            log::error!("[relay-inbox] 入队失败（消息丢失，等对账清单补）: {error}");
            Vec::new()
        }
        Err(error) => {
            log::error!("[relay-inbox] 入队任务异常: {error}");
            Vec::new()
        }
    }
}

pub async fn counts_at(sqlite_path: std::path::PathBuf) -> InboxCounts {
    match tokio::task::spawn_blocking(move || RelayStore::new(&sqlite_path).inbox_counts_ro()).await {
        Ok(Ok(counts)) => counts,
        Ok(Err(error)) => {
            log::debug!("[relay-inbox] 读计数失败: {error}");
            InboxCounts::default()
        }
        Err(_) => InboxCounts::default(),
    }
}

pub async fn list_at(
    sqlite_path: std::path::PathBuf,
    state: Option<InboxState>,
    limit: usize,
) -> Result<Vec<InboxRow>, String> {
    tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path)
            .list_inbox_ro(state, limit)
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap_or_else(|error| Err(format!("inbox list task panicked: {error}")))
}

pub async fn retry_at(sqlite_path: std::path::PathBuf, id: String) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path)
            .retry_inbox(&id, Utc::now())
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap_or_else(|error| Err(format!("inbox retry task panicked: {error}")))
}

pub async fn housekeeping_at(sqlite_path: std::path::PathBuf) {
    let _ = tokio::task::spawn_blocking(move || {
        let Ok((recovered, pruned)) = RelayStore::new(&sqlite_path).recover_running_and_prune_inbox(7, Utc::now()) else {
            return;
        };
        if recovered > 0 {
            log::info!("[relay-inbox] 把上次没跑完的 {recovered} 行拨回 pending");
        }
        if pruned > 0 {
            log::info!("[relay-inbox] 清理 {pruned} 行 7 天前的 done / superseded");
        }
    })
    .await;
}

async fn sleep_or_stop(stop_rx: &mut tokio::sync::watch::Receiver<bool>, dur: Duration) -> bool {
    if *stop_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(dur) => *stop_rx.borrow(),
        changed = stop_rx.changed() => match changed {
            Ok(()) => *stop_rx.borrow(),
            Err(_) => true,
        }
    }
}

pub(crate) async fn run_worker(
    shared: SharedContext,
    max_attempts: u32,
    backup_keep: usize,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let max_attempts = max_attempts.max(1);
    log::info!("[relay-inbox] worker 启动：轮询 {POLL_INTERVAL:?}，最多重试 {max_attempts} 次，保留 {backup_keep} 个备份");
    let mut landed_since_idle = false;
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let context = shared.current();
        let store = context.store.clone();
        let claim_now = context.clock.now_utc();
        let claimed = tokio::task::spawn_blocking(move || store.claim_next_inbox(claim_now)).await;
        let row = match claimed {
            Ok(Ok(Some(row))) => row,
            Ok(Ok(None)) => {
                if landed_since_idle {
                    landed_since_idle = false;
                    context.manifest.request_push();
                }
                if sleep_or_stop(&mut stop_rx, POLL_INTERVAL).await {
                    return;
                }
                continue;
            }
            Ok(Err(error)) => {
                log::warn!("[relay-inbox] 取队失败，{POLL_INTERVAL:?} 后再试: {error}");
                if sleep_or_stop(&mut stop_rx, POLL_INTERVAL).await {
                    return;
                }
                continue;
            }
            Err(error) => {
                log::warn!("[relay-inbox] 取队任务异常: {error}");
                if sleep_or_stop(&mut stop_rx, POLL_INTERVAL).await {
                    return;
                }
                continue;
            }
        };
        let sqlite = context.paths.sqlite.clone();
        let settle_now = context.clock.now_utc();
        let _guard = context.activity.begin(&row);
        let outcome = super::file_sync::land_inbox_item(&context, &row, backup_keep).await;
        if matches!(outcome, super::file_sync::LandOutcome::Landed { .. }) {
            landed_since_idle = true;
        }
        settle_at(sqlite, row, outcome, max_attempts, settle_now).await;
    }
}

pub async fn settle_at(
    sqlite_path: std::path::PathBuf,
    row: InboxRow,
    outcome: super::file_sync::LandOutcome,
    max_attempts: u32,
    now: chrono::DateTime<Utc>,
) {
    use super::file_sync::LandOutcome;

    let make_row = |status: VerifyStatus, detail: Option<String>, sesno_seen: Option<u32>| {
        let mut ledger_row = LedgerRow::new(
            row.msg_id.clone(),
            Direction::Inbound,
            row.location.clone(),
            row.file_name.clone(),
            status,
        );
        ledger_row.file_hash = row.declared_hash.clone();
        ledger_row.sesno_to = row.declared_sesno;
        ledger_row.sesno_seen = sesno_seen;
        ledger_row.verify_detail = detail;
        ledger_row.msg_timestamp = row.msg_timestamp.clone();
        ledger_row
    };

    let (ledger_rows, inbox_update) = match outcome {
        LandOutcome::Landed {
            status,
            detail,
            sesno_seen,
        } => {
            log::info!(
                "[relay-inbox] {} 落盘完成 ({}) sesno={:?} 第 {} 次尝试",
                row.file_name,
                status.as_str(),
                sesno_seen,
                row.attempts + 1
            );
            (
                vec![make_row(status, detail, sesno_seen)],
                InboxSettlement::Complete { status: status.as_str() },
            )
        }
        LandOutcome::Skipped { reason } => {
            log::info!("[relay-inbox] {} 跳过: {reason}", row.file_name);
            (
                vec![make_row(VerifyStatus::Skipped, Some(reason), None)],
                InboxSettlement::Complete { status: VerifyStatus::Skipped.as_str() },
            )
        }
        LandOutcome::Retry {
            status,
            error,
            sesno_seen,
        } => {
            let error = super::text::redact_url_queries(&error);
            let attempts = row.attempts + 1;
            let dead = attempts >= max_attempts;
            let wait = backoff_secs(attempts);
            let next = now + chrono::Duration::seconds(wait as i64);
            let mut rows = Vec::new();
            if dead {
                log::error!(
                    "[relay-inbox] {} 第 {attempts} 次失败，达到上限，标 dead: {} {error}",
                    row.file_name,
                    status.as_str()
                );
                rows.push(make_row(status, Some(format!("dead after {attempts} attempts: {error}")), sesno_seen));
            } else {
                log::warn!(
                    "[relay-inbox] {} 第 {attempts} 次失败，{wait}s 后重试: {} {error}",
                    row.file_name,
                    status.as_str()
                );
                if attempts == 1 {
                    rows.push(make_row(status, Some(error.clone()), sesno_seen));
                }
            }
            (
                rows,
                InboxSettlement::Fail {
                    attempts,
                    next,
                    status: status.as_str(),
                    error,
                    dead,
                },
            )
        }
    };

    let id_for_log = row.id.clone();
    let row_id = row.id;
    match tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).settle_inbox_and_ledger(&row_id, &ledger_rows, &inbox_update, now)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::warn!("[relay-inbox] settle {id_for_log} 失败: {error}"),
        Err(error) => log::warn!("[relay-inbox] settle {id_for_log} 任务异常: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::DateTime;

    fn item(msg_id: &str, file: &str, sesno: Option<u32>) -> InboxItem {
        InboxItem {
            msg_id: msg_id.into(),
            location: "site-a".into(),
            file_name: file.into(),
            dbnum: Some(6000),
            url: format!("http://a/assets/archives/{file}.cba"),
            declared_hash: Some("abc".into()),
            declared_sesno: sesno,
            msg_timestamp: None,
            target_path: None,
        }
    }

    fn ts(secs: i64) -> DateTime<Utc> { DateTime::<Utc>::from_timestamp(1_700_000_000 + secs, 0).unwrap() }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_secs(1), 4);
        assert_eq!(backoff_secs(2), 8);
        assert_eq!(backoff_secs(3), 16);
        assert_eq!(backoff_secs(7), 256);
        assert_eq!(backoff_secs(8), 300);
        assert_eq!(backoff_secs(40), 300, "不溢出");
    }

    #[test]
    fn enqueue_dedupes_and_supersedes() {
        let store = RelayStore::in_memory().unwrap();
        let now = ts(0);
        let first = store.enqueue_inbox_blocking(&[item("m1", "scb6000_0001", Some(33))], now).unwrap();
        let EnqueueOutcome::Queued { id: first_id, superseded } = &first[0] else { panic!("{first:?}") };
        assert_eq!(*superseded, 0);
        let first_id = first_id.clone();
        assert_eq!(
            store.enqueue_inbox_blocking(&[item("m1", "scb6000_0001", Some(33))], now).unwrap()[0],
            EnqueueOutcome::Duplicate { id: first_id.clone() }
        );
        let mut moved = item("m2", "scb6000_0001", Some(33));
        moved.url = "http://b/assets/archives/scb6000_0001.s33.cba".into();
        assert_eq!(
            store.enqueue_inbox_blocking(&[moved.clone()], now).unwrap()[0],
            EnqueueOutcome::Refreshed { id: first_id.clone() }
        );
        let refreshed = store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].url, moved.url);
        assert_eq!(refreshed[0].msg_id, "m2");
        store.claim_next_inbox(now).unwrap().unwrap();
        assert_eq!(
            store.enqueue_inbox_blocking(&[item("m2b", "scb6000_0001", Some(33))], now).unwrap()[0],
            EnqueueOutcome::Duplicate { id: first_id.clone() }
        );
        store.fail_inbox(&first_id, 1, now, "clone_failed", "x", false, now).unwrap();
        let newer = store.enqueue_inbox_blocking(&[item("m3", "scb6000_0001", Some(34))], ts(1)).unwrap();
        let EnqueueOutcome::Queued { superseded, .. } = newer[0] else { panic!("{newer:?}") };
        assert_eq!(superseded, 1);
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!(counts.pending, 1);
        assert_eq!(counts.retrying, 0, "新行 attempts=0");
        let states: Vec<_> = store
            .list_inbox_ro(None, 10)
            .unwrap()
            .into_iter()
            .map(|r| (r.declared_sesno, r.state))
            .collect();
        assert!(states.contains(&(Some(33), InboxState::Superseded)));
        assert!(states.contains(&(Some(34), InboxState::Pending)));
        let EnqueueOutcome::Queued { superseded, .. } =
            store.enqueue_inbox_blocking(&[item("m4", "scb6001_0001", None)], now).unwrap()[0]
        else {
            panic!()
        };
        assert_eq!(superseded, 0);
    }

    #[test]
    fn manifest_item_does_not_hijack_pending_broadcast_row() {
        let store = RelayStore::in_memory().unwrap();
        let now = ts(0);
        let EnqueueOutcome::Queued { id, .. } = &store
            .enqueue_inbox_blocking(&[item("ef3620aef6e4170a89b09f9d9b492037", "scb6003_0001", Some(5))], now)
            .unwrap()[0]
        else {
            panic!()
        };
        let id = id.clone();
        let mut manifest = item("manifest:sim-a:2026-11-06T19:05:30Z", "scb6003_0001", Some(5));
        manifest.url = "http://a/assets/archives/scb6003_0001.s5.cba?e=1&t=2".into();
        assert_eq!(
            store.enqueue_inbox_blocking(&[manifest.clone()], now).unwrap()[0],
            EnqueueOutcome::Duplicate { id: id.clone() }
        );
        let row = &store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap()[0];
        assert_eq!(row.msg_id, "ef3620aef6e4170a89b09f9d9b492037");
        assert!(row.url.ends_with("scb6003_0001.cba"), "地址也不动：{}", row.url);
        let mut changed = manifest;
        changed.declared_hash = Some("def".into());
        assert_eq!(
            store.enqueue_inbox_blocking(&[changed], now).unwrap()[0],
            EnqueueOutcome::Refreshed { id: id.clone() }
        );
        assert_eq!(
            store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap()[0].declared_hash.as_deref(),
            Some("def")
        );
    }

    #[test]
    fn claim_fail_retry_dead_lifecycle() {
        let store = RelayStore::in_memory().unwrap();
        let EnqueueOutcome::Queued { id, .. } = &store
            .enqueue_inbox_blocking(&[item("m1", "f", Some(1))], ts(0))
            .unwrap()[0]
        else {
            panic!()
        };
        let id = id.clone();
        assert!(store.claim_next_inbox(ts(-1)).unwrap().is_none());
        let claimed = store.claim_next_inbox(ts(0)).unwrap().expect("到点可取");
        assert_eq!(claimed.id, id);
        assert_eq!(claimed.state, InboxState::Running);
        assert!(store.claim_next_inbox(ts(0)).unwrap().is_none());
        store.fail_inbox(&id, 1, ts(4), "clone_failed", "boom", false, ts(0)).unwrap();
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!((counts.pending, counts.retrying, counts.dead), (1, 1, 0));
        assert!(store.claim_next_inbox(ts(3)).unwrap().is_none());
        let again = store.claim_next_inbox(ts(4)).unwrap().expect("退避到点");
        assert_eq!(again.attempts, 1);
        assert_eq!(again.last_error.as_deref(), Some("boom"));
        store.fail_inbox(&id, 12, ts(10), "hash_mismatch", "still bad", true, ts(5)).unwrap();
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!((counts.pending, counts.dead), (0, 1));
        assert!(store.claim_next_inbox(ts(100)).unwrap().is_none());
        assert!(store.retry_inbox(&id, ts(6)).unwrap());
        let retried = store.claim_next_inbox(ts(6)).unwrap().expect("重试后可取");
        assert_eq!(retried.attempts, 0);
        store
            .settle_inbox_and_ledger(&id, &[], &InboxSettlement::Complete { status: "ok" }, ts(7))
            .unwrap();
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!((counts.pending, counts.running, counts.done), (0, 0, 1));
        assert!(!store.retry_inbox(&id, ts(8)).unwrap());
        assert!(!store.retry_inbox("nope", ts(8)).unwrap());
    }

    #[test]
    fn recover_running_and_prune() {
        let store = RelayStore::in_memory().unwrap();
        let EnqueueOutcome::Queued { id, .. } = &store
            .enqueue_inbox_blocking(&[item("m1", "f", Some(1))], ts(0))
            .unwrap()[0]
        else {
            panic!()
        };
        let id = id.clone();
        store.claim_next_inbox(ts(0)).unwrap().unwrap();
        assert_eq!(store.recover_running_and_prune_inbox(7, ts(1)).unwrap(), (1, 0));
        assert_eq!(store.claim_next_inbox(ts(1)).unwrap().map(|r| r.id), Some(id.clone()));
        store
            .settle_inbox_and_ledger(&id, &[], &InboxSettlement::Complete { status: "ok" }, ts(2))
            .unwrap();
        assert_eq!(store.recover_running_and_prune_inbox(7, ts(3)).unwrap(), (0, 0));
        assert_eq!(store.recover_running_and_prune_inbox(7, ts(8 * 86_400)).unwrap(), (0, 1));
        assert_eq!(store.inbox_counts_ro().unwrap().done, 0);
    }

    #[test]
    fn enqueue_keeps_the_download_query() {
        let store = RelayStore::in_memory().unwrap();
        let mut queued = item("m-token", "scb6000_0001", Some(9));
        queued.url = "http://a/api/v1/collab/archives/scb6000_0001.s9.cba?e=1&t=secret-token".into();
        let EnqueueOutcome::Queued { id, .. } = &store.enqueue_inbox_blocking(&[queued.clone()], ts(0)).unwrap()[0] else {
            panic!()
        };
        let row = &store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap()[0];
        assert_eq!(row.id, *id);
        assert_eq!(row.url, queued.url);
        assert!(row.url.contains("t=secret-token"));
    }

    #[tokio::test]
    async fn settle_at_writes_inbox_and_ledger_in_single_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = dir.path().join("relay.sqlite");
        let store = RelayStore::new(&sqlite);
        let id = {
            let outcomes = store
                .enqueue_inbox_blocking(&[item("m-atomic", "scb6000_0001", Some(11))], ts(0))
                .unwrap();
            let EnqueueOutcome::Queued { id, .. } = &outcomes[0] else { panic!() };
            store.claim_next_inbox(ts(0)).unwrap().unwrap();
            id.clone()
        };
        let row = list_at(sqlite.clone(), Some(InboxState::Running), 10)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        settle_at(
            sqlite.clone(),
            row,
            super::super::file_sync::LandOutcome::Landed {
                status: VerifyStatus::Ok,
                detail: Some("hash=ok".into()),
                sesno_seen: Some(11),
            },
            12,
            ts(1),
        )
        .await;
        let snapshot = store.read_activity_ro(dir.path(), 10);
        assert_eq!(snapshot.landed.len(), 1);
        assert_eq!(snapshot.landed[0].outcome, "landed");
        let rows = store.list_inbox_ro(Some(InboxState::Done), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
    }
}
