//! 中继唯一 SQLite 持久层（ADR-105）：集中持有全部在用表 DDL、WAL PRAGMA、连接与事务。
//! 只读查询在库文件尚未创建时不建库不建表；读写侧在文件被删除或表缺失时自动重建。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params};

use super::activity::{ActivityDbSnapshot, ActivityDiff, LandedEntry, PublishedEntry, dbnum_from_file_name};
use super::config::same_ident;
use super::db_index::DbFileRecord;
use super::inbound::{EnqueueOutcome, InboxCounts, InboxItem, InboxRow, InboxState, MANIFEST_MSG_PREFIX};
use super::text::redact_url_queries;

pub const MAX_CHANGES_PER_ROW: usize = 20_000;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS e3d_sync_ledger (
    id             TEXT PRIMARY KEY,
    msg_id         TEXT NOT NULL,
    direction      TEXT NOT NULL,
    location       TEXT NOT NULL,
    file_name      TEXT NOT NULL,
    file_hash      TEXT,
    sesno_from     INTEGER,
    sesno_to       INTEGER,
    sesno_seen     INTEGER,
    diff_inserted  INTEGER,
    diff_deleted   INTEGER,
    diff_modified  INTEGER,
    diff_status    TEXT,
    verify_status  TEXT NOT NULL,
    verify_detail  TEXT,
    msg_timestamp  TEXT,
    created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_e3d_sync_ledger_created ON e3d_sync_ledger(created_at);
CREATE INDEX IF NOT EXISTS idx_e3d_sync_ledger_file    ON e3d_sync_ledger(file_name, created_at);
CREATE INDEX IF NOT EXISTS idx_e3d_sync_ledger_dir_file ON e3d_sync_ledger(direction, file_name, created_at);

CREATE TABLE IF NOT EXISTS e3d_sync_changes (
    ledger_id  TEXT NOT NULL,
    refno      TEXT NOT NULL,
    kind       TEXT NOT NULL,
    PRIMARY KEY (ledger_id, refno)
);

CREATE TABLE IF NOT EXISTS relay_sync_watermark (
    dbnum                  INTEGER PRIMARY KEY,
    file_name              TEXT NOT NULL,
    sesno                  INTEGER NOT NULL,
    last_seen_fingerprint  TEXT,
    updated_at             TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS relay_inbox (
    id             TEXT PRIMARY KEY,
    msg_id         TEXT NOT NULL,
    location       TEXT NOT NULL,
    file_name      TEXT NOT NULL,
    dbnum          INTEGER,
    url            TEXT NOT NULL,
    declared_hash  TEXT,
    declared_sesno INTEGER,
    msg_timestamp  TEXT,
    target_path    TEXT,
    state          TEXT NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 0,
    next_retry_at  TEXT NOT NULL,
    last_error     TEXT,
    last_status    TEXT,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_relay_inbox_state_retry ON relay_inbox(state, next_retry_at);
CREATE INDEX IF NOT EXISTS idx_relay_inbox_file        ON relay_inbox(file_name, created_at);

CREATE TABLE IF NOT EXISTS relay_source_cache (
    dbnum        INTEGER PRIMARY KEY,
    file_name    TEXT NOT NULL,
    sesno        INTEGER NOT NULL,
    fingerprint  TEXT NOT NULL,
    hash         TEXT NOT NULL,
    cba_name     TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS relay_peers (
    location     TEXT PRIMARY KEY,
    manifest     TEXT NOT NULL,
    outcome      TEXT NOT NULL,
    detail       TEXT,
    received_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS relay_copy_hash_cache (
    file_name    TEXT PRIMARY KEY,
    path         TEXT NOT NULL,
    fingerprint  TEXT NOT NULL,
    hash         TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS db_file_index (
    dbnum        INTEGER PRIMARY KEY,
    db_type      TEXT    NOT NULL DEFAULT '',
    file_name    TEXT    NOT NULL DEFAULT '',
    file_path    TEXT    NOT NULL DEFAULT '',
    project      TEXT    NOT NULL DEFAULT '',
    latest_sesno INTEGER NOT NULL DEFAULT 0,
    fingerprint  TEXT    NOT NULL DEFAULT '',
    scanned_at   TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_db_file_index_type ON db_file_index(db_type);

CREATE TABLE IF NOT EXISTS ref0_owner (
    dbnum     INTEGER NOT NULL,
    ref0      INTEGER NOT NULL,
    file_name TEXT    NOT NULL DEFAULT '',
    PRIMARY KEY (dbnum, ref0)
);
CREATE UNIQUE INDEX IF NOT EXISTS unique_ref0_owner_ref0 ON ref0_owner(ref0);

CREATE TABLE IF NOT EXISTS relay_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL, kind TEXT NOT NULL, peer TEXT NOT NULL,
    dbnum INTEGER, sesno INTEGER, attempt INTEGER
);
CREATE INDEX IF NOT EXISTS relay_events_by_db ON relay_events(dbnum,id);
CREATE INDEX IF NOT EXISTS relay_events_by_peer ON relay_events(peer COLLATE NOCASE,id);
CREATE TRIGGER IF NOT EXISTS relay_event_enqueue AFTER INSERT ON relay_inbox BEGIN
    INSERT INTO relay_events(ts,kind,peer,dbnum,sesno)
    VALUES(NEW.created_at,'enqueued',NEW.location,NEW.dbnum,NEW.declared_sesno);
END;
CREATE TRIGGER IF NOT EXISTS relay_event_inbox AFTER UPDATE ON relay_inbox
WHEN NEW.state IN ('done','dead','superseded','pending') BEGIN
    INSERT INTO relay_events(ts,kind,peer,dbnum,sesno,attempt)
    VALUES(NEW.updated_at,CASE
        WHEN NEW.state='done' AND NEW.last_status='skipped' THEN 'skipped'
        WHEN NEW.state='done' THEN 'landed'
        WHEN NEW.state='dead' AND NEW.last_status='settle_failed' THEN 'settle_failed'
        WHEN NEW.state='dead' THEN 'dead'
        WHEN NEW.state='superseded' THEN 'superseded'
        WHEN NEW.msg_id<>OLD.msg_id THEN 'token_refreshed'
        WHEN NEW.attempts>OLD.attempts THEN 'attempt_failed'
        ELSE 'retried' END,
        NEW.location,NEW.dbnum,NEW.declared_sesno,
        CASE WHEN NEW.state='done' THEN OLD.attempts+1 ELSE NULLIF(NEW.attempts,0) END);
END;
CREATE TRIGGER IF NOT EXISTS relay_event_prune AFTER INSERT ON relay_events
WHEN NEW.id % 256 = 0 BEGIN
    DELETE FROM relay_events WHERE id <= NEW.id - 50000;
END;
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outbound,
    Inbound,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Direction::Outbound => "outbound",
            Direction::Inbound => "inbound",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyStatus {
    Ok,
    HashMismatch,
    OpenFailed,
    SesnoMismatch,
    CloneFailed,
    Skipped,
    PublishFailed,
    Rejected,
}

impl VerifyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            VerifyStatus::Ok => "ok",
            VerifyStatus::HashMismatch => "hash_mismatch",
            VerifyStatus::OpenFailed => "open_failed",
            VerifyStatus::SesnoMismatch => "sesno_mismatch",
            VerifyStatus::CloneFailed => "clone_failed",
            VerifyStatus::Skipped => "skipped",
            VerifyStatus::PublishFailed => "publish_failed",
            VerifyStatus::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffStatus {
    Ok,
    Empty,
    Unavailable,
    Skipped,
}

impl DiffStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            DiffStatus::Ok => "ok",
            DiffStatus::Empty => "empty",
            DiffStatus::Unavailable => "unavailable",
            DiffStatus::Skipped => "skipped",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiffTally {
    pub inserted: u64,
    pub deleted: u64,
    pub modified: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEntry {
    pub refno: String,
    pub kind: &'static str,
}

#[derive(Debug, Clone)]
pub struct LedgerRow {
    pub msg_id: String,
    pub direction: Direction,
    pub location: String,
    pub file_name: String,
    pub file_hash: Option<String>,
    pub sesno_from: Option<u32>,
    pub sesno_to: Option<u32>,
    pub sesno_seen: Option<u32>,
    pub diff: Option<DiffTally>,
    pub diff_status: Option<DiffStatus>,
    pub verify_status: VerifyStatus,
    pub verify_detail: Option<String>,
    pub msg_timestamp: Option<String>,
    pub changes: Vec<ChangeEntry>,
}

impl LedgerRow {
    pub fn new(
        msg_id: impl Into<String>,
        direction: Direction,
        location: impl Into<String>,
        file_name: impl Into<String>,
        verify_status: VerifyStatus,
    ) -> Self {
        Self {
            msg_id: msg_id.into(),
            direction,
            location: location.into(),
            file_name: file_name.into(),
            file_hash: None,
            sesno_from: None,
            sesno_to: None,
            sesno_seen: None,
            diff: None,
            diff_status: None,
            verify_status,
            verify_detail: None,
            msg_timestamp: None,
            changes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watermark {
    pub dbnum: u32,
    pub file_name: String,
    pub sesno: u32,
    pub last_seen_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCache {
    pub fingerprint: String,
    pub sesno: u32,
    pub hash: String,
    pub cba_name: String,
}

#[derive(Debug, Clone)]
pub struct StoredPeer {
    pub location: String,
    pub manifest: String,
    pub outcome: String,
    pub detail: Option<String>,
    pub received_at: String,
}

pub enum InboxSettlement {
    Complete { status: &'static str },
    Fail {
        attempts: u32,
        next: DateTime<Utc>,
        status: &'static str,
        error: String,
        dead: bool,
    },
}

struct RelayStoreInner {
    sqlite_path: Option<PathBuf>,
    schema_ready: AtomicBool,
    mem_conn: Mutex<Option<Connection>>,
}

#[derive(Clone)]
pub struct RelayStore {
    inner: Arc<RelayStoreInner>,
}

impl RelayStore {
    pub fn new(sqlite_path: impl AsRef<Path>) -> Self {
        Self {
            inner: Arc::new(RelayStoreInner {
                sqlite_path: Some(sqlite_path.as_ref().to_path_buf()),
                schema_ready: AtomicBool::new(false),
                mem_conn: Mutex::new(None),
            }),
        }
    }

    #[cfg(test)]
    pub fn in_memory() -> rusqlite::Result<Self> {
        let conn = Connection::open_in_memory()?;
        ensure_schema_on(&conn)?;
        Ok(Self {
            inner: Arc::new(RelayStoreInner {
                sqlite_path: None,
                schema_ready: AtomicBool::new(true),
                mem_conn: Mutex::new(Some(conn)),
            }),
        })
    }

    fn with_rw<T>(&self, body: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        match &self.inner.sqlite_path {
            None => {
                let mut guard = self
                    .inner
                    .mem_conn
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let conn = guard.as_mut().expect("in-memory connection missing");
                body(conn)
            }
            Some(path) => {
                let existed = path.is_file();
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                let mut conn = Connection::open(path)?;
                conn.busy_timeout(Duration::from_secs(5))?;
                conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
                if !existed
                    || !self.inner.schema_ready.load(Ordering::Acquire)
                    || !table_exists(&conn, "relay_sync_watermark")
                    || !table_exists(&conn, "db_file_index")
                {
                    ensure_schema_on(&conn)?;
                    self.inner.schema_ready.store(true, Ordering::Release);
                }
                body(&mut conn)
            }
        }
    }

    fn with_ro<T>(&self, default: T, body: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        match &self.inner.sqlite_path {
            None => {
                let guard = self
                    .inner
                    .mem_conn
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(conn) = guard.as_ref() else {
                    return Ok(default);
                };
                body(conn)
            }
            Some(path) => {
                if !path.is_file() {
                    return Ok(default);
                }
                let conn = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                let _ = conn.busy_timeout(Duration::from_millis(500));
                body(&conn)
            }
        }
    }

    pub fn ensure_schema_blocking(&self) -> rusqlite::Result<()> {
        self.with_rw(|conn| ensure_schema_on(conn))
    }

    pub fn record_ledger_blocking(&self, rows: &[LedgerRow]) -> rusqlite::Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        self.with_rw(|conn| {
            let tx = conn.transaction()?;
            insert_ledger_rows_in_tx(&tx, rows)?;
            tx.commit()
        })
    }

    pub async fn record_ledger(&self, rows: Vec<LedgerRow>) {
        if rows.is_empty() {
            return;
        }
        let count = rows.len();
        let store = self.clone();
        match tokio::task::spawn_blocking(move || store.record_ledger_blocking(&rows)).await {
            Ok(Ok(())) => log::debug!("[sync-ledger] 已写入 {count} 行"),
            Ok(Err(error)) => log::warn!("[sync-ledger] 写台账失败（{count} 行丢弃，不影响同步）: {error}"),
            Err(error) => log::warn!("[sync-ledger] 写台账任务异常: {error}"),
        }
    }

    pub fn load_watermarks(&self) -> rusqlite::Result<BTreeMap<u32, Watermark>> {
        self.with_rw(|conn| load_watermarks_in(conn))
    }

    pub fn load_watermarks_ro(&self) -> rusqlite::Result<BTreeMap<u32, Watermark>> {
        self.with_ro(BTreeMap::new(), |conn| {
            if !table_exists(conn, "relay_sync_watermark") {
                return Ok(BTreeMap::new());
            }
            load_watermarks_in(conn)
        })
    }

    pub fn get_watermark(&self, dbnum: u32) -> rusqlite::Result<Option<Watermark>> {
        self.with_rw(|conn| {
            conn.query_row(
                "SELECT dbnum, file_name, sesno, last_seen_fingerprint FROM relay_sync_watermark WHERE dbnum = ?1",
                params![dbnum],
                |row| {
                    Ok(Watermark {
                        dbnum: row.get(0)?,
                        file_name: row.get(1)?,
                        sesno: row.get(2)?,
                        last_seen_fingerprint: row.get(3)?,
                    })
                },
            )
            .optional()
        })
    }

    pub fn set_watermark(
        &self,
        dbnum: u32,
        file_name: &str,
        sesno: u32,
        fingerprint: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| set_watermark_in(conn, dbnum, file_name, sesno, fingerprint))
    }

    pub fn upsert_watermark_blocking(&self, dbnum: u32, file_name: &str, sesno: u32) -> rusqlite::Result<()> {
        self.set_watermark(dbnum, file_name, sesno, None)
    }

    #[allow(dead_code)]
    pub async fn upsert_watermark(&self, dbnum: u32, file_name: String, sesno: u32) {
        let store = self.clone();
        match tokio::task::spawn_blocking(move || store.upsert_watermark_blocking(dbnum, &file_name, sesno)).await {
            Ok(Ok(())) => log::debug!("[sync-ledger] relay_sync_watermark dbnum={dbnum} -> sesno {sesno}"),
            Ok(Err(error)) => log::warn!("[sync-ledger] 写 relay_sync_watermark 失败 dbnum={dbnum}: {error}"),
            Err(error) => log::warn!("[sync-ledger] 写 relay_sync_watermark 任务异常: {error}"),
        }
    }

    pub fn touch_watermark_fingerprint(&self, dbnum: u32, fingerprint: &str) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            conn.execute(
                "UPDATE relay_sync_watermark SET last_seen_fingerprint = ?2, updated_at = ?3 WHERE dbnum = ?1",
                params![dbnum, fingerprint, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
    }

    pub fn load_all_source_caches(&self) -> rusqlite::Result<HashMap<u32, SourceCache>> {
        self.with_rw(|conn| {
            let mut stmt = conn.prepare("SELECT dbnum, sesno, hash, cba_name, fingerprint FROM relay_source_cache")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)? as u32,
                    SourceCache {
                        sesno: row.get::<_, i64>(1)? as u32,
                        hash: row.get(2)?,
                        cba_name: row.get(3)?,
                        fingerprint: row.get(4)?,
                    },
                ))
            })?;
            let mut out = HashMap::new();
            for row in rows {
                let (dbnum, cache) = row?;
                out.insert(dbnum, cache);
            }
            Ok(out)
        })
    }

    pub fn put_source_cache(
        &self,
        dbnum: u32,
        file_name: &str,
        sesno: u32,
        fingerprint: &str,
        hash: &str,
        cba_name: &str,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            conn.execute(
                "INSERT INTO relay_source_cache (dbnum, file_name, sesno, fingerprint, hash, cba_name, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(dbnum) DO UPDATE SET file_name = excluded.file_name, sesno = excluded.sesno,
                   fingerprint = excluded.fingerprint, hash = excluded.hash, cba_name = excluded.cba_name,
                   updated_at = excluded.updated_at",
                params![dbnum, file_name, sesno, fingerprint, hash, cba_name, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
    }

    pub fn get_copy_hash_cache(&self, file_name: &str, fingerprint: &str) -> Option<String> {
        self.with_rw(|conn| {
            conn.query_row(
                "SELECT hash FROM relay_copy_hash_cache WHERE file_name = ?1 AND fingerprint = ?2",
                params![file_name, fingerprint],
                |row| row.get::<_, String>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
    }

    pub fn put_copy_hash_cache(
        &self,
        file_name: &str,
        path: &str,
        fingerprint: &str,
        hash: &str,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            conn.execute(
                "INSERT INTO relay_copy_hash_cache (file_name, path, fingerprint, hash, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(file_name) DO UPDATE SET path = excluded.path, fingerprint = excluded.fingerprint,
                   hash = excluded.hash, updated_at = excluded.updated_at",
                params![file_name, path, fingerprint, hash, Utc::now().to_rfc3339()],
            )?;
            Ok(())
        })
    }

    pub(crate) fn bind_member(&self, cfg: &super::RelayConfig, activation: &str) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            let tx=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let previous=tx.query_row("SELECT instance,revision FROM relay_membership WHERE project=?1 COLLATE NOCASE AND group_id=?2 COLLATE NOCASE AND member=?3 COLLATE NOCASE",
                params![cfg.project_code,cfg.group_id,cfg.location], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
            let revision=cfg.generation.map(|v|v.to_string()).unwrap_or_default();
            let id=previous.as_ref().map(|(id,_)|id.clone()).unwrap_or_else(||uuid::Uuid::new_v4().to_string());
            if previous.is_none() {
                tx.execute_batch("DELETE FROM relay_sync_watermark;DELETE FROM relay_source_cache;DELETE FROM relay_peers;DELETE FROM relay_copy_hash_cache;")?;
            }
            tx.execute("INSERT OR REPLACE INTO relay_membership VALUES (1,?1,?2,?3,?4,?5,?6)",
                params![cfg.project_code,cfg.group_id,cfg.location,id,revision,activation])?;
            tx.execute("UPDATE relay_inbox SET state='quarantined',last_status='previous_membership',url='' WHERE instance IS NOT ?1 AND state IN ('pending','running','dead','settlement_pending')",[&id])?;
            if previous.is_some_and(|(_,old)|old!=revision) {
                tx.execute("UPDATE relay_inbox SET state='quarantined', last_status='refresh_required',url='' WHERE instance=?1 AND state IN ('pending','running','dead')",[&id])?;
                tx.execute_batch("DELETE FROM relay_peers;")?;
            }
            tx.commit()
        })
    }

    pub(crate) fn retire_member(&self) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "DELETE FROM relay_membership;
                UPDATE relay_inbox SET state='quarantined',last_status='retired_membership',url=''
                WHERE state IN ('pending','running','dead','settlement_pending');",
            )?;
            tx.commit()
        })
    }

    pub(crate) fn authorized(&self, id: &str, activation: &str) -> bool {
        self.with_ro(false, |conn|conn.query_row("SELECT EXISTS(SELECT 1 FROM relay_inbox i JOIN relay_membership m ON i.instance=m.instance WHERE i.id=?1 AND m.activation=?2 AND i.state IN ('running','settlement_pending'))",params![id,activation], |r|r.get(0))).unwrap_or(false)
    }

    pub(crate) fn mark_landed(&self, id: &str, now: DateTime<Utc>) -> rusqlite::Result<()> {
        self.with_rw(|conn|conn.execute("UPDATE relay_inbox SET finished_at=COALESCE(finished_at,?1) WHERE id=?2 AND state='settlement_pending'",params![now.to_rfc3339(),id]).map(|_|()))
    }

    pub(crate) fn reconcile_sessions(
        &self,
        activation: &str,
        manifest: &super::protocol::Manifest,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for entry in &manifest.owned {
                tx.execute(
                    "UPDATE relay_inbox SET state='quarantined',last_status='source_regressed',updated_at=?1,url=''
                    WHERE state='pending' AND file_name=?2 AND location=?3 COLLATE NOCASE AND declared_sesno>?4
                    AND julianday(msg_timestamp)<julianday(?5)
                    AND instance=(SELECT instance FROM relay_membership WHERE activation=?6)",
                    params![
                        now.to_rfc3339(),
                        entry.file_name,
                        manifest.location,
                        entry.sesno,
                        manifest.generated_at,
                        activation
                    ],
                )?;
            }
            tx.commit()
        })
    }

    pub(crate) fn enqueue_scoped(
        &self,
        items: &[InboxItem],
        now: DateTime<Utc>,
        activation: &str,
    ) -> rusqlite::Result<Vec<EnqueueOutcome>> {
        self.with_rw(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !activation.is_empty()
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM relay_membership WHERE activation=?1)",
                    [activation],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let mut out = vec![];
            for item in items {
                out.push(enqueue_inbox_in(&tx, item, now)?);
            }
            tx.commit()?;
            Ok(out)
        })
    }

    #[cfg(test)]
    pub fn enqueue_inbox_blocking(
        &self,
        items: &[InboxItem],
        now: DateTime<Utc>,
    ) -> rusqlite::Result<Vec<EnqueueOutcome>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        self.with_rw(|conn| {
            let tx = conn.transaction()?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(enqueue_inbox_in(&tx, item, now)?);
            }
            tx.commit()?;
            Ok(out)
        })
    }

    pub fn claim_next_inbox(&self, now: DateTime<Utc>) -> rusqlite::Result<Option<InboxRow>> {
        self.with_rw(|conn| claim_next_inbox_in(conn, now))
    }

    #[cfg(test)]
    pub fn fail_inbox(
        &self,
        id: &str,
        attempts: u32,
        next_retry_at: DateTime<Utc>,
        status: &str,
        error: &str,
        dead: bool,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| fail_inbox_in(conn, id, attempts, next_retry_at, status, error, dead, now))
    }

    pub fn retry_inbox(&self, id: &str, now: DateTime<Utc>) -> rusqlite::Result<bool> {
        self.with_rw(|conn| retry_inbox_in(conn, id, now))
    }

    pub fn recover_running_and_prune_inbox(&self, keep_days: i64, now: DateTime<Utc>) -> rusqlite::Result<(usize, usize)> {
        self.with_rw(|conn| {
            let recovered = recover_running_inbox_in(conn, now)?;
            let pruned = prune_inbox_in(conn, keep_days, now)?;
            Ok((recovered, pruned))
        })
    }

    pub(crate) fn journal_swap(
        &self,
        id: &str,
        activation: &str,
        target: &Path,
        backup: Option<&Path>,
        hash: &str,
        session: u32,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            let tx=conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let path=target.to_string_lossy();
            let previous=backup.map(|p|p.to_string_lossy().to_string());
            let changed=tx.execute("UPDATE relay_inbox SET state='settlement_pending',target_path=?1,backup_path=?2,
              verified_hash=?3,verified_session=?4,updated_at=?5
              WHERE id=?6 AND state='running' AND instance=(SELECT instance FROM relay_membership WHERE activation=?7)",
              params![path,previous,hash,session,now.to_rfc3339(),id,activation])?;
            if changed!=1 {return Err(rusqlite::Error::InvalidQuery);}
            if let Some(backup)=previous {
                tx.execute("INSERT OR REPLACE INTO relay_backup_order(path,target) VALUES(?1,?2)",params![backup,path])?;
            }
            tx.commit()
        })
    }

    pub(crate) fn pending_swap(
        &self,
        id: &str,
    ) -> rusqlite::Result<Option<(PathBuf, Option<PathBuf>, String, u32)>> {
        self.with_rw(|conn| conn.query_row("SELECT target_path,backup_path,verified_hash,verified_session FROM relay_inbox WHERE id=?1 AND state='settlement_pending' AND instance=(SELECT instance FROM relay_membership)",[id],|r| {
            Ok((PathBuf::from(r.get::<_,String>(0)?),r.get::<_,Option<String>>(1)?.map(PathBuf::from),r.get(2)?,r.get(3)?))
        }).optional())
    }

    pub(crate) fn postpone_settlement(&self, id: &str, reason: &str, now: DateTime<Utc>) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            let failures = conn.query_row("SELECT settle_attempts FROM relay_inbox WHERE id=?1", [id], |r| {
                r.get::<_, u32>(0)
            })?;
            let delay = 1_i64 << failures.min(6);
            if failures == 2 || failures > 0 && failures % 10 == 0 {
                log::warn!("收件 {id} 连续结算失败，保留换入记录");
            }
            conn.execute(
                "UPDATE relay_inbox SET settle_attempts=settle_attempts+1,last_error=?1,
         last_status='settle_failed',next_retry_at=?2,updated_at=?3
         WHERE id=?4 AND state='settlement_pending'",
                params![
                    reason,
                    (now + chrono::Duration::seconds(delay)).to_rfc3339(),
                    now.to_rfc3339(),
                    id
                ],
            )
            .map(|_| ())
        })
    }

    pub(crate) fn backup_order(&self, target: &Path) -> rusqlite::Result<Vec<PathBuf>> {
        self.with_rw(|conn| {
            let mut stmt =
                conn.prepare("SELECT path FROM relay_backup_order WHERE target=?1 ORDER BY serial DESC")?;
            let rows = stmt.query_map([target.to_string_lossy().as_ref()], |row| {
                row.get::<_, String>(0).map(PathBuf::from)
            })?;
            rows.collect()
        })
    }

    pub(crate) fn forget_backup(&self, path: &Path) {
        let _ = self.with_rw(|conn| {
            conn.execute(
                "DELETE FROM relay_backup_order WHERE path=?1",
                [path.to_string_lossy().as_ref()],
            )
        });
    }

    pub fn settle_inbox_and_ledger(
        &self,
        inbox_id: &str,
        ledger_rows: &[LedgerRow],
        update: &InboxSettlement,
        now: DateTime<Utc>,
        receipt: Option<(u32, &str, u32)>,
        settled: DateTime<Utc>,
    ) -> rusqlite::Result<()> {
        self.with_rw(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: String = tx.query_row(
                "SELECT state FROM relay_inbox WHERE id=?1 AND instance IS (SELECT instance FROM relay_membership)",
                [inbox_id],
                |r| r.get(0),
            )?;
            if current == "done" {
                return Ok(());
            }
            if !matches!(current.as_str(), "running" | "settlement_pending" | "pending") {
                return Err(rusqlite::Error::InvalidQuery);
            }
            if let Some((n, name, sn)) = receipt {
                set_watermark_in(&tx, n, name, sn, None)?;
            }
            tx.execute(
                "UPDATE relay_inbox SET finished_at=COALESCE(finished_at,?1),settled_at=?2 WHERE id=?3",
                params![now.to_rfc3339(), settled.to_rfc3339(), inbox_id],
            )?;
            if !ledger_rows.is_empty() {
                insert_ledger_rows_in_tx(&tx, ledger_rows)?;
            }
            match update {
                InboxSettlement::Complete { status } => complete_inbox_in(&tx, inbox_id, status, now)?,
                InboxSettlement::Fail { attempts, next, status, error, dead } => {
                    fail_inbox_in(&tx, inbox_id, *attempts, *next, status, error, *dead, now)?
                }
            }
            tx.commit()
        })
    }

    pub fn events_ro(&self, q: crate::EventQuery, limit: u32) -> rusqlite::Result<crate::EventPage> {
        let empty = || crate::EventPage { events: vec![], oldest_id: None, limit };
        self.with_ro(empty(), |conn| {
            if !table_exists(conn, "relay_events") { return Ok(empty()); }
            let tx = conn.unchecked_transaction()?;
            let filter = "WHERE (?1 IS NULL OR dbnum=?1) AND (?2 IS NULL OR peer=?2 COLLATE NOCASE)
                AND (?3 IS NULL OR instr(','||?3||',', ','||kind||',')>0)";
            let oldest_id = tx.query_row(&format!("SELECT MIN(id) FROM relay_events {filter}"),
                params![q.dbnum, q.peer, q.kind], |r| r.get(0))?;
            let order = if q.after.is_some() { "ASC" } else { "DESC" };
            let sql = format!("SELECT id,ts,kind,peer,dbnum,sesno,attempt FROM relay_events {filter}
                AND id < ?4 AND id > ?5 ORDER BY id {order} LIMIT ?6");
            let events = tx.prepare(&sql)?.query_map(
                params![q.dbnum, q.peer, q.kind, q.before.unwrap_or(i64::MAX), q.after.unwrap_or(0), limit],
                |r| {
                    let peer: String = r.get(3)?;
                    Ok(crate::Event {
                        id: r.get(0)?, ts: r.get(1)?, kind: r.get(2)?,
                        peer: if super::config::is_ident(&peer) { peer } else { String::new() },
                        dbnum: r.get(4)?, sesno: r.get(5)?, attempt: r.get(6)?,
                    })
                },
            )?.collect::<rusqlite::Result<Vec<_>>>()?;
            tx.commit()?;
            Ok(crate::EventPage { events, oldest_id, limit })
        })
    }

    pub fn inbox_counts_ro(&self) -> rusqlite::Result<InboxCounts> {
        self.with_ro(InboxCounts::default(), |conn| {
            if !table_exists(conn, "relay_inbox") {
                return Ok(InboxCounts::default());
            }
            counts_inbox_in(conn)
        })
    }

    pub fn list_inbox_ro(&self, state: Option<InboxState>, limit: usize) -> rusqlite::Result<Vec<InboxRow>> {
        self.with_ro(Vec::new(), |conn| {
            if !table_exists(conn, "relay_inbox") {
                return Ok(Vec::new());
            }
            list_inbox_in(conn, state, limit)
        })
    }

    pub fn list_peers_ro(&self) -> rusqlite::Result<Vec<StoredPeer>> {
        self.with_ro(Vec::new(), |conn| {
            if !table_exists(conn, "relay_peers") {
                return Ok(Vec::new());
            }
            let mut stmt = conn.prepare(
                "SELECT location, manifest, outcome, detail, received_at FROM relay_peers ORDER BY location",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(StoredPeer {
                    location: row.get(0)?,
                    manifest: row.get(1)?,
                    outcome: row.get(2)?,
                    detail: row.get(3)?,
                    received_at: row.get(4)?,
                })
            })?;
            rows.collect()
        })
    }

    pub fn forget_peer_if_matches(
        &self,
        location: &str,
        matches_manifest_body: impl Fn(&str) -> bool,
    ) -> rusqlite::Result<bool> {
        self.with_rw(|conn| {
            let rows: Vec<(String, String)> = {
                let mut stmt = conn.prepare("SELECT location, manifest FROM relay_peers")?;
                let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                mapped.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let Some(stored) = rows.into_iter().find_map(|(stored, body)| {
                (same_ident(&stored, location) && matches_manifest_body(&body)).then_some(stored)
            }) else {
                return Ok(false);
            };
            conn.execute("DELETE FROM relay_peers WHERE location = ?1", params![stored])?;
            Ok(true)
        })
    }

    /// 写入对端清单并返回旧清单原文（若同 location 已有记录），便于检测 host 翻转冲突。
    pub fn upsert_peer(
        &self,
        location: &str,
        manifest_text: &str,
        outcome: &str,
        detail: Option<&str>,
        now: DateTime<Utc>,
    ) -> rusqlite::Result<Option<String>> {
        self.with_rw(|conn| {
            let existing: Vec<(String, String, String)> = {
                let mut stmt = conn.prepare("SELECT location, manifest, outcome FROM relay_peers")?;
                let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut stored_location = location.to_string();
            let mut prev_body = None;
            if let Some((stored, body, previous)) = existing.into_iter().find(|(stored, _, _)| same_ident(stored, location)) {
                stored_location = stored;
                prev_body = (previous == "ok").then_some(body);
            }
            conn.execute(
                "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(location) DO UPDATE SET manifest = excluded.manifest, outcome = excluded.outcome,
                   detail = excluded.detail, received_at = excluded.received_at",
                params![stored_location, manifest_text, outcome, detail, now.to_rfc3339()],
            )?;
            Ok(prev_body)
        })
    }

    pub fn read_activity_ro(&self, archives: &Path, recent: u32) -> ActivityDbSnapshot {
        self.with_ro(ActivityDbSnapshot::default(), |conn| {
            let published = if table_exists(conn, "e3d_sync_ledger") {
                match query_published(conn, archives, recent) {
                    Ok(rows) => rows,
                    Err(error) => {
                        log::warn!("collab activity 读取 published 失败，按空列表返回: {error}");
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            };
            let has_inbox = table_exists(conn, "relay_inbox");
            let landed = if has_inbox {
                match query_landed(conn, recent) {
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
                match query_queued(conn) {
                    Ok(count) => count,
                    Err(error) => {
                        log::warn!("collab activity 读取 queued 失败，按 0 返回: {error}");
                        0
                    }
                }
            } else {
                0
            };
            Ok(ActivityDbSnapshot { queued, published, landed })
        })
        .unwrap_or_default()
    }

    pub fn all_db_files(&self) -> Vec<DbFileRecord> {
        self.with_rw(|conn| query_all_db_files(conn)).unwrap_or_default()
    }

    pub fn all_db_files_ro(&self) -> Option<Vec<DbFileRecord>> {
        self.with_ro(None, |conn| {
            if !table_exists(conn, "db_file_index") {
                return Ok(None);
            }
            Ok(query_all_db_files(conn).ok())
        })
        .unwrap_or(None)
    }

    #[cfg(test)]
    pub fn fingerprint_of(&self, dbnum: u32) -> Option<String> {
        self.with_rw(|conn| {
            conn.query_row(
                "SELECT fingerprint FROM db_file_index WHERE dbnum = ?1",
                params![dbnum],
                |row| row.get::<_, String>(0),
            )
            .optional()
        })
        .ok()
        .flatten()
    }

    #[cfg(test)]
    pub fn upsert_db_file(&self, rec: &DbFileRecord) -> rusqlite::Result<()> {
        self.with_rw(|conn| upsert_db_file_in(conn, rec))
    }

    #[cfg(test)]
    pub fn replace_ref0_owners(&self, dbnum: u32, file_name: &str, ref0s: &[u32]) -> rusqlite::Result<()> {
        self.with_rw(|conn| replace_ref0_owners_in(conn, dbnum, file_name, ref0s))
    }

    #[cfg(test)]
    pub fn dbnum_by_ref0(&self, ref0: u32) -> Option<u32> {
        self.with_rw(|conn| {
            conn.query_row("SELECT dbnum FROM ref0_owner WHERE ref0 = ?1", params![ref0], |r| r.get(0))
                .optional()
        })
        .ok()
        .flatten()
    }

    #[cfg(test)]
    pub fn ref0s_by_dbnum(&self, dbnum: u32) -> Vec<u32> {
        self.with_rw(|conn| {
            let mut stmt = conn.prepare("SELECT ref0 FROM ref0_owner WHERE dbnum = ?1 ORDER BY ref0")?;
            let rows = stmt.query_map(params![dbnum], |row| row.get::<_, u32>(0))?;
            Ok(rows.flatten().collect())
        })
        .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn dbfile_of(&self, dbnum: u32) -> Option<String> {
        self.with_rw(|conn| {
            conn.query_row(
                "SELECT file_name FROM ref0_owner WHERE dbnum = ?1 LIMIT 1",
                params![dbnum],
                |r| r.get(0),
            )
            .optional()
        })
        .ok()
        .flatten()
    }

    #[cfg(test)]
    pub fn resolve_dbnums(&self, ref0s: &[u32]) -> Vec<u32> {
        self.with_rw(|conn| {
            let mut set = std::collections::BTreeSet::new();
            let mut stmt = conn.prepare("SELECT dbnum FROM ref0_owner WHERE ref0 = ?1")?;
            for &ref0 in ref0s {
                if let Some(dbnum) = stmt.query_row(params![ref0], |r| r.get::<_, u32>(0)).optional()? {
                    set.insert(dbnum);
                }
            }
            Ok(set.into_iter().collect())
        })
        .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn dbnums_by_type(&self, db_type: &str) -> Vec<u32> {
        self.with_rw(|conn| {
            let mut stmt = conn.prepare("SELECT dbnum FROM db_file_index WHERE UPPER(db_type) = UPPER(?1)")?;
            let rows = stmt.query_map(params![db_type], |row| row.get::<_, u32>(0))?;
            Ok(rows.flatten().collect())
        })
        .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn db_file_count(&self) -> usize {
        self.with_rw(|conn| db_file_count_in(conn)).unwrap_or(0)
    }

    pub fn sync_db_index_batch(
        &self,
        records: &[(&DbFileRecord, &[u32])],
        force: bool,
    ) -> rusqlite::Result<(usize, usize, usize, usize, Vec<String>)> {
        self.with_rw(|conn| {
            let mut scanned = 0;
            let mut skipped = 0;
            let mut ref0_total = 0;
            let mut errors = Vec::new();
            for &(rec, ref0s) in records {
                if !force
                    && let Ok(Some(stored)) = file_by_dbnum_in(conn, rec.dbnum)
                    && stored.latest_sesno == rec.latest_sesno
                    && stored.fingerprint == rec.fingerprint
                    && stored.file_path == rec.file_path
                {
                    skipped += 1;
                    continue;
                }
                if let Err(error) = upsert_db_file_in(conn, rec) {
                    errors.push(format!("{}: {error}", rec.file_path));
                    continue;
                }
                match replace_ref0_owners_in(conn, rec.dbnum, &rec.file_name, ref0s) {
                    Ok(()) => ref0_total += ref0s.len(),
                    Err(error) => log::debug!("db_index {}: 区段归属没记上: {error}", rec.file_path),
                }
                scanned += 1;
            }
            let total = db_file_count_in(conn).unwrap_or(0);
            Ok((scanned, skipped, total, ref0_total, errors))
        })
    }

    #[cfg(test)]
    pub(crate) fn test_with_rw<T>(&self, body: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
        self.with_rw(body)
    }
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .unwrap_or(false)
}

fn ensure_schema_on(conn: &Connection) -> rusqlite::Result<()> {
    if table_exists(conn, "db_file_index") {
        let has_db_type = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('db_file_index') WHERE name = 'db_type'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        if !has_db_type {
            conn.execute_batch("DROP TABLE IF EXISTS db_file_index;")?;
        }
    }
    if table_exists(conn, "ref0_owner") {
        let has_file_name = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('ref0_owner') WHERE name = 'file_name'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0;
        if !has_file_name {
            conn.execute_batch("DROP TABLE IF EXISTS ref0_owner;")?;
        }
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(SCHEMA_SQL)?;
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS relay_membership (
          singleton INTEGER PRIMARY KEY CHECK(singleton=1), project TEXT NOT NULL,
          group_id TEXT NOT NULL, member TEXT NOT NULL, instance TEXT NOT NULL,
          revision TEXT NOT NULL, activation TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS relay_migrations (version INTEGER PRIMARY KEY);
    ",
    )?;
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('relay_inbox') WHERE name='instance')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "
            ALTER TABLE relay_inbox ADD COLUMN instance TEXT;
            ALTER TABLE relay_inbox ADD COLUMN project_code TEXT;
            ALTER TABLE relay_inbox ADD COLUMN group_id TEXT;
            ALTER TABLE relay_inbox ADD COLUMN receiver TEXT;
            ALTER TABLE relay_inbox ADD COLUMN execution TEXT;
            ALTER TABLE relay_inbox ADD COLUMN started_at TEXT;
            ALTER TABLE relay_inbox ADD COLUMN finished_at TEXT;
            ALTER TABLE relay_inbox ADD COLUMN settled_at TEXT;
            ALTER TABLE relay_inbox ADD COLUMN settle_attempts INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE relay_inbox ADD COLUMN backup_path TEXT;
            ALTER TABLE relay_inbox ADD COLUMN verified_hash TEXT;
            ALTER TABLE relay_inbox ADD COLUMN verified_session INTEGER;
            CREATE INDEX IF NOT EXISTS relay_inbox_instance ON relay_inbox(instance,file_name,declared_sesno,state);
            UPDATE relay_inbox SET state='quarantined', last_status='unknown_membership',url=''
             WHERE state IN ('pending','running','dead','settlement_pending');
            INSERT OR IGNORE INTO relay_migrations VALUES(1);
        ",
        )?;
    }
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS relay_backup_order (
          serial INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT UNIQUE NOT NULL, target TEXT NOT NULL);
        CREATE TRIGGER IF NOT EXISTS relay_event_recovery AFTER UPDATE OF state ON relay_inbox
        WHEN NEW.state<>OLD.state AND NEW.state IN ('quarantined','settlement_pending') BEGIN
          INSERT INTO relay_events(ts,kind,peer,dbnum,sesno,attempt)
          VALUES(NEW.updated_at,NEW.state,NEW.location,NEW.dbnum,NEW.declared_sesno,NEW.attempts);
        END;
    ",
    )?;
    tx.commit()
}

fn insert_ledger_rows_in_tx(tx: &Transaction<'_>, rows: &[LedgerRow]) -> rusqlite::Result<()> {
    for row in rows {
        insert_ledger_row(tx, row)?;
    }
    Ok(())
}

fn insert_ledger_row(conn: &Connection, row: &LedgerRow) -> rusqlite::Result<()> {
    let id = uuid::Uuid::new_v4().to_string();
    let created_at = Utc::now().to_rfc3339();
    let (changes, truncated_total) = if row.changes.len() > MAX_CHANGES_PER_ROW {
        (&row.changes[..MAX_CHANGES_PER_ROW], Some(row.changes.len()))
    } else {
        (&row.changes[..], None)
    };
    let verify_detail = match truncated_total {
        Some(total) => Some(match &row.verify_detail {
            Some(detail) => format!("{detail}; changes_truncated:{total}"),
            None => format!("changes_truncated:{total}"),
        }),
        None => row.verify_detail.clone(),
    };
    conn.execute(
        "INSERT INTO e3d_sync_ledger (
            id, msg_id, direction, location, file_name, file_hash,
            sesno_from, sesno_to, sesno_seen,
            diff_inserted, diff_deleted, diff_modified, diff_status,
            verify_status, verify_detail, msg_timestamp, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
        params![
            id,
            row.msg_id,
            row.direction.as_str(),
            row.location,
            row.file_name,
            row.file_hash,
            row.sesno_from,
            row.sesno_to,
            row.sesno_seen,
            row.diff.map(|d| d.inserted as i64),
            row.diff.map(|d| d.deleted as i64),
            row.diff.map(|d| d.modified as i64),
            row.diff_status.map(DiffStatus::as_str),
            row.verify_status.as_str(),
            verify_detail,
            row.msg_timestamp,
            created_at,
        ],
    )?;
    let event = match (row.direction, row.verify_status) {
        (Direction::Outbound, VerifyStatus::Ok) => Some("published"),
        (Direction::Outbound, VerifyStatus::Skipped) => Some("publish_skipped"),
        (Direction::Outbound, _) => Some("publish_failed"),
        (Direction::Inbound, VerifyStatus::Rejected) => Some("rejected"),
        _ => None,
    };
    if let Some(kind) = event {
        conn.execute("INSERT INTO relay_events(ts,kind,peer,dbnum,sesno) VALUES(?1,?2,?3,?4,?5)",
            params![created_at, kind, row.location, dbnum_from_file_name(&row.file_name), row.sesno_to])?;
    }
    if !changes.is_empty() {
        let mut stmt = conn.prepare_cached(
            "INSERT OR IGNORE INTO e3d_sync_changes (ledger_id, refno, kind) VALUES (?1, ?2, ?3)",
        )?;
        for change in changes {
            stmt.execute(params![id, change.refno, change.kind])?;
        }
    }
    Ok(())
}

fn load_watermarks_in(conn: &Connection) -> rusqlite::Result<BTreeMap<u32, Watermark>> {
    let mut stmt = conn.prepare("SELECT dbnum, file_name, sesno, last_seen_fingerprint FROM relay_sync_watermark")?;
    let rows = stmt.query_map([], |row| {
        Ok(Watermark {
            dbnum: row.get(0)?,
            file_name: row.get(1)?,
            sesno: row.get(2)?,
            last_seen_fingerprint: row.get(3)?,
        })
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        let watermark = row?;
        out.insert(watermark.dbnum, watermark);
    }
    Ok(out)
}

fn set_watermark_in(
    conn: &Connection,
    dbnum: u32,
    file_name: &str,
    sesno: u32,
    fingerprint: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO relay_sync_watermark (dbnum, file_name, sesno, last_seen_fingerprint, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(dbnum) DO UPDATE SET
            file_name = excluded.file_name,
            sesno = excluded.sesno,
            last_seen_fingerprint = excluded.last_seen_fingerprint,
            updated_at = excluded.updated_at",
        params![dbnum, file_name, sesno, fingerprint, Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

const INBOX_COLUMNS: &str = "id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno, msg_timestamp, target_path,
    state, attempts, next_retry_at, last_error, last_status, created_at, updated_at, started_at, finished_at, settled_at, settle_attempts, group_id, receiver, project_code";

fn inbox_row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboxRow> {
    let state: String = row.get("state")?;
    Ok(InboxRow {
        id: row.get("id")?,
        msg_id: row.get("msg_id")?,
        location: row.get("location")?,
        file_name: row.get("file_name")?,
        dbnum: row.get::<_, Option<i64>>("dbnum")?.and_then(|v| u32::try_from(v).ok()),
        url: row.get("url")?,
        declared_hash: row.get("declared_hash")?,
        declared_sesno: row
            .get::<_, Option<i64>>("declared_sesno")?
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0),
        msg_timestamp: row.get("msg_timestamp")?,
        target_path: row.get("target_path")?,
        state: InboxState::parse(&state).unwrap_or(InboxState::Dead),
        attempts: row.get::<_, i64>("attempts")?.max(0) as u32,
        next_retry_at: row.get("next_retry_at")?,
        last_error: row.get("last_error")?,
        last_status: row.get("last_status")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        started_at: row.get("started_at")?,
        finished_at: row.get("finished_at")?,
        settled_at: row.get("settled_at")?,
        settle_attempts: row.get("settle_attempts")?,
        group_id: row.get("group_id")?,
        receiver: row.get("receiver")?,
        project_code: row.get("project_code")?,
    })
}

fn enqueue_inbox_in(conn: &Connection, item: &InboxItem, now: DateTime<Utc>) -> rusqlite::Result<EnqueueOutcome> {
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM relay_inbox WHERE msg_id = ?1 AND file_name = ?2 AND state <> 'quarantined'
               AND instance IS (SELECT instance FROM relay_membership) LIMIT 1",
            params![item.msg_id, item.file_name],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(EnqueueOutcome::Duplicate { id });
    }
    let ts = now.to_rfc3339();
    if let Some(sesno) = item.declared_sesno
        && let Some((id, state, existing_msg_id, existing_hash)) = conn
            .query_row(
                "SELECT id, state, msg_id, declared_hash FROM relay_inbox WHERE file_name = ?1 AND declared_sesno = ?2
                   AND instance IS (SELECT instance FROM relay_membership) AND state IN ('pending','running','settlement_pending') LIMIT 1",
                params![item.file_name, sesno],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?
    {
        if state == "running" || state == "settlement_pending" {
            return Ok(EnqueueOutcome::Duplicate { id });
        }
        let incoming_is_manifest = item.msg_id.starts_with(MANIFEST_MSG_PREFIX);
        let existing_is_broadcast = !existing_msg_id.starts_with(MANIFEST_MSG_PREFIX);
        let same_hash = match (&item.declared_hash, &existing_hash) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        };
        if incoming_is_manifest && existing_is_broadcast && same_hash {
            return Ok(EnqueueOutcome::Duplicate { id });
        }
        conn.execute(
            "UPDATE relay_inbox SET msg_id = ?2, location = ?3, url = ?4, declared_hash = ?5, msg_timestamp = ?6,
                 next_retry_at = CASE WHEN attempts>0 THEN next_retry_at ELSE ?7 END, last_error = NULL, updated_at = ?7 WHERE id = ?1",
            params![id, item.msg_id, item.location, item.url, item.declared_hash, item.msg_timestamp, ts],
        )?;
        return Ok(EnqueueOutcome::Refreshed { id });
    }
    let superseded = match item.declared_sesno {
        Some(sesno) => conn.execute(
            "UPDATE relay_inbox SET state = 'superseded', updated_at = ?3
             WHERE file_name = ?1 AND instance IS (SELECT instance FROM relay_membership) AND state = 'pending'
               AND declared_sesno IS NOT NULL AND declared_sesno < ?2",
            params![item.file_name, sesno, ts],
        )?,
        None => 0,
    };
    let id = uuid::Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO relay_inbox (
            id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno, msg_timestamp, target_path,
            state, attempts, next_retry_at, last_error, last_status, created_at, updated_at,instance,project_code,group_id,receiver
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 0, ?11, NULL, NULL, ?11, ?11,(SELECT instance FROM relay_membership),(SELECT project FROM relay_membership),(SELECT group_id FROM relay_membership),(SELECT member FROM relay_membership))",
        params![
            id,
            item.msg_id,
            item.location,
            item.file_name,
            item.dbnum,
            item.url,
            item.declared_hash,
            item.declared_sesno,
            item.msg_timestamp,
            item.target_path,
            ts,
        ],
    )?;
    Ok(EnqueueOutcome::Queued { id, superseded })
}

fn claim_next_inbox_in(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<Option<InboxRow>> {
    let ts = now.to_rfc3339();
    let candidate = conn
        .query_row(
            &format!(
                "SELECT {INBOX_COLUMNS} FROM relay_inbox
                 WHERE instance IS (SELECT instance FROM relay_membership) AND next_retry_at <= ?1
                 AND (state='settlement_pending' OR (state='pending' AND NOT EXISTS(SELECT 1 FROM relay_inbox j WHERE j.state='settlement_pending' AND j.file_name=relay_inbox.file_name)))
                 ORDER BY next_retry_at ASC, created_at ASC LIMIT 1"
            ),
            params![ts],
            inbox_row_from,
        )
        .optional()?;
    let Some(mut row) = candidate else {
        return Ok(None);
    };
    if row.state == InboxState::SettlementPending {
        return Ok(Some(row));
    }
    let changed = conn.execute(
        "UPDATE relay_inbox SET state='running',updated_at=?2,started_at=?2,finished_at=NULL,settled_at=NULL,execution=?3 WHERE id=?1 AND state='pending'",
        params![row.id, ts,uuid::Uuid::new_v4().to_string()],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    row.state = InboxState::Running;
    row.updated_at = ts.clone();
    row.started_at = Some(ts);
    Ok(Some(row))
}

fn complete_inbox_in(conn: &Connection, id: &str, status: &str, now: DateTime<Utc>) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE relay_inbox SET state = 'done', last_status = ?2, last_error = NULL, updated_at = ?3 WHERE id = ?1",
        params![id, status, now.to_rfc3339()],
    )?;
    Ok(())
}

fn fail_inbox_in(
    conn: &Connection,
    id: &str,
    attempts: u32,
    next_retry_at: DateTime<Utc>,
    status: &str,
    error: &str,
    dead: bool,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    let error = super::text::truncate_summary(error);
    conn.execute(
        "UPDATE relay_inbox SET state = ?2, attempts = ?3, next_retry_at = ?4, last_status = ?5,
             last_error = ?6, updated_at = ?7 WHERE id = ?1",
        params![
            id,
            if dead { "dead" } else { "pending" },
            attempts,
            next_retry_at.to_rfc3339(),
            status,
            error,
            now.to_rfc3339(),
        ],
    )?;
    Ok(())
}

fn retry_inbox_in(conn: &Connection, id: &str, now: DateTime<Utc>) -> rusqlite::Result<bool> {
    let ts = now.to_rfc3339();
    let changed = conn.execute(
        "UPDATE relay_inbox SET state = CASE WHEN state='settlement_pending' THEN state ELSE 'pending' END, attempts = CASE WHEN state='settlement_pending' THEN attempts ELSE 0 END, next_retry_at = ?2, updated_at = ?2
         WHERE id = ?1 AND instance IS (SELECT instance FROM relay_membership) AND state IN ('dead','pending','settlement_pending')",
        params![id, ts],
    )?;
    Ok(changed > 0)
}

fn recover_running_inbox_in(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    let ts = now.to_rfc3339();
    conn.execute(
        "UPDATE relay_inbox SET state = 'pending', next_retry_at = ?1, updated_at = ?1 WHERE state = 'running' AND instance IS (SELECT instance FROM relay_membership)",
        params![ts],
    )
}

fn prune_inbox_in(conn: &Connection, keep_days: i64, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    let cutoff = (now - chrono::Duration::days(keep_days.max(1))).to_rfc3339();
    conn.execute(
        "DELETE FROM relay_inbox WHERE state IN ('done', 'superseded') AND updated_at < ?1",
        params![cutoff],
    )
}

fn counts_inbox_in(conn: &Connection) -> rusqlite::Result<InboxCounts> {
    let mut stmt = conn.prepare(
        "SELECT state, SUM(CASE WHEN attempts > 0 THEN 1 ELSE 0 END), COUNT(*) FROM relay_inbox GROUP BY state",
    )?;
    let mut counts = InboxCounts::default();
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as usize, row.get::<_, i64>(2)?.max(0) as usize))
    })?;
    for row in rows {
        let (state, retried, total) = row?;
        match state.as_str() {
            "pending" => {
                counts.pending = total;
                counts.retrying = retried;
            }
            "running" => counts.running = total,
            "dead" => counts.dead = total,
            "quarantined" => counts.quarantined = total,
            "settlement_pending" => counts.settlement_pending = total,
            "done" => counts.done = total,
            _ => {}
        }
    }
    Ok(counts)
}

fn list_inbox_in(conn: &Connection, state: Option<InboxState>, limit: usize) -> rusqlite::Result<Vec<InboxRow>> {
    let limit = limit.clamp(1, 500) as i64;
    let mut out = Vec::new();
    match state {
        Some(state) => {
            let mut stmt = conn.prepare(&format!(
                "SELECT {INBOX_COLUMNS} FROM relay_inbox WHERE state = ?1 ORDER BY updated_at DESC LIMIT ?2"
            ))?;
            for row in stmt.query_map(params![state.as_str(), limit], inbox_row_from)? {
                out.push(row?);
            }
        }
        None => {
            let mut stmt = conn.prepare(&format!(
                "SELECT {INBOX_COLUMNS} FROM relay_inbox ORDER BY updated_at DESC LIMIT ?1"
            ))?;
            for row in stmt.query_map(params![limit], inbox_row_from)? {
                out.push(row?);
            }
        }
    }
    Ok(out)
}

fn query_published(conn: &Connection, archives: &Path, recent: u32) -> rusqlite::Result<Vec<PublishedEntry>> {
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
    let mut size_cache: HashMap<String, Option<u64>> = HashMap::new();
    Ok(rows
        .into_iter()
        .map(|(file_name, sesno_from, sesno_to, inserted, deleted, modified, status, at)| {
            let sesno_to = opt_u32(sesno_to);
            let cba_name = super::outbound::cba_file_name(&file_name, sesno_to);
            let cba_bytes = *size_cache
                .entry(cba_name.clone())
                .or_insert_with(|| std::fs::metadata(archives.join(&cba_name)).ok().map(|m| m.len()));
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
        })
        .collect())
}

fn query_landed(conn: &Connection, recent: u32) -> rusqlite::Result<Vec<LandedEntry>> {
    let mut stmt = conn.prepare(
        "SELECT id, location, file_name, dbnum, declared_sesno, created_at, COALESCE(finished_at,updated_at), \
         state, attempts, last_error, last_status, next_retry_at \
         FROM relay_inbox \
         WHERE instance IS (SELECT instance FROM relay_membership) AND (state IN ('done','dead','settlement_pending') OR (state = 'pending' AND attempts > 0)) \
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
    for (id, from, file_name, dbnum, sesno, received_at, finished_at, state, attempts, last_error, last_status, next_retry_at) in rows {
        let Some(outcome) = landing_outcome(&state, attempts, last_status.as_deref()) else {
            continue;
        };
        items.push(LandedEntry {
            dbnum: opt_u32(dbnum).or_else(|| dbnum_from_file_name(&file_name)),
            sesno: opt_u32(sesno),
            error: last_error.as_deref().map(redact_url_queries),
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
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM relay_inbox WHERE state = 'pending'", [], |row| row.get(0))?;
    Ok(count.max(0) as u64)
}

fn landing_outcome(state: &str, attempts: i64, last_status: Option<&str>) -> Option<&'static str> {
    match state {
        "done" if last_status == Some("skipped") => Some("skipped"),
        "done" => Some("landed"),
        "dead" => Some("dead"),
        "settlement_pending" => Some("settlement_pending"),
        "pending" if attempts > 0 => Some("retrying"),
        _ => None,
    }
}

fn opt_u32(value: Option<i64>) -> Option<u32> { value.and_then(|value| u32::try_from(value).ok()) }

fn query_all_db_files(conn: &Connection) -> rusqlite::Result<Vec<DbFileRecord>> {
    let mut stmt = conn.prepare(
        "SELECT dbnum, db_type, file_name, file_path, project, latest_sesno, fingerprint FROM db_file_index",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(DbFileRecord {
            dbnum: row.get(0)?,
            db_type: row.get(1)?,
            file_name: row.get(2)?,
            file_path: row.get(3)?,
            project: row.get(4)?,
            latest_sesno: row.get(5)?,
            fingerprint: row.get(6)?,
        })
    })?;
    rows.collect()
}

fn file_by_dbnum_in(conn: &Connection, dbnum: u32) -> rusqlite::Result<Option<DbFileRecord>> {
    conn.query_row(
        "SELECT dbnum, db_type, file_name, file_path, project, latest_sesno, fingerprint
         FROM db_file_index WHERE dbnum = ?1",
        params![dbnum],
        |row| {
            Ok(DbFileRecord {
                dbnum: row.get(0)?,
                db_type: row.get(1)?,
                file_name: row.get(2)?,
                file_path: row.get(3)?,
                project: row.get(4)?,
                latest_sesno: row.get(5)?,
                fingerprint: row.get(6)?,
            })
        },
    )
    .optional()
}

fn upsert_db_file_in(conn: &Connection, rec: &DbFileRecord) -> rusqlite::Result<()> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO db_file_index
            (dbnum, db_type, file_name, file_path, project, latest_sesno, fingerprint, scanned_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(dbnum) DO UPDATE SET
            db_type=excluded.db_type,
            file_name=excluded.file_name,
            file_path=excluded.file_path,
            project=excluded.project,
            latest_sesno=excluded.latest_sesno,
            fingerprint=excluded.fingerprint,
            scanned_at=excluded.scanned_at",
        params![
            rec.dbnum,
            rec.db_type,
            rec.file_name,
            rec.file_path,
            rec.project,
            rec.latest_sesno,
            rec.fingerprint,
            now
        ],
    )?;
    Ok(())
}

fn replace_ref0_owners_in(conn: &Connection, dbnum: u32, file_name: &str, ref0s: &[u32]) -> rusqlite::Result<()> {
    let mut unique = ref0s.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM ref0_owner WHERE dbnum = ?1", params![dbnum])?;
    {
        let mut stmt = tx.prepare("INSERT INTO ref0_owner (dbnum, ref0, file_name) VALUES (?1, ?2, ?3)")?;
        for &ref0 in &unique {
            stmt.execute(params![dbnum, ref0, file_name])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn db_file_count_in(conn: &Connection) -> rusqlite::Result<usize> {
    conn.query_row("SELECT COUNT(*) FROM db_file_index", [], |row| row.get::<_, i64>(0))
        .map(|n| n as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_filters_and_cursor_replay_are_stable_and_do_not_log_payloads() {
        use crate::EventQuery;
        let store = RelayStore::in_memory().unwrap();
        let mut row = LedgerRow::new("opaque", Direction::Outbound, "Alpha", "ams8000_0001", VerifyStatus::Ok);
        row.verify_detail = Some("never-disclose".into());
        store.record_ledger_blocking(&[row.clone(), row.clone()]).unwrap();
        row.verify_status = VerifyStatus::PublishFailed;
        store.record_ledger_blocking(&[row]).unwrap();
        let query = || EventQuery { dbnum: Some(8000), peer: Some("alpha".into()), kind: Some("published,publish_failed".into()), ..Default::default() };
        let page = store.events_ro(query(), 2).unwrap();
        assert_eq!(page.oldest_id, Some(1));
        assert_eq!(page.events.iter().map(|e| e.id).collect::<Vec<_>>(), vec![3,2]);
        assert!(!serde_json::to_string(&page).unwrap().contains("never-disclose"));
        let older = store.events_ro(EventQuery { before: Some(2), ..query() }, 2).unwrap();
        assert_eq!(older.events[0].id, 1);
        let newer = store.events_ro(EventQuery { after: Some(1), ..query() }, 2).unwrap();
        assert_eq!(newer.events.iter().map(|e| e.id).collect::<Vec<_>>(), vec![2,3]);
        assert!(store.events_ro(EventQuery { peer: Some("b".into()), ..query() }, 2).unwrap().events.is_empty());
    }

    #[test]
    fn schema_and_rows_round_trip_in_memory() {
        let store = RelayStore::in_memory().unwrap();
        let mut row = LedgerRow::new("m1", Direction::Outbound, "local-a", "ams8000_0001", VerifyStatus::Ok);
        row.file_hash = Some("ab".repeat(64));
        row.sesno_from = Some(10);
        row.sesno_to = Some(12);
        row.sesno_seen = Some(12);
        row.diff = Some(DiffTally { inserted: 1, deleted: 2, modified: 3 });
        row.diff_status = Some(DiffStatus::Ok);
        row.msg_timestamp = Some("2026-09-15T00:00:00+00:00".to_string());
        row.changes = (0..(MAX_CHANGES_PER_ROW + 5))
            .map(|i| ChangeEntry { refno: format!("8000/{i}"), kind: "modified" })
            .collect();
        let mut skipped = LedgerRow::new("m1", Direction::Inbound, "local-b", "ams8000_0001", VerifyStatus::Skipped);
        skipped.verify_detail = Some("file_sesnos 缺失（旧发送端）".to_string());
        store.record_ledger_blocking(&[row, skipped]).unwrap();
        store.test_with_rw(|conn| {
            let (count, truncated): (i64, String) = conn.query_row(
                "SELECT (SELECT COUNT(*) FROM e3d_sync_changes), verify_detail FROM e3d_sync_ledger WHERE direction='outbound'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(count as usize, MAX_CHANGES_PER_ROW);
            assert_eq!(truncated, format!("changes_truncated:{}", MAX_CHANGES_PER_ROW + 5));
            Ok(())
        }).unwrap();
    }

    #[test]
    fn lower_manifest_quarantines_higher_retry_without_lowering_the_watermark() {
        let store = RelayStore::in_memory().unwrap();
        let cfg = crate::RelayConfig::for_test("group", "here");
        store.bind_member(&cfg, "first").unwrap();
        let now = Utc::now();
        let row = InboxItem {
            msg_id: "pending".into(),
            location: "peer".into(),
            file_name: "sample".into(),
            dbnum: Some(8000),
            url: String::new(),
            declared_hash: None,
            declared_sesno: Some(21),
            msg_timestamp: Some(now.to_rfc3339()),
            target_path: None,
        };
        store.enqueue_scoped(&[row], now, "first").unwrap();
        store.upsert_watermark_blocking(8000, "sample".into(), 16).unwrap();
        let data = serde_json::json!({"version":1,"group_id":"group","location":"peer","project_code":"SCB","location_dbs":[8000],"file_server_host":"","generated_at":(now+chrono::Duration::seconds(1)).to_rfc3339(),"owned":[{"dbnum":8000,"file_name":"sample","sesno":16,"project":"SCB","rel_path":"sample","hash":"x","url":"","size":1,"bytes":1}],"held":[]});
        let manifest = serde_json::from_value(data).unwrap();
        store.reconcile_sessions("first", &manifest, now).unwrap();
        assert_eq!(store.inbox_counts_ro().unwrap().quarantined, 1);
        assert!(store.claim_next_inbox(now).unwrap().is_none());
        assert_eq!(store.get_watermark(8000).unwrap().unwrap().sesno, 16);
    }

    #[test]
    fn membership_migration_is_idempotent_and_old_jobs_cannot_be_retried() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA_SQL).unwrap();
        db.execute_batch("INSERT INTO relay_inbox(id,msg_id,location,file_name,url,state,next_retry_at,created_at,updated_at) VALUES('old','m','A','sample','','running','0','0','0'),('done','n','A','sample','','done','0','0','0')").unwrap();
        ensure_schema_on(&db).unwrap();
        ensure_schema_on(&db).unwrap();
        assert_eq!(counts_inbox_in(&db).unwrap().quarantined, 1);
        assert_eq!(counts_inbox_in(&db).unwrap().done, 1);
        assert!(!retry_inbox_in(&db, "old", Utc::now()).unwrap());
        assert!(claim_next_inbox_in(&db, Utc::now()).unwrap().is_none());
    }

    #[test]
    fn relay_watermark_helpers_and_single_db_lookup() {
        let store = RelayStore::in_memory().unwrap();
        assert!(store.load_watermarks().unwrap().is_empty());
        assert_eq!(store.get_watermark(7001).unwrap(), None);
        store.set_watermark(7001, "acp7001_0001", 260, Some("1:100")).unwrap();
        store.set_watermark(8000, "ams8000_0001", 12, None).unwrap();
        let wm = store.get_watermark(7001).unwrap().unwrap();
        assert_eq!(wm.sesno, 260);
        assert_eq!(wm.last_seen_fingerprint.as_deref(), Some("1:100"));
        store.touch_watermark_fingerprint(7001, "2:200").unwrap();
        assert_eq!(store.get_watermark(7001).unwrap().unwrap().last_seen_fingerprint.as_deref(), Some("2:200"));
        store.upsert_watermark_blocking(7001, "acp7001_0001", 270).unwrap();
        let wm = store.get_watermark(7001).unwrap().unwrap();
        assert_eq!((wm.sesno, wm.last_seen_fingerprint), (270, None));
    }

    #[test]
    fn readonly_never_creates_file_and_rw_recreates_after_delete() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = dir.path().join("relay.sqlite");
        let store = RelayStore::new(&sqlite);
        assert!(store.load_watermarks_ro().unwrap().is_empty());
        assert!(store.list_peers_ro().unwrap().is_empty());
        assert!(!sqlite.exists());

        store.ensure_schema_blocking().unwrap();
        assert!(sqlite.exists());
        store.test_with_rw(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
            let sync_mode: i64 = conn.query_row("PRAGMA synchronous", [], |r| r.get(0))?;
            assert_eq!(mode.to_ascii_lowercase(), "wal");
            assert_eq!(sync_mode, 1);
            Ok(())
        }).unwrap();

        std::fs::remove_file(&sqlite).unwrap();
        store.set_watermark(6000, "scb6000_0001", 1, None).unwrap();
        assert_eq!(store.get_watermark(6000).unwrap().unwrap().sesno, 1);

        std::fs::remove_file(&sqlite).unwrap();
        {
            let partial = Connection::open(&sqlite).unwrap();
            partial.execute_batch("CREATE TABLE db_file_index (id INTEGER);").unwrap();
        }
        assert!(store.load_watermarks().unwrap().is_empty());
    }
}
