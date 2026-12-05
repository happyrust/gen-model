//! 收件箱（relay-hardening P0-1，2026-11-06）：订阅端「收到 → 落盘」之间的持久队列 + 重试 worker。
//!
//! 此前订阅循环在 MQTT 事件循环里直接 clone：clone 失败只记一行 `clone_failed` 就 `return Err`，
//! rumqttc 已经 ack、订阅端又是 clean session，broker 不会重发——对端文件服务抖一下、文件被 E3D
//! 占着、下载撕裂，这一版就永久错过，直到源库下次产生新会话。现在：
//!
//! - 订阅循环收到 `Sync/E3d` 只做解析 → 回声过滤 → 逐文件写 `relay_inbox`（`pending`），立即返回继续
//!   poll（所以 keepalive 才能从 500 s 缩到 30 s，见 `mqtt_msg`）。
//! - [`run_worker`]（激活时随中继一起 spawn，停止时 abort）每 [`POLL_INTERVAL`] 取一行到点的 `pending`
//!   → [`super::file_sync::land_inbox_item`]（clone 到 `.incoming` → 校验 → 备份 → rename）；失败按
//!   指数退避重排（[`backoff_secs`]），超过调用方传入的 `max_attempts`（配置 `inbox_max_attempts`，缺省 12 次 ≈ 28 min）标 `dead`。
//! - 同一文件已有更低 sesno 的 `pending` 行时标 `superseded`（新版本覆盖旧版本，不白下一遍）；
//!   同一 `msg_id + file_name` 重复投递（retained 消息重连再收一遍）直接去重。
//! - 台账只在「首次失败」「转 dead」「最终成功 / 跳过」各落一行，中间重试只更新本表的 `last_error`，
//!   `/ledger` 不会被 30 s 一行刷屏；`/api/remote-sync/inbox` 能看到每一行的实时状态。
//! - 进程重启时（`relay::start`）把上次没跑完的 `running` 行拨回 `pending`。
//!
//! 与台账同库（`relay.sqlite`，见 [`super::ledger::resolve_db_path`]），DDL 在 [`super::ledger::SCHEMA_SQL`]。下载地址原样入库，query 里的令牌留着；GET 时由 HTTP 层去掉。

use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use super::context::SharedContext;
use super::ledger;

/// worker 空闲时的轮询间隔。
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// 退避基数与上限（秒）：2 → 4 → 8 … → 300。
pub const BACKOFF_BASE_SECS: u64 = 2;
pub const BACKOFF_MAX_SECS: u64 = 300;
/// 清单对账入队行的 `msg_id` 前缀（`manifest:<location>:<generated_at>`，见 `manifest::plan_reconcile`）。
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

/// 入队输入：一条消息里的一个文件。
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
    /// 文件还不在本站索引里时的落盘路径（对账清单首次全量）；None = 落盘时查索引。
    pub target_path: Option<String>,
}

/// `relay_inbox` 的一行（接口 / worker 共用）。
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

/// 入队结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// 新建了一行；`superseded` 是因此被标成 superseded 的旧 pending 行数。
    Queued { id: String, superseded: usize },
    /// 同一 `msg_id + file_name` 已经在表里（任何状态），或同一 `file_name + sesno` 正在 running。
    Duplicate { id: String },
    /// 同一 `file_name + sesno` 已有 pending 行：用新消息的 url / hash / msg_id 刷新它并立刻可取
    /// （源站换了下载地址重发同一版本，旧地址再试也没用）。
    Refreshed { id: String },
}

/// `runtime/status.inbox` 透出的计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InboxCounts {
    /// 待处理（含首次尚未尝试与等待重试的）。
    pub pending: usize,
    /// 正在处理。
    pub running: usize,
    /// pending 里 `attempts > 0` 的那部分（已经失败过、在等下一次）。
    pub retrying: usize,
    pub dead: usize,
    pub done: usize,
}

fn fmt_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339()
}

/// 第 `attempts` 次失败之后等多久（秒）：`min(2^attempts × 2, 300)`。
pub fn backoff_secs(attempts: u32) -> u64 {
    let pow = 1u64 << attempts.min(20);
    pow.saturating_mul(BACKOFF_BASE_SECS).min(BACKOFF_MAX_SECS)
}

// ---------------------------------------------------------------------------
// 同步版本（`_in` 接连接，便于单测用内存库）
// ---------------------------------------------------------------------------

pub fn enqueue_in(
    conn: &Connection,
    item: &InboxItem,
    now: DateTime<Utc>,
) -> rusqlite::Result<EnqueueOutcome> {
    // 同一条消息的同一个文件只收一次（retained 消息重连再收一遍、manifest 重复到达）。
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM relay_inbox WHERE msg_id = ?1 AND file_name = ?2 LIMIT 1",
            params![item.msg_id, item.file_name],
            |row| row.get::<_, String>(0),
        )
        .optional()?
    {
        return Ok(EnqueueOutcome::Duplicate { id });
    }
    let ts = fmt_ts(now);
    // 同一文件、同一 sesno 已在排队 / 处理中：running 的不动；pending 的用新地址刷新（旧地址可能已失效）。
    // 例外（relay-sim 2026-11-07）：排队的是 `Sync/E3d` 广播行、后到的是清单对账行且同 hash → 不刷新，
    // 保留广播的 msg_id——两端台账要靠同一个 msg_id 配对，清单只是补课，不该抢走正常路径的身份。
    if let Some(sesno) = item.declared_sesno
        && let Some((id, state, existing_msg_id, existing_hash)) = conn
            .query_row(
                "SELECT id, state, msg_id, declared_hash FROM relay_inbox WHERE file_name = ?1 AND declared_sesno = ?2
                   AND state IN ('pending', 'running') LIMIT 1",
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
        if state == "running" {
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
        // `url` 含 query 令牌，原样写下。剥 query 是 GET 的事。
        conn.execute(
            "UPDATE relay_inbox SET msg_id = ?2, location = ?3, url = ?4, declared_hash = ?5, msg_timestamp = ?6,
                 next_retry_at = ?7, last_error = NULL, updated_at = ?7 WHERE id = ?1",
            params![
                id,
                item.msg_id,
                item.location,
                item.url,
                item.declared_hash,
                item.msg_timestamp,
                ts,
            ],
        )?;
        return Ok(EnqueueOutcome::Refreshed { id });
    }
    // 更老的 pending 行让位（running 的让它跑完，新版本随后再落一次）。
    let superseded = match item.declared_sesno {
        Some(sesno) => conn.execute(
            "UPDATE relay_inbox SET state = 'superseded', updated_at = ?3
             WHERE file_name = ?1 AND state = 'pending'
               AND declared_sesno IS NOT NULL AND declared_sesno < ?2",
            params![item.file_name, sesno, ts],
        )?,
        None => 0,
    };
    let id = uuid::Uuid::new_v4().to_string();
    // `url` 含 query 令牌，原样写下。剥 query 是 GET 的事。
    conn.execute(
        "INSERT INTO relay_inbox (
            id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno, msg_timestamp, target_path,
            state, attempts, next_retry_at, last_error, last_status, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 0, ?11, NULL, NULL, ?11, ?11)",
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

fn row_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<InboxRow> {
    let state: String = row.get("state")?;
    Ok(InboxRow {
        id: row.get("id")?,
        msg_id: row.get("msg_id")?,
        location: row.get("location")?,
        file_name: row.get("file_name")?,
        dbnum: row
            .get::<_, Option<i64>>("dbnum")?
            .and_then(|v| u32::try_from(v).ok()),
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
    })
}

const SELECT_COLUMNS: &str = "id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno, msg_timestamp, target_path,
    state, attempts, next_retry_at, last_error, last_status, created_at, updated_at";

/// 取一行到点的 pending（最早到点的优先）并标成 running。没有就 None。
pub fn claim_next_in(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<Option<InboxRow>> {
    let ts = fmt_ts(now);
    let candidate = conn
        .query_row(
            &format!(
                "SELECT {SELECT_COLUMNS} FROM relay_inbox
                 WHERE state = 'pending' AND next_retry_at <= ?1
                 ORDER BY next_retry_at ASC, created_at ASC LIMIT 1"
            ),
            params![ts],
            row_from,
        )
        .optional()?;
    let Some(mut row) = candidate else {
        return Ok(None);
    };
    let changed = conn.execute(
        "UPDATE relay_inbox SET state = 'running', updated_at = ?2 WHERE id = ?1 AND state = 'pending'",
        params![row.id, ts],
    )?;
    if changed == 0 {
        return Ok(None); // 被别人抢走了（理论上只有一个 worker，兜底）
    }
    row.state = InboxState::Running;
    row.updated_at = ts;
    Ok(Some(row))
}

/// 处理完成：`done` + 最终 verify_status。
pub fn complete_in(
    conn: &Connection,
    id: &str,
    status: &str,
    now: DateTime<Utc>,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE relay_inbox SET state = 'done', last_status = ?2, last_error = NULL, updated_at = ?3 WHERE id = ?1",
        params![id, status, fmt_ts(now)],
    )?;
    Ok(())
}

/// 一次失败：`attempts` 已 +1 的值由调用方给；`dead = true` 时不再重试。
pub fn fail_in(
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
            fmt_ts(next_retry_at),
            status,
            error,
            fmt_ts(now),
        ],
    )?;
    Ok(())
}

/// 人工 / manifest 重试：`dead` 或 `pending` 行立刻可取（attempts 归零）。返回是否改了行。
pub fn retry_in(conn: &Connection, id: &str, now: DateTime<Utc>) -> rusqlite::Result<bool> {
    let ts = fmt_ts(now);
    let changed = conn.execute(
        "UPDATE relay_inbox SET state = 'pending', attempts = 0, next_retry_at = ?2, updated_at = ?2
         WHERE id = ?1 AND state IN ('dead', 'pending')",
        params![id, ts],
    )?;
    Ok(changed > 0)
}

/// 进程重启 / 重新激活：上次没跑完的 running 拨回 pending。
pub fn recover_running_in(conn: &Connection, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    let ts = fmt_ts(now);
    conn.execute(
        "UPDATE relay_inbox SET state = 'pending', next_retry_at = ?1, updated_at = ?1 WHERE state = 'running'",
        params![ts],
    )
}

pub fn counts_in(conn: &Connection) -> rusqlite::Result<InboxCounts> {
    let mut stmt = conn.prepare(
        "SELECT state, SUM(CASE WHEN attempts > 0 THEN 1 ELSE 0 END), COUNT(*) FROM relay_inbox GROUP BY state",
    )?;
    let mut counts = InboxCounts::default();
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?.max(0) as usize,
            row.get::<_, i64>(2)?.max(0) as usize,
        ))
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
            "done" => counts.done = total,
            _ => {}
        }
    }
    Ok(counts)
}

pub fn list_in(
    conn: &Connection,
    state: Option<InboxState>,
    limit: usize,
) -> rusqlite::Result<Vec<InboxRow>> {
    let limit = limit.clamp(1, 500) as i64;
    let mut out = Vec::new();
    match state {
        Some(state) => {
            let mut stmt = conn.prepare(&format!(
                "SELECT {SELECT_COLUMNS} FROM relay_inbox WHERE state = ?1 ORDER BY updated_at DESC LIMIT ?2"
            ))?;
            for row in stmt.query_map(params![state.as_str(), limit], row_from)? {
                out.push(row?);
            }
        }
        None => {
            let mut stmt = conn.prepare(&format!(
                "SELECT {SELECT_COLUMNS} FROM relay_inbox ORDER BY updated_at DESC LIMIT ?1"
            ))?;
            for row in stmt.query_map(params![limit], row_from)? {
                out.push(row?);
            }
        }
    }
    Ok(out)
}

/// 清理：`done` / `superseded` 行只留最近 `keep_days` 天（防无界增长）。
pub fn prune_in(conn: &Connection, keep_days: i64, now: DateTime<Utc>) -> rusqlite::Result<usize> {
    let cutoff = fmt_ts(now - chrono::Duration::days(keep_days.max(1)));
    conn.execute(
        "DELETE FROM relay_inbox WHERE state IN ('done', 'superseded') AND updated_at < ?1",
        params![cutoff],
    )
}

// ---------------------------------------------------------------------------
// 异步包装（都走 spawn_blocking；失败只 warn）
// ---------------------------------------------------------------------------

pub async fn enqueue_at(sqlite_path: std::path::PathBuf, items: Vec<InboxItem>) -> Vec<EnqueueOutcome> {
    if items.is_empty() {
        return Vec::new();
    }
    let result = tokio::task::spawn_blocking(move || -> rusqlite::Result<Vec<EnqueueOutcome>> {
        let mut conn = ledger::open_shared_at(&sqlite_path)?;
        let tx = conn.transaction()?;
        let now = Utc::now();
        let mut out = Vec::with_capacity(items.len());
        for item in &items {
            out.push(enqueue_in(&tx, item, now)?);
        }
        tx.commit()?;
        Ok(out)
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
    match tokio::task::spawn_blocking(move || -> rusqlite::Result<InboxCounts> {
        let Some(conn) = ledger::open_ro_if_exists(&sqlite_path) else {
            return Ok(InboxCounts::default());
        };
        if !ledger::table_exists(&conn, "relay_inbox") {
            return Ok(InboxCounts::default());
        }
        counts_in(&conn)
    })
    .await
    {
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
) -> rusqlite::Result<Vec<InboxRow>> {
    tokio::task::spawn_blocking(move || {
        let Some(conn) = ledger::open_ro_if_exists(&sqlite_path) else {
            return Ok(Vec::new());
        };
        if !ledger::table_exists(&conn, "relay_inbox") {
            return Ok(Vec::new());
        }
        list_in(&conn, state, limit)
    })
    .await
    .unwrap_or_else(|error| {
        Err(rusqlite::Error::InvalidParameterName(format!(
            "inbox list task panicked: {error}"
        )))
    })
}

pub async fn retry_at(sqlite_path: std::path::PathBuf, id: String) -> rusqlite::Result<bool> {
    tokio::task::spawn_blocking(move || {
        let conn = ledger::open_shared_at(&sqlite_path)?;
        retry_in(&conn, &id, Utc::now())
    })
    .await
    .unwrap_or_else(|error| {
        Err(rusqlite::Error::InvalidParameterName(format!(
            "inbox retry task panicked: {error}"
        )))
    })
}

/// 清掉 7 天前的 done / superseded 行，启动时顺手跑一次。
pub async fn housekeeping_at(sqlite_path: std::path::PathBuf) {
    let _ = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
        let conn = ledger::open_shared_at(&sqlite_path)?;
        let recovered = recover_running_in(&conn, Utc::now())?;
        if recovered > 0 {
            log::info!("[relay-inbox] 把上次没跑完的 {recovered} 行拨回 pending");
        }
        let pruned = prune_in(&conn, 7, Utc::now())?;
        if pruned > 0 {
            log::info!("[relay-inbox] 清理 {pruned} 行 7 天前的 done / superseded");
        }
        Ok(())
    })
    .await;
}

// ---------------------------------------------------------------------------
// worker
// ---------------------------------------------------------------------------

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

/// 收件箱 worker：常驻，直到 `stop_rx` 收到停止信号。`max_attempts` 取配置的 `inbox_max_attempts`。
pub async fn run_worker(
    shared: SharedContext,
    max_attempts: u32,
    backup_keep: usize,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let max_attempts = max_attempts.max(1);
    log::info!(
        "[relay-inbox] worker 启动：轮询 {POLL_INTERVAL:?}，最多重试 {max_attempts} 次，保留 {backup_keep} 个备份"
    );
    // 落盘过东西之后、队列空下来时重发一次本站清单（`held` 水位变了）——源站据此立刻看到对端滞后归零，
    // 相当于回执；按「队列空」而不是「每个文件」触发，一批文件只发一次。
    let mut landed_since_idle = false;
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let sqlite = shared.current().paths.sqlite.clone();
        let claimed = tokio::task::spawn_blocking(move || -> rusqlite::Result<Option<InboxRow>> {
            let conn = ledger::open_shared_at(&sqlite)?;
            claim_next_in(&conn, Utc::now())
        })
        .await;
        let row = match claimed {
            Ok(Ok(Some(row))) => row,
            Ok(Ok(None)) => {
                if landed_since_idle {
                    landed_since_idle = false;
                    super::manifest::request_push();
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
        let context = shared.current();
        let sqlite = context.paths.sqlite.clone();
        let _guard = super::activity::begin(&row);
        let outcome = super::file_sync::land_inbox_item(&context, &row, backup_keep).await;
        if matches!(outcome, super::file_sync::LandOutcome::Landed { .. }) {
            landed_since_idle = true;
        }
        settle_at(sqlite, row, outcome, max_attempts).await;
    }
}

/// 把一次落盘结果写回收件箱 + 台账（同库单事务原子提交）。
pub async fn settle_at(
    sqlite_path: std::path::PathBuf,
    row: InboxRow,
    outcome: super::file_sync::LandOutcome,
    max_attempts: u32,
) {
    use super::file_sync::LandOutcome;
    use super::ledger::{Direction, LedgerRow, VerifyStatus};

    let now = Utc::now();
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

    enum InboxUpdate {
        Complete {
            status: &'static str,
        },
        Fail {
            attempts: u32,
            next: DateTime<Utc>,
            status: &'static str,
            error: String,
            dead: bool,
        },
    }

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
                InboxUpdate::Complete {
                    status: status.as_str(),
                },
            )
        }
        LandOutcome::Skipped { reason } => {
            log::info!("[relay-inbox] {} 跳过: {reason}", row.file_name);
            (
                vec![make_row(VerifyStatus::Skipped, Some(reason), None)],
                InboxUpdate::Complete {
                    status: VerifyStatus::Skipped.as_str(),
                },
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
                rows.push(make_row(
                    status,
                    Some(format!("dead after {attempts} attempts: {error}")),
                    sesno_seen,
                ));
            } else {
                log::warn!(
                    "[relay-inbox] {} 第 {attempts} 次失败，{wait}s 后重试: {} {error}",
                    row.file_name,
                    status.as_str()
                );
                if attempts == 1 {
                    // 首次失败落一行问题行（「B 为什么没收到 X」在 /ledger 查得到），之后重试只更新收件箱
                    rows.push(make_row(status, Some(error.clone()), sesno_seen));
                }
            }
            (
                rows,
                InboxUpdate::Fail {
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
    match tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
        let mut conn = ledger::open_shared_at(&sqlite_path)?;
        let tx = conn.transaction()?;
        if !ledger_rows.is_empty() {
            ledger::insert_rows_in_tx(&tx, &ledger_rows)?;
        }
        match inbox_update {
            InboxUpdate::Complete { status } => complete_in(&tx, &row.id, status, now)?,
            InboxUpdate::Fail {
                attempts,
                next,
                status,
                error,
                dead,
            } => fail_in(&tx, &row.id, attempts, next, status, &error, dead, now)?,
        }
        tx.commit()
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::warn!("[relay-inbox] settle {id_for_log} 失败: {error}"),
        Err(error) => log::warn!("[relay-inbox] settle {id_for_log} 任务异常: {error}"),
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn test_get_last_error(sqlite_path: &std::path::Path, id: &str) -> String {
    let conn = ledger::open_shared_at(sqlite_path).unwrap();
    conn.query_row(
        "SELECT last_error FROM relay_inbox WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )
    .unwrap()
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn test_set_last_error(sqlite_path: &std::path::Path, id: &str, err: &str) {
    let conn = ledger::open_shared_at(sqlite_path).unwrap();
    conn.execute(
        "UPDATE relay_inbox SET last_error = ?1 WHERE id = ?2",
        params![err, id],
    )
    .unwrap();
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn test_insert_inbox_activity_row(
    sqlite_path: &std::path::Path,
    id: &str,
    file_name: &str,
    dbnum: Option<i64>,
    url: &str,
    sesno: Option<i64>,
    state: &str,
    attempts: i64,
    last_error: Option<&str>,
    last_status: Option<&str>,
    created_at: &str,
    updated_at: &str,
) {
    let conn = ledger::open_shared_at(sqlite_path).unwrap();
    conn.execute(
        "INSERT INTO relay_inbox (
            id, msg_id, location, file_name, dbnum, url, declared_hash, declared_sesno,
            msg_timestamp, target_path, state, attempts, next_retry_at, last_error,
            last_status, created_at, updated_at
        ) VALUES (?1, 'm', 'yi-scb', ?2, ?3, ?4, NULL, ?5, NULL, NULL, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            id,
            file_name,
            dbnum,
            url,
            sesno,
            state,
            attempts,
            "2026-11-24T09:05:00+00:00",
            last_error,
            last_status,
            created_at,
            updated_at,
        ],
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(ledger::SCHEMA_SQL).unwrap();
        conn
    }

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

    fn ts(secs: i64) -> DateTime<Utc> {
        DateTime::<Utc>::from_timestamp(1_700_000_000 + secs, 0).unwrap()
    }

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
        let conn = mem();
        let now = ts(0);
        let first = enqueue_in(&conn, &item("m1", "scb6000_0001", Some(33)), now).unwrap();
        let EnqueueOutcome::Queued {
            id: first_id,
            superseded,
        } = first
        else {
            panic!("{first:?}")
        };
        assert_eq!(superseded, 0);

        // 同一条消息再来一遍（retained 重放）→ 去重
        assert_eq!(
            enqueue_in(&conn, &item("m1", "scb6000_0001", Some(33)), now).unwrap(),
            EnqueueOutcome::Duplicate {
                id: first_id.clone()
            }
        );
        // 另一条消息、同文件同 sesno（源站换地址重发 / manifest 补发）→ 刷新 pending 行的地址，不新建
        let mut moved = item("m2", "scb6000_0001", Some(33));
        moved.url = "http://b/assets/archives/scb6000_0001.s33.cba".into();
        assert_eq!(
            enqueue_in(&conn, &moved, now).unwrap(),
            EnqueueOutcome::Refreshed {
                id: first_id.clone()
            }
        );
        let refreshed = list_in(&conn, Some(InboxState::Pending), 10).unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].url, moved.url);
        assert_eq!(refreshed[0].msg_id, "m2");
        // running 的不刷新
        claim_next_in(&conn, now).unwrap().unwrap();
        assert_eq!(
            enqueue_in(&conn, &item("m2b", "scb6000_0001", Some(33)), now).unwrap(),
            EnqueueOutcome::Duplicate {
                id: first_id.clone()
            }
        );
        fail_in(&conn, &first_id, 1, now, "clone_failed", "x", false, now).unwrap();
        // 更新的 sesno → 新行，旧 pending 标 superseded
        let newer = enqueue_in(&conn, &item("m3", "scb6000_0001", Some(34)), ts(1)).unwrap();
        let EnqueueOutcome::Queued { superseded, .. } = newer else {
            panic!("{newer:?}")
        };
        assert_eq!(superseded, 1);
        let counts = counts_in(&conn).unwrap();
        assert_eq!(counts.pending, 1);
        assert_eq!(counts.retrying, 0, "新行 attempts=0");
        let states: Vec<_> = list_in(&conn, None, 10)
            .unwrap()
            .into_iter()
            .map(|r| (r.declared_sesno, r.state))
            .collect();
        assert!(states.contains(&(Some(33), InboxState::Superseded)));
        assert!(states.contains(&(Some(34), InboxState::Pending)));
        // 不同文件互不影响；未声明 sesno 的消息不去重也不 supersede
        let EnqueueOutcome::Queued { superseded, .. } =
            enqueue_in(&conn, &item("m4", "scb6001_0001", None), now).unwrap()
        else {
            panic!()
        };
        assert_eq!(superseded, 0);
    }

    /// relay-sim S1：广播行已在排队，紧随其后的清单对账行（同 sesno 同 hash）不能抢走它的 msg_id——两端台账要配对。
    /// 反过来（清单行先到、广播后到）广播要接管身份；清单对清单照旧刷新地址；hash 不同的清单行也刷新（内容真的变了）。
    #[test]
    fn manifest_item_does_not_hijack_pending_broadcast_row() {
        let conn = mem();
        let now = ts(0);
        let EnqueueOutcome::Queued { id, .. } = enqueue_in(
            &conn,
            &item("ef3620aef6e4170a89b09f9d9b492037", "scb6003_0001", Some(5)),
            now,
        )
        .unwrap() else {
            panic!()
        };
        let mut manifest = item(
            "manifest:sim-a:2026-11-06T19:05:30Z",
            "scb6003_0001",
            Some(5),
        );
        manifest.url = "http://a/assets/archives/scb6003_0001.s5.cba?e=1&t=2".into();
        assert_eq!(
            enqueue_in(&conn, &manifest, now).unwrap(),
            EnqueueOutcome::Duplicate { id: id.clone() }
        );
        let row = &list_in(&conn, Some(InboxState::Pending), 10).unwrap()[0];
        assert_eq!(row.msg_id, "ef3620aef6e4170a89b09f9d9b492037");
        assert!(
            row.url.ends_with("scb6003_0001.cba"),
            "地址也不动：{}",
            row.url
        );

        // 清单里的 hash 不同（源站同 sesno 改写了文件）→ 刷新，按清单的来
        let mut changed = manifest.clone();
        changed.declared_hash = Some("def".into());
        assert_eq!(
            enqueue_in(&conn, &changed, now).unwrap(),
            EnqueueOutcome::Refreshed { id: id.clone() }
        );
        assert_eq!(
            list_in(&conn, Some(InboxState::Pending), 10).unwrap()[0]
                .declared_hash
                .as_deref(),
            Some("def")
        );

        // 清单行在排队、广播后到 → 广播接管身份
        let conn = mem();
        let EnqueueOutcome::Queued { id, .. } = enqueue_in(
            &conn,
            &item(
                "manifest:sim-a:2026-11-06T19:05:00Z",
                "scb6003_0001",
                Some(5),
            ),
            now,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            enqueue_in(
                &conn,
                &item("ef3620aef6e4170a89b09f9d9b492037", "scb6003_0001", Some(5)),
                now
            )
            .unwrap(),
            EnqueueOutcome::Refreshed { id }
        );
        assert_eq!(
            list_in(&conn, Some(InboxState::Pending), 10).unwrap()[0].msg_id,
            "ef3620aef6e4170a89b09f9d9b492037"
        );
        // 清单对清单：新清单刷新（令牌 / 地址更新）
        let newer_manifest = item(
            "manifest:sim-a:2026-11-06T19:06:00Z",
            "scb6003_0001",
            Some(5),
        );
        let conn = mem();
        let EnqueueOutcome::Queued { id, .. } = enqueue_in(
            &conn,
            &item(
                "manifest:sim-a:2026-11-06T19:05:00Z",
                "scb6003_0001",
                Some(5),
            ),
            now,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(
            enqueue_in(&conn, &newer_manifest, now).unwrap(),
            EnqueueOutcome::Refreshed { id }
        );
    }

    #[test]
    fn claim_fail_retry_dead_lifecycle() {
        let conn = mem();
        let EnqueueOutcome::Queued { id, .. } =
            enqueue_in(&conn, &item("m1", "f", Some(1)), ts(0)).unwrap()
        else {
            panic!()
        };
        // 未到点取不到
        assert!(claim_next_in(&conn, ts(-1)).unwrap().is_none());
        let claimed = claim_next_in(&conn, ts(0)).unwrap().expect("到点可取");
        assert_eq!(claimed.id, id);
        assert_eq!(claimed.state, InboxState::Running);
        assert!(
            claim_next_in(&conn, ts(0)).unwrap().is_none(),
            "running 的不会被再取"
        );

        // 失败一次 → pending，等退避
        fail_in(&conn, &id, 1, ts(4), "clone_failed", "boom", false, ts(0)).unwrap();
        let counts = counts_in(&conn).unwrap();
        assert_eq!((counts.pending, counts.retrying, counts.dead), (1, 1, 0));
        assert!(
            claim_next_in(&conn, ts(3)).unwrap().is_none(),
            "退避期内不取"
        );
        let again = claim_next_in(&conn, ts(4)).unwrap().expect("退避到点");
        assert_eq!(again.attempts, 1);
        assert_eq!(again.last_error.as_deref(), Some("boom"));

        // 达上限 → dead
        fail_in(
            &conn,
            &id,
            12,
            ts(10),
            "hash_mismatch",
            "still bad",
            true,
            ts(5),
        )
        .unwrap();
        let counts = counts_in(&conn).unwrap();
        assert_eq!((counts.pending, counts.dead), (0, 1));
        assert!(claim_next_in(&conn, ts(100)).unwrap().is_none());

        // 人工重试 → pending、attempts 归零、立刻可取
        assert!(retry_in(&conn, &id, ts(6)).unwrap());
        let retried = claim_next_in(&conn, ts(6)).unwrap().expect("重试后可取");
        assert_eq!(retried.attempts, 0);
        complete_in(&conn, &id, "ok", ts(7)).unwrap();
        let counts = counts_in(&conn).unwrap();
        assert_eq!((counts.pending, counts.running, counts.done), (0, 0, 1));
        assert!(!retry_in(&conn, &id, ts(8)).unwrap(), "done 的不能重试");
        assert!(!retry_in(&conn, "nope", ts(8)).unwrap());
    }

    #[test]
    fn recover_running_and_prune() {
        let conn = mem();
        let EnqueueOutcome::Queued { id, .. } =
            enqueue_in(&conn, &item("m1", "f", Some(1)), ts(0)).unwrap()
        else {
            panic!()
        };
        claim_next_in(&conn, ts(0)).unwrap().unwrap();
        assert_eq!(recover_running_in(&conn, ts(1)).unwrap(), 1);
        assert_eq!(
            claim_next_in(&conn, ts(1)).unwrap().map(|r| r.id),
            Some(id.clone())
        );
        complete_in(&conn, &id, "ok", ts(2)).unwrap();
        // 7 天内不清
        assert_eq!(prune_in(&conn, 7, ts(3)).unwrap(), 0);
        assert_eq!(prune_in(&conn, 7, ts(8 * 86_400)).unwrap(), 1);
        assert_eq!(counts_in(&conn).unwrap().done, 0);
    }

    #[test]
    fn enqueue_keeps_the_download_query() {
        let conn = mem();
        let mut queued = item("m-token", "scb6000_0001", Some(9));
        queued.url =
            "http://a/api/v1/collab/archives/scb6000_0001.s9.cba?e=1&t=secret-token".into();
        let EnqueueOutcome::Queued { id, .. } = enqueue_in(&conn, &queued, ts(0)).unwrap() else {
            panic!()
        };
        let row = &list_in(&conn, Some(InboxState::Pending), 10).unwrap()[0];
        assert_eq!(row.id, id);
        assert_eq!(row.url, queued.url);
        assert!(row.url.contains("t=secret-token"));
    }

    #[tokio::test]
    async fn settle_at_writes_inbox_and_ledger_in_single_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = dir.path().join("relay.sqlite");
        let id = {
            let conn = ledger::open_shared_at(&sqlite).unwrap();
            let EnqueueOutcome::Queued { id, .. } =
                enqueue_in(&conn, &item("m-atomic", "scb6000_0001", Some(11)), ts(0)).unwrap()
            else {
                panic!()
            };
            claim_next_in(&conn, ts(0)).unwrap().unwrap();
            id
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
                status: ledger::VerifyStatus::Ok,
                detail: Some("hash=ok".into()),
                sesno_seen: Some(11),
            },
            12,
        )
        .await;
        let conn = ledger::open_ro_if_exists(&sqlite).unwrap();
        let state: String = conn
            .query_row(
                "SELECT state FROM relay_inbox WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap();
        let ledger_cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM e3d_sync_ledger WHERE msg_id = 'm-atomic'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(state, "done");
        assert_eq!(ledger_cnt, 1);
    }
}
