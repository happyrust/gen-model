//! 收件箱 worker 正在处理的那一行（Spec 047）。
//!
//! 进程内只有一个槽：worker 一次只落一行。[`InFlightGuard`] 在 Drop 时如果槽里还是这一行就清空，
//! 异常和提前返回都不会把「正在同步」留在面板上。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use chrono::Utc;
use rusqlite::{Connection, params};
use serde::Serialize;

use super::inbox::InboxRow;
use super::{file_sync, ledger};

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

static CURRENT: LazyLock<Mutex<Option<InFlightActivity>>> = LazyLock::new(|| Mutex::new(None));

fn with_slot<T>(body: impl FnOnce(&mut Option<InFlightActivity>) -> T) -> T {
    let mut slot = CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body(&mut slot)
}

/// `begin` 到 Drop。只清掉自己登记的那一行，后来的 `begin` 不会被旧 guard 抹掉。
#[must_use = "Drop 时才清掉在途登记"]
pub struct InFlightGuard {
    inbox_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let inbox_id = std::mem::take(&mut self.inbox_id);
        if inbox_id.is_empty() {
            return;
        }
        with_slot(|slot| {
            if slot
                .as_ref()
                .is_some_and(|current| current.inbox_id == inbox_id)
            {
                *slot = None;
            }
        });
    }
}

/// 登记这一行，阶段从 `judge` 开始。`attempt` 是这次尝试（已失败次数 + 1）。
pub fn begin(row: &InboxRow) -> InFlightGuard {
    let activity = InFlightActivity {
        inbox_id: row.id.clone(),
        from: row.location.clone(),
        file_name: row.file_name.clone(),
        dbnum: row.dbnum,
        sesno: row.declared_sesno,
        stage: Stage::Judge,
        started_at: Utc::now().to_rfc3339(),
        attempt: row.attempts.saturating_add(1),
        bytes_done: 0,
        bytes_total: None,
    };
    let inbox_id = activity.inbox_id.clone();
    with_slot(|slot| *slot = Some(activity));
    InFlightGuard { inbox_id }
}

pub fn set_stage(inbox_id: &str, stage: Stage) {
    with_slot(|slot| {
        if let Some(current) = slot.as_mut().filter(|current| current.inbox_id == inbox_id) {
            current.stage = stage;
        }
    });
}

/// 更新已传输字节。`done` 只增不减；`total == None` 时保留已经知道的总量。
pub fn set_bytes(inbox_id: &str, done: u64, total: Option<u64>) {
    with_slot(|slot| {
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

pub fn current() -> Option<InFlightActivity> {
    with_slot(|slot| slot.clone())
}

#[derive(Debug, Clone, Default)]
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
    tokio::task::spawn_blocking(move || read_activity_tables(&sqlite, &archives, recent))
        .await
        .unwrap_or_else(|error| {
            log::warn!("collab activity 查询任务异常，按空结果返回: {error}");
            ActivityDbSnapshot::default()
        })
}

fn read_activity_tables(sqlite: &Path, archives: &Path, recent: u32) -> ActivityDbSnapshot {
    let Some(conn) = ledger::open_ro_if_exists(sqlite) else {
        return ActivityDbSnapshot::default();
    };
    let published = if ledger::table_exists(&conn, "e3d_sync_ledger") {
        match query_published(&conn, archives, recent) {
            Ok(rows) => rows,
            Err(error) => {
                log::warn!("collab activity 读取 published 失败，按空列表返回: {error}");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let has_inbox = ledger::table_exists(&conn, "relay_inbox");
    let landed = if has_inbox {
        match query_landed(&conn, recent) {
            Ok(rows) => rows,
            Err(error) => {
                log::warn!("collab activity 读取 landed 失败，按空列表返回: {error}");
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };
    let queued = if has_inbox {
        match query_queued(&conn) {
            Ok(count) => count,
            Err(error) => {
                log::warn!("collab activity 读取 queued 失败，按 0 返回: {error}");
                0
            }
        }
    } else {
        0
    };
    ActivityDbSnapshot {
        queued,
        published,
        landed,
    }
}

fn query_published(
    conn: &Connection,
    archives: &Path,
    recent: u32,
) -> rusqlite::Result<Vec<PublishedEntry>> {
    let mut stmt = conn.prepare(
        "SELECT file_name, sesno_from, sesno_to, diff_inserted, diff_deleted, diff_modified, \
         verify_status, created_at \
         FROM e3d_sync_ledger WHERE direction = 'outbound' \
         ORDER BY created_at DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![i64::from(recent)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, Option<i64>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    // 单次请求内对归档文件名做局部缓存，避免 2 秒高频轮询下对同名 .cba 重复调用 fs::metadata
    let mut size_cache: HashMap<String, Option<u64>> = HashMap::new();
    Ok(rows
        .into_iter()
        .map(
            |(file_name, sesno_from, sesno_to, inserted, deleted, modified, status, at)| {
                let sesno_to = opt_u32(sesno_to);
                let cba_name = file_sync::cba_file_name(&file_name, sesno_to);
                let cba_bytes = *size_cache
                    .entry(cba_name)
                    .or_insert_with(|| cba_len(archives, &file_name, sesno_to));
                let diff = if inserted.is_none() && deleted.is_none() && modified.is_none() {
                    None
                } else {
                    Some(ActivityDiff {
                        inserted: inserted.unwrap_or(0).max(0),
                        deleted: deleted.unwrap_or(0).max(0),
                        modified: modified.unwrap_or(0).max(0),
                    })
                };
                PublishedEntry {
                    at,
                    dbnum: dbnum_from_file_name(&file_name),
                    file_name,
                    sesno_from: opt_u32(sesno_from),
                    sesno_to,
                    cba_bytes,
                    diff,
                    status,
                }
            },
        )
        .collect())
}

fn query_landed(conn: &Connection, recent: u32) -> rusqlite::Result<Vec<LandedEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, location, file_name, dbnum, declared_sesno, created_at, updated_at, \
         state, attempts, last_error, last_status, next_retry_at \
         FROM relay_inbox \
         WHERE state IN ('done', 'dead') OR (state = 'pending' AND attempts > 0) \
         ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map(params![i64::from(recent)], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, String>(11)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut items = Vec::new();
    for (
        id,
        from,
        file_name,
        dbnum,
        sesno,
        received_at,
        finished_at,
        state,
        attempts,
        last_error,
        last_status,
        next_retry_at,
    ) in rows
    {
        let Some(outcome) = landing_outcome(&state, attempts, last_status.as_deref()) else {
            continue;
        };
        items.push(LandedEntry {
            dbnum: opt_u32(dbnum).or_else(|| dbnum_from_file_name(&file_name)),
            sesno: opt_u32(sesno),
            error: last_error
                .as_deref()
                .map(super::text::redact_url_queries),
            next_retry_at: (outcome == "retrying").then_some(next_retry_at),
            inbox_id: id,
            from,
            file_name,
            received_at,
            finished_at,
            outcome,
        });
    }
    Ok(items)
}

fn query_queued(conn: &Connection) -> rusqlite::Result<u64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM relay_inbox WHERE state = 'pending'",
        [],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as u64)
}

fn landing_outcome(state: &str, attempts: i64, last_status: Option<&str>) -> Option<&'static str> {
    match state {
        "done" if last_status == Some("skipped") => Some("skipped"),
        "done" => Some("landed"),
        "dead" => Some("dead"),
        "pending" if attempts > 0 => Some("retrying"),
        _ => None,
    }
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
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn opt_u32(value: Option<i64>) -> Option<u32> {
    value.and_then(|value| u32::try_from(value).ok())
}

fn cba_len(archives: &Path, file_name: &str, sesno_to: Option<u32>) -> Option<u64> {
    let name = file_sync::cba_file_name(file_name, sesno_to);
    std::fs::metadata(archives.join(name))
        .ok()
        .map(|meta| meta.len())
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{InboxRow, InboxState};

    fn sample(id: &str, attempts: u32) -> InboxRow {
        InboxRow {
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
    fn stages_serialize_snake_case() {
        assert_eq!(serde_json::to_value(Stage::Judge).unwrap(), "judge");
        assert_eq!(serde_json::to_value(Stage::Download).unwrap(), "download");
        assert_eq!(serde_json::to_value(Stage::Verify).unwrap(), "verify");
        assert_eq!(serde_json::to_value(Stage::Swap).unwrap(), "swap");
    }

    #[test]
    fn guard_clears_only_the_same_inbox_and_stages_advance() {
        let _lock = super::test_lock();
        let row = sample("inbox-a", 2);
        let guard = begin(&row);
        let seen = current().expect("begin 之后有在途行");
        assert_eq!(seen.inbox_id, "inbox-a");
        assert_eq!(seen.from, "yi-scb");
        assert_eq!(seen.file_name, "scb6000_0001");
        assert_eq!(seen.dbnum, Some(6000));
        assert_eq!(seen.sesno, Some(113));
        assert_eq!(seen.stage, Stage::Judge);
        assert_eq!(seen.attempt, 3);
        assert_eq!(seen.bytes_done, 0);
        assert_eq!(seen.bytes_total, None);
        chrono::DateTime::parse_from_rfc3339(&seen.started_at).expect("started_at 是 RFC3339");

        set_stage("other", Stage::Swap);
        assert_eq!(current().unwrap().stage, Stage::Judge);
        set_stage(&row.id, Stage::Download);
        set_stage(&row.id, Stage::Verify);
        set_stage(&row.id, Stage::Swap);
        assert_eq!(current().unwrap().stage, Stage::Swap);

        let other = sample("inbox-b", 0);
        let other_guard = begin(&other);
        drop(guard);
        assert_eq!(current().unwrap().inbox_id, "inbox-b");
        assert_eq!(current().unwrap().stage, Stage::Judge);
        assert_eq!(current().unwrap().attempt, 1);
        drop(other_guard);
        assert!(current().is_none());
    }

    #[test]
    fn bytes_only_move_forward_for_the_active_inbox() {
        let _lock = super::test_lock();
        let row = sample("inbox-bytes", 0);
        let guard = begin(&row);
        set_bytes(&row.id, 10, Some(100));
        set_bytes("other", 999, Some(1));
        set_bytes(&row.id, 4, None);
        set_bytes(&row.id, 40, None);
        let seen = current().unwrap();
        assert_eq!(seen.bytes_done, 40);
        assert_eq!(seen.bytes_total, Some(100));
        let value = serde_json::to_value(seen).unwrap();
        assert_eq!(value["stage"], "judge");
        assert_eq!(value["bytes_done"], 40);
        assert_eq!(value["bytes_total"], 100);
        drop(guard);
        assert!(current().is_none());
        set_bytes(&row.id, 80, Some(100));
        assert!(current().is_none());
    }
}
