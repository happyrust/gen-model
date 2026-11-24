//! 中继台账**读侧**（只读查询）——`/api/remote-sync/ledger/*` 五个端点的实现。
//!
//! 与 [`super::ledger`]（只写）并列，共用 [`super::ledger::resolve_db_path`]。原则：
//! - **只读连接**（`SQLITE_OPEN_READ_ONLY`），读侧绝不建表：库文件不存在、或三张表还没建
//!   （旧版本激活后还没收发过消息）→ 一律当空结果，`note = "ledger_not_initialized"`。
//! - 参数白名单：枚举只接受 [`super::ledger`] 定义的那几个取值；时间必须是 RFC3339
//!   （或 `YYYY-MM-DD`，按 UTC 零点），统一转成 UTC 再与 `created_at` 做字符串比较
//!   （`created_at` 由 `chrono::Utc::now().to_rfc3339()` 写入，恒为 `+00:00`）；
//!   `limit / offset` 越界夹到范围内；SQL 一律绑定参数，`LIKE` 前缀做转义。
//! - 全部同步执行，调用方（`standalone_services::RemoteSyncService`）包 `spawn_blocking`。
//!
//! 五个查询：
//! | 端点 | 函数 |
//! |---|---|
//! | `GET ledger`                      | [`LedgerDb::list_rows`]  分页 + 过滤，`created_at DESC` |
//! | `GET ledger/rows/{id}`            | [`LedgerDb::get_row`]    单行全字段 + 按种类计数 |
//! | `GET ledger/rows/{id}/changes`    | [`LedgerDb::changes`]    RefNo 级变更清单，分页 / 种类 / 前缀 |
//! | `GET ledger/summary`              | [`LedgerDb::summary`]    方向 × 校验状态计数、总量、最近问题行、水位数 |
//! | `GET ledger/watermarks`           | [`LedgerDb::watermarks`] 每 dbnum 的中继水位 |
//!
//! 设计见 `plant-collab-monitor/docs/plans/2026-09-17-relay-ledger-read-api-plan.md` §3.1。

use std::fmt;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params_from_iter};
use serde::Serialize;
use serde_json::Value;

use super::ledger;

pub const LIST_DEFAULT_LIMIT: i64 = 50;
pub const LIST_MAX_LIMIT: i64 = 500;
pub const CHANGES_DEFAULT_LIMIT: i64 = 200;
pub const CHANGES_MAX_LIMIT: i64 = 2000;
/// `summary.problems_recent` 最多几行。
pub const PROBLEMS_RECENT_LIMIT: i64 = 5;
/// 库文件不存在 / 三张表还没建时，各结果上的 `note`。
pub const NOTE_NOT_INITIALIZED: &str = "ledger_not_initialized";

/// 参数白名单（与 `ledger.rs` 的枚举 `as_str` 一一对应，单测 `whitelists_match_ledger_enums` 盯着）。
pub const DIRECTIONS: &[&str] = &["outbound", "inbound"];
pub const VERIFY_STATUSES: &[&str] = &[
    "ok",
    "hash_mismatch",
    "open_failed",
    "sesno_mismatch",
    "sesno_disagree",
    "clone_failed",
    "skipped",
    "publish_failed",
    "rejected",
];
pub const DIFF_STATUSES: &[&str] = &["ok", "empty", "unavailable", "skipped"];
pub const CHANGE_KINDS: &[&str] = &["inserted", "deleted", "modified", "relocated"];
/// 「没问题」的校验状态；不在这里的就是 `summary.problems_*` 要数的行（前端 tag 颜色同一口径）。
pub const BENIGN_VERIFY_STATUSES: &[&str] = &["ok", "skipped"];

const LEDGER_TABLES: [&str; 3] = ["e3d_sync_ledger", "e3d_sync_changes", "relay_sync_watermark"];

/// 台账列表 / 详情共用的列清单（别名 `l`）。`changes_count` 是相关子查询，
/// 走 `e3d_sync_changes` 的 `(ledger_id, refno)` 主键索引，一页最多 500 行可接受。
const ROW_COLUMNS: &str = "l.id, l.msg_id, l.direction, l.location, l.file_name, l.file_hash, \
    l.sesno_from, l.sesno_to, l.sesno_seen, l.diff_inserted, l.diff_deleted, l.diff_modified, \
    l.diff_status, l.verify_status, l.verify_detail, l.msg_timestamp, l.created_at, \
    (SELECT COUNT(*) FROM e3d_sync_changes c WHERE c.ledger_id = l.id) AS changes_count";

// ---------------------------------------------------------------------------
// 错误
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum QueryError {
    /// 参数不合法：枚举不在白名单、时间 / 整数解析不了。
    InvalidParam(String),
    /// `rows/{id}` 指的那一行不存在。
    NotFound(String),
    Sqlite(rusqlite::Error),
}

impl QueryError {
    /// 响应里的 `status` 字段，前端据此分流；**不会**是 `not_implemented`（那是「后端没这 API」）。
    pub fn status(&self) -> &'static str {
        match self {
            QueryError::InvalidParam(_) => "invalid_param",
            QueryError::NotFound(_) => "not_found",
            QueryError::Sqlite(_) => "query_failed",
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::InvalidParam(message) | QueryError::NotFound(message) => f.write_str(message),
            QueryError::Sqlite(error) => write!(f, "台账查询失败: {error}"),
        }
    }
}

impl std::error::Error for QueryError {}

impl From<rusqlite::Error> for QueryError {
    fn from(error: rusqlite::Error) -> Self {
        QueryError::Sqlite(error)
    }
}

// ---------------------------------------------------------------------------
// 参数
// ---------------------------------------------------------------------------

/// `GET ledger` 的过滤 / 分页参数（全部可选；从 query string 或 body 解析）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListParams {
    pub direction: Option<String>,
    /// 多选：`verify_status=ok,skipped` 或 JSON 数组；空 = 不限。
    pub verify_status: Vec<String>,
    pub diff_status: Option<String>,
    /// 文件名**前缀**（`LIKE prefix%`，SQLite 默认对 ASCII 不区分大小写）。
    pub file_name: Option<String>,
    pub location: Option<String>,
    pub msg_id: Option<String>,
    /// 已归一成 UTC RFC3339；`created_at >= since`。
    pub since: Option<String>,
    /// 已归一成 UTC RFC3339；`created_at <= until`。
    pub until: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

impl Default for ListParams {
    fn default() -> Self {
        Self {
            direction: None,
            verify_status: Vec::new(),
            diff_status: None,
            file_name: None,
            location: None,
            msg_id: None,
            since: None,
            until: None,
            limit: LIST_DEFAULT_LIMIT,
            offset: 0,
        }
    }
}

impl ListParams {
    pub fn from_payload(payload: &Value) -> Result<Self, QueryError> {
        Ok(Self {
            direction: param_enum(payload, "direction", DIRECTIONS)?,
            verify_status: param_enum_list(payload, "verify_status", VERIFY_STATUSES)?,
            diff_status: param_enum(payload, "diff_status", DIFF_STATUSES)?,
            file_name: param_text(payload, "file_name"),
            location: param_text(payload, "location"),
            msg_id: param_text(payload, "msg_id"),
            since: param_time(payload, "since")?,
            until: param_time(payload, "until")?,
            limit: param_limit(payload, LIST_DEFAULT_LIMIT, LIST_MAX_LIMIT)?,
            offset: param_offset(payload)?,
        })
    }
}

/// `GET ledger/rows/{id}/changes` 的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangesParams {
    pub kind: Option<String>,
    /// RefNo 前缀，如 `6000/`。
    pub refno: Option<String>,
    pub limit: i64,
    pub offset: i64,
}

impl Default for ChangesParams {
    fn default() -> Self {
        Self {
            kind: None,
            refno: None,
            limit: CHANGES_DEFAULT_LIMIT,
            offset: 0,
        }
    }
}

impl ChangesParams {
    pub fn from_payload(payload: &Value) -> Result<Self, QueryError> {
        Ok(Self {
            kind: param_enum(payload, "kind", CHANGE_KINDS)?,
            refno: param_text(payload, "refno"),
            limit: param_limit(payload, CHANGES_DEFAULT_LIMIT, CHANGES_MAX_LIMIT)?,
            offset: param_offset(payload)?,
        })
    }
}

/// `GET ledger/summary` 的参数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryParams {
    /// 已归一成 UTC RFC3339；只圈 `by_direction_status / rows_total / changes_total / problems_*`，
    /// `last_*_at` 与 `watermarks_total` 是「当前状态」，不受它限制。
    pub since: Option<String>,
}

impl SummaryParams {
    pub fn from_payload(payload: &Value) -> Result<Self, QueryError> {
        Ok(Self {
            since: param_time(payload, "since")?,
        })
    }
}

// ---------------------------------------------------------------------------
// 结果
// ---------------------------------------------------------------------------

/// `e3d_sync_ledger` 的一行（全部列）+ `changes_count`。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LedgerRowView {
    pub id: String,
    pub msg_id: String,
    pub direction: String,
    pub location: String,
    pub file_name: String,
    pub file_hash: Option<String>,
    pub sesno_from: Option<i64>,
    pub sesno_to: Option<i64>,
    pub sesno_seen: Option<i64>,
    pub diff_inserted: Option<i64>,
    pub diff_deleted: Option<i64>,
    pub diff_modified: Option<i64>,
    pub diff_status: Option<String>,
    pub verify_status: String,
    pub verify_detail: Option<String>,
    pub msg_timestamp: Option<String>,
    pub created_at: String,
    /// 落库的变更行数（单行上限 `ledger::MAX_CHANGES_PER_ROW`；超出的总数在 `verify_detail`
    /// 的 `changes_truncated:<n>` 里）。
    pub changes_count: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ListResult {
    pub items: Vec<LedgerRowView>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

/// 变更清单按种类的计数（四个键总在，没有就是 0）。
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct KindCounts {
    pub inserted: i64,
    pub deleted: i64,
    pub modified: i64,
    pub relocated: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RowDetail {
    #[serde(flatten)]
    pub row: LedgerRowView,
    pub kinds: KindCounts,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LedgerChange {
    pub refno: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ChangesResult {
    pub ledger_id: String,
    pub items: Vec<LedgerChange>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DirectionStatusCount {
    pub direction: String,
    pub verify_status: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Summary {
    /// 方向 × 校验状态的行数，按 `(direction, verify_status)` 排序。
    pub by_direction_status: Vec<DirectionStatusCount>,
    pub rows_total: i64,
    pub changes_total: i64,
    /// 校验状态不在 [`BENIGN_VERIFY_STATUSES`] 里的行数。
    pub problems_total: i64,
    /// 最近 [`PROBLEMS_RECENT_LIMIT`] 条问题行，`created_at DESC`。
    pub problems_recent: Vec<LedgerRowView>,
    pub watermarks_total: i64,
    pub last_outbound_at: Option<String>,
    pub last_inbound_at: Option<String>,
    /// 生效的 `since`（已归一）；null = 不限。
    pub since: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WatermarkView {
    pub dbnum: i64,
    pub file_name: String,
    pub sesno: i64,
    pub last_seen_fingerprint: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WatermarksResult {
    pub items: Vec<WatermarkView>,
    pub total: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

// ---------------------------------------------------------------------------
// 打开
// ---------------------------------------------------------------------------

/// 一次只读会话。
pub enum LedgerDb {
    /// 库文件不存在，或三张表还没建——读侧不建表，一律当空。
    Uninitialized { path: String },
    Ready { conn: Connection, path: String },
}

thread_local! {
    static BUSY_BUDGET_MS: std::cell::Cell<u64> = std::cell::Cell::new(0);
    static BUSY_ELAPSED_MS: std::cell::Cell<u64> = std::cell::Cell::new(0);
}

/// `rusqlite::Connection::busy_handler` 要求的裸 `fn` 指针；状态走线程局部（见 [`BusyPolicy::Budget`]）。
fn budget_busy_handler(_count: i32) -> bool {
    const STEP_MS: u64 = 10;
    std::thread::sleep(Duration::from_millis(STEP_MS));
    let budget = BUSY_BUDGET_MS.with(|cell| cell.get());
    let elapsed = BUSY_ELAPSED_MS.with(|cell| {
        let next = cell.get() + STEP_MS;
        cell.set(next);
        next
    });
    elapsed <= budget
}

/// 按 [`ledger::resolve_db_path`] 打开（与写侧、文件索引同一个 `relay.sqlite`）。
pub fn open_default() -> Result<LedgerDb, QueryError> {
    open(&ledger::resolve_db_path())
}

/// 只读打开遇到库锁时的等待策略（R1.5、R1.11）。
#[derive(Debug, Clone, Copy)]
pub enum BusyPolicy {
    /// 既有 5 个端点用的行为：`sqlite3_busy_timeout`，固定等待上限。
    Timeout(Duration),
    /// Overview 用：自定义 busy handler 每次睡 10 ms 并在线程局部累加，累计超过预算
    /// 即返回 `SQLITE_BUSY`（不是让 SQLite 自己无限重试）。
    Budget(Duration),
}

/// 既有 5 个端点的打开方式：`BusyPolicy::Timeout(5s)`，行为与拆分前一致。
pub fn open(path: &str) -> Result<LedgerDb, QueryError> {
    open_read_only(path, BusyPolicy::Timeout(Duration::from_secs(5)))
}

/// 只读打开；文件不存在或表不全 → [`LedgerDb::Uninitialized`]，**不建文件、不建表**。
pub fn open_read_only(path: &str, busy: BusyPolicy) -> Result<LedgerDb, QueryError> {
    if !Path::new(path).is_file() {
        return Ok(LedgerDb::Uninitialized {
            path: path.to_string(),
        });
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    match busy {
        BusyPolicy::Timeout(duration) => {
            conn.busy_timeout(duration)?;
        }
        BusyPolicy::Budget(budget) => {
            // `busy_handler` 只接受裸 `fn` 指针（不能捕获变量），预算用线程局部累加
            // （每个只读连接各自开新线程 / `spawn_blocking` 任务，互不干扰）。每次被
            // SQLITE_BUSY 唤醒就睡 10 ms，累计超过预算即返回 false，让调用方拿到
            // SQLITE_BUSY 而不是继续重试。
            BUSY_BUDGET_MS.with(|cell| cell.set(budget.as_millis().max(1) as u64));
            BUSY_ELAPSED_MS.with(|cell| cell.set(0));
            conn.busy_handler(Some(budget_busy_handler))?;
        }
    }
    let marks = vec!["?"; LEDGER_TABLES.len()].join(", ");
    let tables: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ({marks})"),
        params_from_iter(LEDGER_TABLES.iter()),
        |row| row.get(0),
    )?;
    if tables < LEDGER_TABLES.len() as i64 {
        return Ok(LedgerDb::Uninitialized {
            path: path.to_string(),
        });
    }
    Ok(LedgerDb::Ready {
        conn,
        path: path.to_string(),
    })
}

impl LedgerDb {
    pub fn path(&self) -> &str {
        match self {
            LedgerDb::Uninitialized { path } | LedgerDb::Ready { path, .. } => path,
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, LedgerDb::Ready { .. })
    }

    /// `GET ledger`：分页列表，`created_at DESC`（同一时刻按写入顺序倒序，分页稳定）。
    pub fn list_rows(&self, params: &ListParams) -> Result<ListResult, QueryError> {
        let conn = match self {
            LedgerDb::Uninitialized { .. } => {
                return Ok(ListResult {
                    items: Vec::new(),
                    total: 0,
                    limit: params.limit,
                    offset: params.offset,
                    note: Some(NOTE_NOT_INITIALIZED),
                });
            }
            LedgerDb::Ready { conn, .. } => conn,
        };
        let filter = list_filter(params);
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM e3d_sync_ledger l{}", filter.sql()),
            params_from_iter(filter.binds.iter()),
            |row| row.get(0),
        )?;
        let mut binds = filter.binds.clone();
        binds.push(SqlValue::from(params.limit));
        binds.push(SqlValue::from(params.offset));
        let mut stmt = conn.prepare(&format!(
            "SELECT {ROW_COLUMNS} FROM e3d_sync_ledger l{} \
             ORDER BY l.created_at DESC, l.rowid DESC LIMIT ? OFFSET ?",
            filter.sql()
        ))?;
        let items = stmt
            .query_map(params_from_iter(binds.iter()), map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ListResult {
            items,
            total,
            limit: params.limit,
            offset: params.offset,
            note: None,
        })
    }

    /// `GET ledger/rows/{id}`：单行 + 变更按种类计数；不存在 → [`QueryError::NotFound`]。
    pub fn get_row(&self, id: &str) -> Result<RowDetail, QueryError> {
        let conn = self.ready_or_not_found(id)?;
        let row = conn
            .query_row(
                &format!("SELECT {ROW_COLUMNS} FROM e3d_sync_ledger l WHERE l.id = ?"),
                [id],
                map_row,
            )
            .optional()?;
        let Some(row) = row else {
            return Err(QueryError::NotFound(format!("ledger row not found: {id}")));
        };
        let mut kinds = KindCounts::default();
        let mut stmt = conn.prepare(
            "SELECT kind, COUNT(*) FROM e3d_sync_changes WHERE ledger_id = ? GROUP BY kind",
        )?;
        for entry in stmt.query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))? {
            let (kind, count) = entry?;
            match kind.as_str() {
                "inserted" => kinds.inserted = count,
                "deleted" => kinds.deleted = count,
                "modified" => kinds.modified = count,
                "relocated" => kinds.relocated = count,
                _ => {}
            }
        }
        Ok(RowDetail { row, kinds })
    }

    /// `GET ledger/rows/{id}/changes`：该行的 RefNo 级变更清单，`refno` 升序（主键顺序）。
    /// 行不存在 → [`QueryError::NotFound`]；行存在但没有清单（inbound）→ 空列表。
    pub fn changes(&self, id: &str, params: &ChangesParams) -> Result<ChangesResult, QueryError> {
        let conn = self.ready_or_not_found(id)?;
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM e3d_sync_ledger WHERE id = ?)",
            [id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(QueryError::NotFound(format!("ledger row not found: {id}")));
        }
        let mut filter = Filter::default();
        filter.add("c.ledger_id = ?", [SqlValue::from(id.to_string())]);
        if let Some(kind) = &params.kind {
            filter.add("c.kind = ?", [SqlValue::from(kind.clone())]);
        }
        if let Some(prefix) = &params.refno {
            filter.add("c.refno LIKE ? ESCAPE '\\'", [SqlValue::from(like_prefix(prefix))]);
        }
        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM e3d_sync_changes c{}", filter.sql()),
            params_from_iter(filter.binds.iter()),
            |row| row.get(0),
        )?;
        let mut binds = filter.binds.clone();
        binds.push(SqlValue::from(params.limit));
        binds.push(SqlValue::from(params.offset));
        let mut stmt = conn.prepare(&format!(
            "SELECT c.refno, c.kind FROM e3d_sync_changes c{} ORDER BY c.refno LIMIT ? OFFSET ?",
            filter.sql()
        ))?;
        let items = stmt
            .query_map(params_from_iter(binds.iter()), |row| {
                Ok(LedgerChange {
                    refno: row.get(0)?,
                    kind: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ChangesResult {
            ledger_id: id.to_string(),
            items,
            total,
            limit: params.limit,
            offset: params.offset,
        })
    }

    /// `GET ledger/summary`。
    pub fn summary(&self, params: &SummaryParams) -> Result<Summary, QueryError> {
        let conn = match self {
            LedgerDb::Uninitialized { .. } => {
                return Ok(Summary {
                    by_direction_status: Vec::new(),
                    rows_total: 0,
                    changes_total: 0,
                    problems_total: 0,
                    problems_recent: Vec::new(),
                    watermarks_total: 0,
                    last_outbound_at: None,
                    last_inbound_at: None,
                    since: params.since.clone(),
                    note: Some(NOTE_NOT_INITIALIZED),
                });
            }
            LedgerDb::Ready { conn, .. } => conn,
        };

        let mut scope = Filter::default();
        if let Some(since) = &params.since {
            scope.add("l.created_at >= ?", [SqlValue::from(since.clone())]);
        }

        let mut stmt = conn.prepare(&format!(
            "SELECT l.direction, l.verify_status, COUNT(*) FROM e3d_sync_ledger l{} \
             GROUP BY l.direction, l.verify_status ORDER BY l.direction, l.verify_status",
            scope.sql()
        ))?;
        let by_direction_status = stmt
            .query_map(params_from_iter(scope.binds.iter()), |row| {
                Ok(DirectionStatusCount {
                    direction: row.get(0)?,
                    verify_status: row.get(1)?,
                    count: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let rows_total = by_direction_status.iter().map(|entry| entry.count).sum();

        let changes_total: i64 = if scope.binds.is_empty() {
            conn.query_row("SELECT COUNT(*) FROM e3d_sync_changes", [], |row| row.get(0))?
        } else {
            conn.query_row(
                &format!(
                    "SELECT COUNT(*) FROM e3d_sync_changes c JOIN e3d_sync_ledger l ON l.id = c.ledger_id{}",
                    scope.sql()
                ),
                params_from_iter(scope.binds.iter()),
                |row| row.get(0),
            )?
        };

        let mut problems = scope.clone();
        let marks = vec!["?"; BENIGN_VERIFY_STATUSES.len()].join(", ");
        problems.add(
            &format!("l.verify_status NOT IN ({marks})"),
            BENIGN_VERIFY_STATUSES.iter().map(|status| SqlValue::from(status.to_string())),
        );
        let problems_total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM e3d_sync_ledger l{}", problems.sql()),
            params_from_iter(problems.binds.iter()),
            |row| row.get(0),
        )?;
        let mut binds = problems.binds.clone();
        binds.push(SqlValue::from(PROBLEMS_RECENT_LIMIT));
        let mut stmt = conn.prepare(&format!(
            "SELECT {ROW_COLUMNS} FROM e3d_sync_ledger l{} ORDER BY l.created_at DESC, l.rowid DESC LIMIT ?",
            problems.sql()
        ))?;
        let problems_recent = stmt
            .query_map(params_from_iter(binds.iter()), map_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let watermarks_total: i64 =
            conn.query_row("SELECT COUNT(*) FROM relay_sync_watermark", [], |row| row.get(0))?;
        let last_outbound_at: Option<String> = conn.query_row(
            "SELECT MAX(created_at) FROM e3d_sync_ledger WHERE direction = 'outbound'",
            [],
            |row| row.get(0),
        )?;
        let last_inbound_at: Option<String> = conn.query_row(
            "SELECT MAX(created_at) FROM e3d_sync_ledger WHERE direction = 'inbound'",
            [],
            |row| row.get(0),
        )?;

        Ok(Summary {
            by_direction_status,
            rows_total,
            changes_total,
            problems_total,
            problems_recent,
            watermarks_total,
            last_outbound_at,
            last_inbound_at,
            since: params.since.clone(),
            note: None,
        })
    }

    /// `GET ledger/watermarks`：按 `dbnum` 升序。
    pub fn watermarks(&self) -> Result<WatermarksResult, QueryError> {
        let conn = match self {
            LedgerDb::Uninitialized { .. } => {
                return Ok(WatermarksResult {
                    items: Vec::new(),
                    total: 0,
                    note: Some(NOTE_NOT_INITIALIZED),
                });
            }
            LedgerDb::Ready { conn, .. } => conn,
        };
        let mut stmt = conn.prepare(
            "SELECT dbnum, file_name, sesno, last_seen_fingerprint, updated_at \
             FROM relay_sync_watermark ORDER BY dbnum",
        )?;
        let items = stmt
            .query_map([], |row| {
                Ok(WatermarkView {
                    dbnum: row.get(0)?,
                    file_name: row.get(1)?,
                    sesno: row.get(2)?,
                    last_seen_fingerprint: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let total = items.len() as i64;
        Ok(WatermarksResult {
            items,
            total,
            note: None,
        })
    }

    /// 单行查询在没建表的库上：那一行必然不存在。
    fn ready_or_not_found(&self, id: &str) -> Result<&Connection, QueryError> {
        match self {
            LedgerDb::Ready { conn, .. } => Ok(conn),
            LedgerDb::Uninitialized { .. } => Err(QueryError::NotFound(format!(
                "ledger row not found: {id} ({NOTE_NOT_INITIALIZED})"
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// SQL 拼装（子句全用 `?`，值进 binds）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Filter {
    clauses: Vec<String>,
    binds: Vec<SqlValue>,
}

impl Filter {
    fn add(&mut self, clause: &str, binds: impl IntoIterator<Item = SqlValue>) {
        self.clauses.push(clause.to_string());
        self.binds.extend(binds);
    }

    fn sql(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", self.clauses.join(" AND "))
        }
    }
}

fn list_filter(params: &ListParams) -> Filter {
    let mut filter = Filter::default();
    if let Some(direction) = &params.direction {
        filter.add("l.direction = ?", [SqlValue::from(direction.clone())]);
    }
    if !params.verify_status.is_empty() {
        let marks = vec!["?"; params.verify_status.len()].join(", ");
        filter.add(
            &format!("l.verify_status IN ({marks})"),
            params.verify_status.iter().cloned().map(SqlValue::from),
        );
    }
    if let Some(diff_status) = &params.diff_status {
        filter.add("l.diff_status = ?", [SqlValue::from(diff_status.clone())]);
    }
    if let Some(prefix) = &params.file_name {
        filter.add("l.file_name LIKE ? ESCAPE '\\'", [SqlValue::from(like_prefix(prefix))]);
    }
    if let Some(location) = &params.location {
        filter.add("l.location = ?", [SqlValue::from(location.clone())]);
    }
    if let Some(msg_id) = &params.msg_id {
        filter.add("l.msg_id = ?", [SqlValue::from(msg_id.clone())]);
    }
    if let Some(since) = &params.since {
        filter.add("l.created_at >= ?", [SqlValue::from(since.clone())]);
    }
    if let Some(until) = &params.until {
        filter.add("l.created_at <= ?", [SqlValue::from(until.clone())]);
    }
    filter
}

/// 前缀 → `LIKE` 模式：转义 `\ % _`（配 `ESCAPE '\'`），再补 `%`。
fn like_prefix(prefix: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 1);
    for ch in prefix.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LedgerRowView> {
    Ok(LedgerRowView {
        id: row.get(0)?,
        msg_id: row.get(1)?,
        direction: row.get(2)?,
        location: row.get(3)?,
        file_name: row.get(4)?,
        file_hash: row.get(5)?,
        sesno_from: row.get(6)?,
        sesno_to: row.get(7)?,
        sesno_seen: row.get(8)?,
        diff_inserted: row.get(9)?,
        diff_deleted: row.get(10)?,
        diff_modified: row.get(11)?,
        diff_status: row.get(12)?,
        verify_status: row.get(13)?,
        verify_detail: row.get(14)?,
        msg_timestamp: row.get(15)?,
        created_at: row.get(16)?,
        changes_count: row.get(17)?,
    })
}

// ---------------------------------------------------------------------------
// 参数解析（顶层键优先，其次 `payload.query`；null / 空串 = 没给）
// ---------------------------------------------------------------------------

fn param<'a>(payload: &'a Value, key: &str) -> Option<&'a Value> {
    payload
        .get(key)
        .or_else(|| payload.get("query").and_then(|query| query.get(key)))
        .filter(|value| !value.is_null())
}

fn param_text(payload: &Value, key: &str) -> Option<String> {
    let text = match param(payload, key)? {
        Value::String(text) => text.trim().to_string(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

fn invalid_enum(key: &str, got: &str, allowed: &[&str]) -> QueryError {
    QueryError::InvalidParam(format!(
        "invalid {key}: {got:?} (expected one of {})",
        allowed.join(" | ")
    ))
}

fn param_enum(payload: &Value, key: &str, allowed: &[&str]) -> Result<Option<String>, QueryError> {
    match param_text(payload, key) {
        None => Ok(None),
        Some(value) if allowed.contains(&value.as_str()) => Ok(Some(value)),
        Some(value) => Err(invalid_enum(key, &value, allowed)),
    }
}

/// 逗号分隔的字符串或 JSON 数组；去空、去重、逐项白名单。
fn param_enum_list(payload: &Value, key: &str, allowed: &[&str]) -> Result<Vec<String>, QueryError> {
    let Some(value) = param(payload, key) else {
        return Ok(Vec::new());
    };
    let raw: Vec<String> = match value {
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::String(text) => text.split(',').map(str::to_string).collect(),
        other => return Err(invalid_enum(key, &other.to_string(), allowed)),
    };
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if !allowed.contains(&item) {
            return Err(invalid_enum(key, item, allowed));
        }
        if !out.iter().any(|existing| existing == item) {
            out.push(item.to_string());
        }
    }
    Ok(out)
}

/// RFC3339（任意时区）或 `YYYY-MM-DD`（UTC 零点）→ UTC RFC3339 字符串。
fn param_time(payload: &Value, key: &str) -> Result<Option<String>, QueryError> {
    let Some(text) = param_text(payload, key) else {
        return Ok(None);
    };
    if let Ok(parsed) = DateTime::parse_from_rfc3339(&text) {
        return Ok(Some(parsed.with_timezone(&Utc).to_rfc3339()));
    }
    if let Ok(date) = NaiveDate::parse_from_str(&text, "%Y-%m-%d")
        && let Some(midnight) = date.and_hms_opt(0, 0, 0)
    {
        return Ok(Some(Utc.from_utc_datetime(&midnight).to_rfc3339()));
    }
    Err(QueryError::InvalidParam(format!(
        "invalid {key}: {text:?} (expected RFC3339 like 2026-09-16T00:00:00Z, or YYYY-MM-DD)"
    )))
}

fn param_int(payload: &Value, key: &str) -> Result<Option<i64>, QueryError> {
    let Some(value) = param(payload, key) else {
        return Ok(None);
    };
    let parsed = match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|float| float as i64)),
        Value::String(text) => {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            text.parse::<i64>().ok()
        }
        _ => None,
    };
    parsed.map(Some).ok_or_else(|| {
        QueryError::InvalidParam(format!("invalid {key}: {value} (expected an integer)"))
    })
}

/// 越界夹到 `[1, max]`；没给用默认。
fn param_limit(payload: &Value, default: i64, max: i64) -> Result<i64, QueryError> {
    Ok(param_int(payload, "limit")?
        .map(|value| value.clamp(1, max))
        .unwrap_or(default))
}

/// 负数夹到 0。
fn param_offset(payload: &Value) -> Result<i64, QueryError> {
    Ok(param_int(payload, "offset")?
        .map(|value| value.max(0))
        .unwrap_or(0))
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::json;

    /// 白名单必须与 `ledger.rs` 的枚举一一对应，任何一边加值另一边都得跟上。
    #[test]
    fn whitelists_match_ledger_enums() {
        use ledger::{DiffStatus, Direction, VerifyStatus};
        assert_eq!(
            DIRECTIONS,
            &[Direction::Outbound.as_str(), Direction::Inbound.as_str()]
        );
        assert_eq!(
            VERIFY_STATUSES,
            &[
                VerifyStatus::Ok.as_str(),
                VerifyStatus::HashMismatch.as_str(),
                VerifyStatus::OpenFailed.as_str(),
                VerifyStatus::SesnoMismatch.as_str(),
                VerifyStatus::SesnoDisagree.as_str(),
                VerifyStatus::CloneFailed.as_str(),
                VerifyStatus::Skipped.as_str(),
                VerifyStatus::PublishFailed.as_str(),
                VerifyStatus::Rejected.as_str(),
            ]
        );
        assert_eq!(
            DIFF_STATUSES,
            &[
                DiffStatus::Ok.as_str(),
                DiffStatus::Empty.as_str(),
                DiffStatus::Unavailable.as_str(),
                DiffStatus::Skipped.as_str(),
            ]
        );
        for kind in CHANGE_KINDS {
            assert!(
                ["inserted", "deleted", "modified", "relocated"].contains(kind),
                "kind {kind} 不是 ledger::ChangeEntry::kind 的取值"
            );
        }
    }

    /// `budget_busy_handler` 的线程局部累加逻辑：预算内持续重试，超过预算即返回 false。
    /// 不依赖真实文件锁（这类并发锁测试在不同文件系统上的锁语义差异很大，容易做成脆弱测试）；
    /// 直接驱动同一个裸 `fn` 指针验证它的计数行为，等价于 `BusyPolicy::Budget` 被
    /// `rusqlite::Connection::busy_handler` 反复调用的效果。
    #[test]
    fn budget_busy_handler_retries_within_budget_then_gives_up() {
        BUSY_BUDGET_MS.with(|cell| cell.set(55)); // 55ms 预算，10ms 一步：累计耗时 10,20,...,50 都 ≤ 55（真），60 起超预算（假）
        BUSY_ELAPSED_MS.with(|cell| cell.set(0));

        let mut retried = 0;
        for count in 0.. {
            if budget_busy_handler(count) {
                retried += 1;
            } else {
                break;
            }
            if retried > 100 {
                panic!("busy handler 应该在预算耗尽后停止重试，但一直返回 true");
            }
        }
        assert_eq!(retried, 5, "55ms 预算、10ms 一步应有 5 次累计耗时 ≤ 预算，第 6 次（60ms）才放弃");
    }

    /// `BusyPolicy::Budget` 接入 `open_read_only` 后，没有锁争用时行为与 `Timeout` 一致
    /// （正常打开已建表的库）。
    #[test]
    fn busy_policy_budget_does_not_affect_uncontended_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ledger.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(ledger::SCHEMA_SQL).unwrap();
        }
        let path_str = path.to_str().unwrap().to_string();
        let db = open_read_only(&path_str, BusyPolicy::Budget(Duration::from_millis(200))).unwrap();
        assert!(db.is_ready());
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        path: String,
    }

    /// 建一个带表的临时库，返回可写连接（写样本用）与路径（读侧用只读连接打开）。
    fn fixture() -> (Fixture, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("relay.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(ledger::SCHEMA_SQL).unwrap();
        (
            Fixture {
                path: path.to_string_lossy().to_string(),
                _dir: dir,
            },
            conn,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        conn: &Connection,
        id: &str,
        msg_id: &str,
        direction: &str,
        location: &str,
        file_name: &str,
        verify_status: &str,
        diff_status: Option<&str>,
        created_at: &str,
    ) {
        conn.execute(
            "INSERT INTO e3d_sync_ledger (id, msg_id, direction, location, file_name, file_hash,
                sesno_from, sesno_to, sesno_seen, diff_inserted, diff_deleted, diff_modified,
                diff_status, verify_status, verify_detail, msg_timestamp, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, 1, 2, 2, 3, 0, 1, ?6, ?7, NULL, ?8, ?8)",
            params![id, msg_id, direction, location, file_name, diff_status, verify_status, created_at],
        )
        .unwrap();
    }

    fn change(conn: &Connection, ledger_id: &str, refno: &str, kind: &str) {
        conn.execute(
            "INSERT INTO e3d_sync_changes (ledger_id, refno, kind) VALUES (?1, ?2, ?3)",
            params![ledger_id, refno, kind],
        )
        .unwrap();
    }

    /// 六行样本：四条 outbound（其中一条 hash_mismatch、一条 file_name 带 `_` 用来验 LIKE 转义）、两条 inbound。
    fn seed(conn: &Connection) {
        insert(conn, "r1", "m1", "outbound", "local-a", "ams8000_0001", "ok", Some("ok"), "2026-09-16T01:00:00.100000+00:00");
        insert(conn, "r2", "m1", "outbound", "local-a", "acp7001_0001", "ok", Some("empty"), "2026-09-16T02:00:00+00:00");
        insert(conn, "r3", "m2", "inbound", "local-b", "ams8000_0001", "skipped", None, "2026-09-16T03:00:00+00:00");
        insert(conn, "r4", "m3", "outbound", "local-a", "amsX000_0001", "hash_mismatch", Some("ok"), "2026-09-16T04:00:00+00:00");
        insert(conn, "r5", "m4", "inbound", "local-b", "acp7001_0001", "ok", None, "2026-09-16T05:00:00+00:00");
        insert(conn, "r6", "m5", "outbound", "local-a", "scb6000_0001", "ok", Some("ok"), "2026-09-16T05:00:00+00:00");
        for i in 0..7 {
            change(conn, "r1", &format!("8000/{i}"), if i % 2 == 0 { "inserted" } else { "modified" });
        }
        change(conn, "r1", "8001/1", "deleted");
        change(conn, "r6", "6000/1", "inserted");
        conn.execute(
            "INSERT INTO relay_sync_watermark (dbnum, file_name, sesno, last_seen_fingerprint, updated_at)
             VALUES (8000, 'ams8000_0001', 12, '1:100', 't1'), (7001, 'acp7001_0001', 260, NULL, 't2')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn missing_file_and_missing_tables_are_empty_not_errors() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.sqlite").to_string_lossy().to_string();
        let db = open(&missing).unwrap();
        assert!(!db.is_ready());
        assert!(!Path::new(&missing).exists(), "读侧不得创建库文件");

        let list = db.list_rows(&ListParams::default()).unwrap();
        assert_eq!((list.total, list.items.len(), list.note), (0, 0, Some(NOTE_NOT_INITIALIZED)));
        let summary = db.summary(&SummaryParams::default()).unwrap();
        assert_eq!((summary.rows_total, summary.note), (0, Some(NOTE_NOT_INITIALIZED)));
        let wm = db.watermarks().unwrap();
        assert_eq!((wm.total, wm.note), (0, Some(NOTE_NOT_INITIALIZED)));
        assert!(matches!(db.get_row("x"), Err(QueryError::NotFound(_))));
        assert!(matches!(db.changes("x", &ChangesParams::default()), Err(QueryError::NotFound(_))));

        // 文件在、表不全：同样当空，且不补表
        let partial = dir.path().join("partial.sqlite");
        Connection::open(&partial)
            .unwrap()
            .execute_batch("CREATE TABLE unrelated (x INTEGER)")
            .unwrap();
        let db = open(&partial.to_string_lossy()).unwrap();
        assert!(!db.is_ready());
        assert_eq!(db.list_rows(&ListParams::default()).unwrap().note, Some(NOTE_NOT_INITIALIZED));
        let tables: i64 = Connection::open(&partial)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(tables, 1);
    }

    #[test]
    fn list_orders_desc_paginates_and_filters() {
        let (fx, writer) = fixture();
        seed(&writer);
        let db = open(&fx.path).unwrap();
        assert!(db.is_ready());

        let all = db.list_rows(&ListParams::default()).unwrap();
        assert_eq!(all.total, 6);
        assert_eq!(
            all.items.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["r6", "r5", "r4", "r3", "r2", "r1"],
            "created_at DESC，同一时刻按写入倒序"
        );
        assert_eq!(all.items[5].changes_count, 8);
        assert_eq!(all.items[0].changes_count, 1);
        assert_eq!(all.items[1].changes_count, 0);
        assert_eq!(all.items[5].sesno_to, Some(2));
        assert_eq!(all.items[5].diff_inserted, Some(3));

        // 分页：最后一页拿到最早一行
        let page = db
            .list_rows(&ListParams { limit: 1, offset: 5, ..Default::default() })
            .unwrap();
        assert_eq!((page.total, page.items.len(), page.items[0].id.as_str()), (6, 1, "r1"));
        assert_eq!((page.limit, page.offset), (1, 5));

        let by = |params: ListParams| -> Vec<String> {
            db.list_rows(&params).unwrap().items.into_iter().map(|r| r.id).collect()
        };
        assert_eq!(by(ListParams { direction: Some("inbound".into()), ..Default::default() }), ["r5", "r3"]);
        assert_eq!(
            by(ListParams { verify_status: vec!["hash_mismatch".into(), "skipped".into()], ..Default::default() }),
            ["r4", "r3"]
        );
        assert_eq!(by(ListParams { diff_status: Some("empty".into()), ..Default::default() }), ["r2"]);
        assert_eq!(by(ListParams { location: Some("local-b".into()), ..Default::default() }), ["r5", "r3"]);
        assert_eq!(by(ListParams { msg_id: Some("m1".into()), ..Default::default() }), ["r2", "r1"]);
        // 前缀 + LIKE 转义：`ams8000_` 里的 `_` 是字面下划线，不能当通配符吃掉 amsX000
        assert_eq!(by(ListParams { file_name: Some("ams".into()), ..Default::default() }), ["r4", "r3", "r1"]);
        assert_eq!(by(ListParams { file_name: Some("ams8000_".into()), ..Default::default() }), ["r3", "r1"]);
        assert_eq!(by(ListParams { file_name: Some("ams_000".into()), ..Default::default() }), Vec::<String>::new());
        // 时间范围：闭区间；带小数秒的 created_at 与整秒的 since 能正确比较
        assert_eq!(
            by(ListParams { since: Some("2026-09-16T03:00:00+00:00".into()), ..Default::default() }),
            ["r6", "r5", "r4", "r3"]
        );
        assert_eq!(
            by(ListParams { until: Some("2026-09-16T01:00:00+00:00".into()), ..Default::default() }),
            Vec::<String>::new(),
            "r1 是 01:00:00.1，晚于 until"
        );
        assert_eq!(
            by(ListParams {
                since: Some("2026-09-16T01:00:00+00:00".into()),
                until: Some("2026-09-16T02:00:00+00:00".into()),
                ..Default::default()
            }),
            ["r2", "r1"]
        );
        // 组合
        assert_eq!(
            by(ListParams {
                direction: Some("outbound".into()),
                verify_status: vec!["ok".into()],
                since: Some("2026-09-16T02:00:00+00:00".into()),
                ..Default::default()
            }),
            ["r6", "r2"]
        );
    }

    #[test]
    fn row_detail_and_changes() {
        let (fx, writer) = fixture();
        seed(&writer);
        let db = open(&fx.path).unwrap();

        let detail = db.get_row("r1").unwrap();
        assert_eq!(detail.row.id, "r1");
        assert_eq!(detail.row.changes_count, 8);
        assert_eq!(detail.kinds, KindCounts { inserted: 4, deleted: 1, modified: 3, relocated: 0 });
        let json = serde_json::to_value(&detail).unwrap();
        assert_eq!(json["id"], "r1", "flatten：行字段在顶层");
        assert_eq!(json["kinds"]["inserted"], 4);

        // 没清单的 inbound 行：详情四个 0，清单空但不是 not_found
        let inbound = db.get_row("r3").unwrap();
        assert_eq!(inbound.kinds, KindCounts::default());
        let empty = db.changes("r3", &ChangesParams::default()).unwrap();
        assert_eq!((empty.total, empty.items.len()), (0, 0));

        assert!(matches!(db.get_row("nope"), Err(QueryError::NotFound(_))));
        assert!(matches!(db.changes("nope", &ChangesParams::default()), Err(QueryError::NotFound(_))));

        let all = db.changes("r1", &ChangesParams::default()).unwrap();
        assert_eq!((all.total, all.items.len(), all.ledger_id.as_str()), (8, 8, "r1"));
        assert_eq!(all.items[0].refno, "8000/0", "refno 升序（主键顺序）");
        assert_eq!(all.items[7].refno, "8001/1");

        let page = db
            .changes("r1", &ChangesParams { limit: 3, offset: 6, ..Default::default() })
            .unwrap();
        assert_eq!(page.total, 8);
        assert_eq!(
            page.items.iter().map(|c| c.refno.as_str()).collect::<Vec<_>>(),
            ["8000/6", "8001/1"]
        );

        let modified = db
            .changes("r1", &ChangesParams { kind: Some("modified".into()), ..Default::default() })
            .unwrap();
        assert_eq!(modified.total, 3);
        assert!(modified.items.iter().all(|c| c.kind == "modified"));

        let prefixed = db
            .changes("r1", &ChangesParams { refno: Some("8001/".into()), ..Default::default() })
            .unwrap();
        assert_eq!(prefixed.total, 1);
        assert_eq!(prefixed.items[0].refno, "8001/1");

        let both = db
            .changes(
                "r1",
                &ChangesParams { kind: Some("inserted".into()), refno: Some("8000/".into()), ..Default::default() },
            )
            .unwrap();
        assert_eq!(both.total, 4);
    }

    #[test]
    fn summary_counts_and_since_scope() {
        let (fx, writer) = fixture();
        seed(&writer);
        let db = open(&fx.path).unwrap();

        let s = db.summary(&SummaryParams::default()).unwrap();
        assert_eq!(s.rows_total, 6);
        assert_eq!(s.changes_total, 9);
        assert_eq!(s.watermarks_total, 2);
        assert_eq!(s.problems_total, 1);
        assert_eq!(s.problems_recent.len(), 1);
        assert_eq!(s.problems_recent[0].id, "r4");
        assert_eq!(s.last_outbound_at.as_deref(), Some("2026-09-16T05:00:00+00:00"));
        assert_eq!(s.last_inbound_at.as_deref(), Some("2026-09-16T05:00:00+00:00"));
        assert_eq!(
            s.by_direction_status,
            vec![
                DirectionStatusCount { direction: "inbound".into(), verify_status: "ok".into(), count: 1 },
                DirectionStatusCount { direction: "inbound".into(), verify_status: "skipped".into(), count: 1 },
                DirectionStatusCount { direction: "outbound".into(), verify_status: "hash_mismatch".into(), count: 1 },
                DirectionStatusCount { direction: "outbound".into(), verify_status: "ok".into(), count: 3 },
            ]
        );
        assert_eq!(s.since, None);
        assert_eq!(s.note, None);

        // since 只圈计数与问题行；last_*_at / watermarks_total 不受影响
        let scoped = db
            .summary(&SummaryParams { since: Some("2026-09-16T04:30:00+00:00".into()) })
            .unwrap();
        assert_eq!(scoped.rows_total, 2);
        assert_eq!(scoped.changes_total, 1, "只剩 r6 的那一条变更");
        assert_eq!(scoped.problems_total, 0);
        assert!(scoped.problems_recent.is_empty());
        assert_eq!(scoped.watermarks_total, 2);
        assert_eq!(scoped.last_outbound_at.as_deref(), Some("2026-09-16T05:00:00+00:00"));
        assert_eq!(scoped.since.as_deref(), Some("2026-09-16T04:30:00+00:00"));
    }

    #[test]
    fn watermarks_ordered_by_dbnum() {
        let (fx, writer) = fixture();
        seed(&writer);
        let db = open(&fx.path).unwrap();
        let wm = db.watermarks().unwrap();
        assert_eq!(wm.total, 2);
        assert_eq!(
            wm.items,
            vec![
                WatermarkView {
                    dbnum: 7001,
                    file_name: "acp7001_0001".into(),
                    sesno: 260,
                    last_seen_fingerprint: None,
                    updated_at: "t2".into(),
                },
                WatermarkView {
                    dbnum: 8000,
                    file_name: "ams8000_0001".into(),
                    sesno: 12,
                    last_seen_fingerprint: Some("1:100".into()),
                    updated_at: "t1".into(),
                },
            ]
        );
        assert_eq!(wm.note, None);
    }

    #[test]
    fn rows_written_by_ledger_writer_read_back() {
        // 用真正的写侧写一行（created_at 是 chrono 的 RFC3339），确认读侧的列映射与时间比较对得上
        let (fx, mut writer) = fixture();
        let mut row = ledger::LedgerRow::new("m9", ledger::Direction::Outbound, "local-a", "ams8000_0001", ledger::VerifyStatus::Ok);
        row.sesno_from = Some(10);
        row.sesno_to = Some(12);
        row.diff = Some(ledger::DiffTally { inserted: 1, deleted: 2, modified: 3 });
        row.diff_status = Some(ledger::DiffStatus::Ok);
        row.changes = vec![
            ledger::ChangeEntry { refno: "8000/1".into(), kind: "inserted" },
            ledger::ChangeEntry { refno: "8000/2".into(), kind: "relocated" },
        ];
        let tx = writer.transaction().unwrap();
        ledger::insert_row(&tx, &row).unwrap();
        tx.commit().unwrap();

        let db = open(&fx.path).unwrap();
        let list = db.list_rows(&ListParams::default()).unwrap();
        assert_eq!(list.total, 1);
        let view = &list.items[0];
        assert_eq!((view.sesno_from, view.sesno_to, view.sesno_seen), (Some(10), Some(12), None));
        assert_eq!((view.diff_inserted, view.diff_deleted, view.diff_modified), (Some(1), Some(2), Some(3)));
        assert_eq!(view.diff_status.as_deref(), Some("ok"));
        assert_eq!(view.changes_count, 2);
        assert!(view.created_at.ends_with("+00:00"), "写侧恒为 UTC: {}", view.created_at);
        let detail = db.get_row(&view.id).unwrap();
        assert_eq!(detail.kinds, KindCounts { inserted: 1, deleted: 0, modified: 0, relocated: 1 });

        // 刚写入的行落在「一分钟前 .. 一分钟后」之内
        let now = Utc::now();
        let since = (now - chrono::Duration::minutes(1)).to_rfc3339();
        let until = (now + chrono::Duration::minutes(1)).to_rfc3339();
        let hit = db
            .list_rows(&ListParams { since: Some(since), until: Some(until), ..Default::default() })
            .unwrap();
        assert_eq!(hit.total, 1);
    }

    #[test]
    fn params_parse_validate_and_clamp() {
        // 空 payload → 默认
        assert_eq!(ListParams::from_payload(&Value::Null).unwrap(), ListParams::default());
        assert_eq!(ChangesParams::from_payload(&json!({})).unwrap(), ChangesParams::default());

        // query string 形状（全是字符串）+ 逗号多选 + 时区归一 + 日期简写
        let p = ListParams::from_payload(&json!({
            "direction": "outbound",
            "verify_status": "ok, skipped,ok,",
            "diff_status": "empty",
            "file_name": " ams ",
            "location": "local-a",
            "msg_id": "abc",
            "since": "2026-09-16T10:00:00+08:00",
            "until": "2026-09-17",
            "limit": "20",
            "offset": "40"
        }))
        .unwrap();
        assert_eq!(p.direction.as_deref(), Some("outbound"));
        assert_eq!(p.verify_status, ["ok", "skipped"]);
        assert_eq!(p.diff_status.as_deref(), Some("empty"));
        assert_eq!(p.file_name.as_deref(), Some("ams"));
        assert_eq!(p.since.as_deref(), Some("2026-09-16T02:00:00+00:00"));
        assert_eq!(p.until.as_deref(), Some("2026-09-17T00:00:00+00:00"));
        assert_eq!((p.limit, p.offset), (20, 40));

        // body 形状（数字 / 数组）+ 嵌在 query 下也认
        let p = ListParams::from_payload(&json!({
            "verify_status": ["hash_mismatch", "ok"],
            "limit": 10,
            "query": { "direction": "inbound", "offset": "3" }
        }))
        .unwrap();
        assert_eq!(p.verify_status, ["hash_mismatch", "ok"]);
        assert_eq!(p.direction.as_deref(), Some("inbound"));
        assert_eq!((p.limit, p.offset), (10, 3));

        // 空串 / null = 没给
        let p = ListParams::from_payload(&json!({ "direction": "", "since": null, "limit": " " })).unwrap();
        assert_eq!(p, ListParams::default());

        // 夹取
        let p = ListParams::from_payload(&json!({ "limit": 99999, "offset": -5 })).unwrap();
        assert_eq!((p.limit, p.offset), (LIST_MAX_LIMIT, 0));
        let p = ListParams::from_payload(&json!({ "limit": 0 })).unwrap();
        assert_eq!(p.limit, 1);
        let c = ChangesParams::from_payload(&json!({ "limit": "5000", "kind": "deleted", "refno": "6000/" })).unwrap();
        assert_eq!((c.limit, c.kind.as_deref(), c.refno.as_deref()), (CHANGES_MAX_LIMIT, Some("deleted"), Some("6000/")));

        // 白名单 / 格式错误 → InvalidParam，消息带上参数名
        let invalid = |payload: Value| -> String {
            match ListParams::from_payload(&payload) {
                Err(QueryError::InvalidParam(message)) => message,
                other => panic!("expected InvalidParam, got {other:?}"),
            }
        };
        assert!(invalid(json!({ "direction": "sideways" })).starts_with("invalid direction"));
        assert!(invalid(json!({ "verify_status": "ok,bogus" })).contains("bogus"));
        assert!(invalid(json!({ "diff_status": "OK" })).starts_with("invalid diff_status"), "大小写敏感");
        assert!(invalid(json!({ "since": "yesterday" })).starts_with("invalid since"));
        assert!(invalid(json!({ "until": "2026-09-16 10:00" })).starts_with("invalid until"));
        assert!(invalid(json!({ "limit": "ten" })).starts_with("invalid limit"));
        assert!(matches!(
            ChangesParams::from_payload(&json!({ "kind": "changed" })),
            Err(QueryError::InvalidParam(message)) if message.starts_with("invalid kind")
        ));
        assert!(matches!(
            SummaryParams::from_payload(&json!({ "since": "now" })),
            Err(QueryError::InvalidParam(_))
        ));
        assert_eq!(QueryError::InvalidParam(String::new()).status(), "invalid_param");
        assert_eq!(QueryError::NotFound(String::new()).status(), "not_found");
    }

    #[test]
    fn like_prefix_escapes_wildcards() {
        assert_eq!(like_prefix("ams"), "ams%");
        assert_eq!(like_prefix("ams8000_"), "ams8000\\_%");
        assert_eq!(like_prefix("50%"), "50\\%%");
        assert_eq!(like_prefix("a\\b"), "a\\\\b%");
    }
}
