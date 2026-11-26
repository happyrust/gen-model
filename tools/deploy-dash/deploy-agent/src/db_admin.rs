//! `/v1/db/*`：数据管理页（ADR-109、协议 6.15）。真站点经 [`crate::db_access`] 连库；模拟站点用内存里的样例
//! （[`crate::db_mock`]）答同一组路由，走查不依赖真库。
//!
//! 读不到时 HTTP 200 + `state` / `reason`；请求本身不对（缺参数、写没带 `confirm`）才用 4xx。
//! 查询进审计（`db.query`，语句截 2 KB）；写每次都进审计（`db.write`，语句截 4 KB），代理日志记一行。
//! 审计里的语句先过一遍代理的隐去规则（含口令字样就整段隐去），结果不进审计。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::db_access::{self, Auth, DbError};
use crate::http::{Request, Response};
use crate::proto::{
    self, DbCount, DbDefine, DbInfo, DbQueryRequest, DbQueryResult, DbRecord, DbRecordsPage, DbStatement, DbTable, DbTableInfo, DbTables, DbWriteRequest, ErrorBody, LogLevel, db_limits, db_mode,
    db_state, db_table_kind, error_code as code,
};
use crate::server::{Shared, Site, redact};
use crate::surreal_cbor::{self, Cbor, RpcReply};
use crate::{AGENT_VERSION, db_mock};

/// 一般的读（表清单、一页记录、一条记录）最多等多久。
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// 记录 ID 的写法最长几个字。
const ID_MAX_CHARS: usize = 2048;
/// 表名、列名最长几个字。
const NAME_MAX_CHARS: usize = 256;

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    Some(match segs {
        ["v1", "db", "info" | "tables" | "table" | "records" | "count" | "record"] => "GET",
        ["v1", "db", "query" | "write"] => "POST",
        _ => return None,
    })
}

pub(crate) async fn handle(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", ["v1", "db", "info"]) => ok(&info(sh, site).await),
        ("GET", ["v1", "db", "tables"]) => ok(&tables(site).await),
        ("GET", ["v1", "db", "table"]) => match name_param(req, "name", "表名") {
            Ok(name) => ok(&table(site, &name).await),
            Err(r) => r,
        },
        ("GET", ["v1", "db", "records"]) => match RecordsQuery::parse(req) {
            Ok(q) => ok(&records(site, &q).await),
            Err(r) => r,
        },
        ("GET", ["v1", "db", "count"]) => match (name_param(req, "table", "表名"), filter_param(req)) {
            (Ok(table), Ok(filter)) => ok(&count(site, &table, filter.as_deref()).await),
            (Err(r), _) | (_, Err(r)) => r,
        },
        ("GET", ["v1", "db", "record"]) => match id_param(req) {
            Ok(id) => ok(&record(site, &id).await),
            Err(r) => r,
        },
        ("POST", ["v1", "db", "query"]) => query(sh, site, req).await,
        ("POST", ["v1", "db", "write"]) => write(sh, site, req).await,
        (_, s) => match method_allow(s) {
            Some(allow) => err(405, code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
            None => err(404, code::NOT_FOUND, "没有这个端点"),
        },
    }
}

// ───────────────────────── 答复与参数 ─────────────────────────

fn ok<T: Serialize>(v: &T) -> Response {
    Response::json(200, proto::encode(v))
}

fn err(status: u16, c: &str, message: impl Into<String>) -> Response {
    Response::json(status, proto::encode(&ErrorBody { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), error: c.into(), message: message.into(), busy_job_id: None }))
}

/// `/v1/db/*` 的答复都带 `schema`、`agent_version`、`state`、`reason`。
pub(crate) trait Answer: Sized {
    /// 一份 `state = ok` 的空答复。
    fn fresh() -> Self;
    fn mark(self, state: &str, reason: impl Into<String>) -> Self;
    fn failed(e: &DbError) -> Self {
        Self::fresh().mark(e.state(), e.reason())
    }
}

macro_rules! answer {
    ($($t:ty),*) => {$(
        impl Answer for $t {
            fn fresh() -> Self {
                Self { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), state: db_state::OK.into(), ..Default::default() }
            }
            fn mark(mut self, state: &str, reason: impl Into<String>) -> Self {
                self.state = state.into();
                self.reason = reason.into();
                self
            }
        }
    )*};
}

answer!(DbInfo, DbTables, DbTableInfo, DbRecordsPage, DbCount, DbRecord, DbQueryResult);

fn bad(message: impl Into<String>) -> Response {
    err(400, code::BAD_REQUEST, message)
}

fn name_param(req: &Request, key: &str, what: &str) -> Result<String, Response> {
    let v = req.query(key).unwrap_or("");
    if v.trim().is_empty() {
        return Err(bad(format!("要给 {key}（{what}）")));
    }
    if v.chars().count() > NAME_MAX_CHARS || v.chars().any(char::is_control) {
        return Err(bad(format!("{what}太长或含控制字符")));
    }
    Ok(v.to_string())
}

fn filter_param(req: &Request) -> Result<Option<String>, Response> {
    match req.query("filter").map(str::trim).filter(|f| !f.is_empty()) {
        None => Ok(None),
        Some(f) if f.len() > db_limits::FILTER_MAX_BYTES => Err(bad(format!("过滤条件不能超过 {} 字节", db_limits::FILTER_MAX_BYTES))),
        Some(f) => Ok(Some(f.to_string())),
    }
}

fn id_param(req: &Request) -> Result<String, Response> {
    let id = req.query("id").unwrap_or("").trim();
    if id.is_empty() {
        return Err(bad("要给 id（记录 ID，如 pe:13292_0）"));
    }
    if id.chars().count() > ID_MAX_CHARS || id.chars().any(char::is_control) {
        return Err(bad("记录 ID 太长或含控制字符"));
    }
    Ok(id.to_string())
}

/// `GET /v1/db/records` 的参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordsQuery {
    pub table: String,
    pub start: u64,
    pub limit: u32,
    pub order: Option<String>,
    pub desc: bool,
    pub filter: Option<String>,
}

impl RecordsQuery {
    fn parse(req: &Request) -> Result<Self, Response> {
        let table = name_param(req, "table", "表名")?;
        let num = |key: &str| -> Result<Option<u64>, Response> {
            match req.query(key).map(str::trim).filter(|v| !v.is_empty()) {
                None => Ok(None),
                Some(v) => v.parse().map(Some).map_err(|_| bad(format!("{key} 要是非负整数"))),
            }
        };
        let start = num("start")?.unwrap_or(0);
        let limit = num("limit")?.map_or(db_limits::PAGE_DEFAULT, |l| l.clamp(1, u64::from(db_limits::PAGE_MAX)) as u32);
        let order = match req.query("order").filter(|o| !o.trim().is_empty()) {
            None => None,
            Some(_) => Some(name_param(req, "order", "列名")?),
        };
        let desc = match req.query("dir").map(str::trim).unwrap_or("") {
            "" | "asc" => false,
            "desc" => true,
            _ => return Err(bad("dir 只认 asc 或 desc")),
        };
        Ok(RecordsQuery { table, start, limit, order, desc, filter: filter_param(req)? })
    }
}

/// 只有一条语句的答复：那条的结果与用时；整次没执行或那条报错时给 `(state, reason)`。
fn single(reply: RpcReply) -> Result<(Cbor, String), (&'static str, String)> {
    match reply {
        RpcReply::Error { message, .. } => Err((parse_or_error(&message), message)),
        RpcReply::Statements(s) => match s.into_iter().next() {
            Some(st) if st.ok => Ok((st.result, st.time)),
            Some(st) => Err((db_state::ERROR, text_of(&st.result))),
            None => Err((db_state::ERROR, "库没有给结果".into())),
        },
    }
}

fn parse_or_error(message: &str) -> &'static str {
    if message.contains("Parse error") { db_state::PARSE_ERROR } else { db_state::ERROR }
}

fn text_of(v: &Cbor) -> String {
    match v {
        Cbor::Text(t) => t.clone(),
        other => surreal_cbor::surql(other).unwrap_or_else(|| format!("{other:?}")),
    }
}

fn entries(v: &Cbor, key: &str) -> Vec<(String, String)> {
    let Cbor::Map(top) = v else { return Vec::new() };
    let Some((_, Cbor::Map(m))) = top.iter().find(|(k, _)| matches!(k, Cbor::Text(t) if t == key)) else { return Vec::new() };
    let mut out: Vec<(String, String)> = m
        .iter()
        .filter_map(|(k, d)| match (k, d) {
            (Cbor::Text(k), Cbor::Text(d)) => Some((k.clone(), d.clone())),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(&b.0)));
    out
}

/// `INFO FOR DB` 的结果 → 表清单（按名字排，不分大小写）。
pub(crate) fn table_rows(info: &Cbor) -> Vec<DbTable> {
    entries(info, "tables").into_iter().map(|(name, define)| DbTable { kind: table_kind(&define).into(), name, define }).collect()
}

/// 表的种类看 `DEFINE TABLE` 的原文：`TYPE RELATION` 是关系表，`AS SELECT` 是视图。
pub(crate) fn table_kind(define: &str) -> &'static str {
    let up = define.to_ascii_uppercase();
    if up.contains(" TYPE RELATION") {
        db_table_kind::RELATION
    } else if up.contains(" AS SELECT ") {
        db_table_kind::VIEW
    } else {
        db_table_kind::NORMAL
    }
}

fn defines(info: &Cbor, key: &str) -> Vec<DbDefine> {
    entries(info, key).into_iter().map(|(name, define)| DbDefine { name, define }).collect()
}

/// 把一批行换成带类型标记的 JSON，总大小到 `budget` 字节就停。返回（行、有没有因为大小没给全）。
fn rows_within(items: &[Cbor], max_rows: usize, budget: &mut usize) -> (Vec<Value>, bool) {
    let mut out = Vec::new();
    for item in items.iter().take(max_rows) {
        let row = surreal_cbor::to_json(item);
        let size = serde_json::to_vec(&row).map_or(0, |b| b.len());
        if size > *budget {
            return (out, true);
        }
        *budget -= size;
        out.push(row);
    }
    (out, false)
}

// ───────────────────────── 读 ─────────────────────────

async fn info(sh: &Shared, site: &Site) -> DbInfo {
    let mut out = DbInfo { write_allowed: sh.cfg.db_write, ..DbInfo::fresh() };
    if site.mock {
        return db_mock::info(site, out);
    }
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return DbInfo { write_allowed: sh.cfg.db_write, ..DbInfo::failed(&e) },
    };
    out.ns = t.ns.clone();
    out.db = t.db.clone();
    match db_access::version(&t).await {
        Ok(v) => out.version = v,
        Err(e) => return out.mark(e.state(), e.reason()),
    }
    match db_access::read_rpc(site.root(), &t, "INFO FOR DB;", Vec::new(), READ_TIMEOUT).await.map(single) {
        Ok(Ok((v, _))) => {
            out.viewer_ready = true;
            out.tables = table_rows(&v).len() as u32;
            out
        }
        Ok(Err((state, reason))) => {
            out.viewer_ready = true;
            out.mark(state, reason)
        }
        Err(e) => out.mark(e.state(), e.reason()),
    }
}

async fn tables(site: &Site) -> DbTables {
    if site.mock {
        return db_mock::tables(site);
    }
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return DbTables::failed(&e),
    };
    match db_access::read_rpc(site.root(), &t, "INFO FOR DB;", Vec::new(), READ_TIMEOUT).await.map(single) {
        Ok(Ok((v, _))) => DbTables { tables: table_rows(&v), ..DbTables::fresh() },
        Ok(Err((state, reason))) => DbTables::fresh().mark(state, reason),
        Err(e) => DbTables::failed(&e),
    }
}

async fn table(site: &Site, name: &str) -> DbTableInfo {
    if site.mock {
        return db_mock::table(site, name);
    }
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return DbTableInfo::failed(&e),
    };
    let sql = format!("INFO FOR TABLE {};", surreal_cbor::table_ident(name));
    let base = DbTableInfo { name: name.to_string(), ..DbTableInfo::fresh() };
    match db_access::read_rpc(site.root(), &t, &sql, Vec::new(), READ_TIMEOUT).await.map(single) {
        Ok(Ok((v, _))) => DbTableInfo { fields: defines(&v, "fields"), indexes: defines(&v, "indexes"), ..base },
        Ok(Err((state, reason))) => base.mark(state, reason),
        Err(e) => base.mark(e.state(), e.reason()),
    }
}

/// 一页记录的语句：表名作变量，列名按标识符写法转义，过滤条件原样括起来拼进去（只读账号兜底）。
/// 排序时补 `id` 作第二排序键，并列的行翻页才稳。带过滤条件又要排序时先在子查询里过滤、外层排序分页、
/// 再取这一页的整条记录：SurrealDB 2.1.4 在条件命中的索引上做 `ORDER BY … LIMIT … START` 会先按索引顺序截再排序。
pub(crate) fn records_sql(q: &RecordsQuery, sorted: bool) -> String {
    let order = q.order.as_ref().filter(|_| sorted).map(|col| {
        let col = surreal_cbor::table_ident(col);
        let dir = if q.desc { "DESC" } else { "ASC" };
        let by = if col == "id" { format!("id {dir}") } else { format!("{col} {dir}, id ASC") };
        (col, by)
    });
    match (&q.filter, order) {
        (Some(f), Some((col, by))) => {
            let keys = if col == "id" { col } else { format!("id, {col}") };
            format!("SELECT * FROM (SELECT {keys} FROM (SELECT {keys} FROM type::table($tb) WHERE ({f})) ORDER BY {by} LIMIT $lim START $start).id;")
        }
        (filter, order) => {
            let mut sql = String::from("SELECT * FROM type::table($tb)");
            if let Some(f) = filter {
                sql.push_str(&format!(" WHERE ({f})"));
            }
            if let Some((_, by)) = order {
                sql.push_str(&format!(" ORDER BY {by}"));
            }
            sql.push_str(" LIMIT $lim START $start;");
            sql
        }
    }
}

/// 表计数的语句。带过滤条件时对子查询计数：SurrealDB 2.1.4 的 `count() … WHERE … GROUP ALL` 命中索引时只算索引键上的条件，
/// `pe` 上带了 `dbnum` 就只按库号和类型去数（见 `common.surql` 里 `pe_dbnum_noun` 的注释）。
pub(crate) fn count_sql(filter: Option<&str>) -> String {
    match filter {
        Some(f) => format!("SELECT count() AS count FROM (SELECT id FROM type::table($tb) WHERE ({f})) GROUP ALL;"),
        None => String::from("SELECT count() AS count FROM type::table($tb) GROUP ALL;"),
    }
}

async fn records(site: &Site, q: &RecordsQuery) -> DbRecordsPage {
    let base = DbRecordsPage { table: q.table.clone(), start: q.start, limit: q.limit, ..DbRecordsPage::fresh() };
    if site.mock {
        return db_mock::records(site, q, base);
    }
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return base.mark(e.state(), e.reason()),
    };
    let vars = || {
        vec![
            ("tb".to_string(), Cbor::Text(q.table.clone())),
            ("lim".to_string(), Cbor::Int(i128::from(q.limit) + 1)),
            ("start".to_string(), Cbor::Int(i128::from(q.start))),
        ]
    };
    let run = |sorted: bool| {
        let sql = records_sql(q, sorted);
        let t = t.clone();
        let vars = vars();
        async move { db_access::read_rpc(site.root(), &t, &sql, vars, READ_TIMEOUT).await.map(single) }
    };
    let mut sorted = q.order.is_some();
    let mut got = run(sorted).await;
    // 照 Surrealist：对空列排序取不到行时退回不排序
    if sorted && q.start == 0 && matches!(&got, Ok(Ok((Cbor::Array(a), _))) if a.is_empty()) {
        sorted = false;
        got = run(false).await;
    }
    match got {
        Ok(Ok((Cbor::Array(items), time))) => {
            let mut budget = db_limits::ANSWER_MAX_BYTES;
            let (rows, cut) = rows_within(&items, q.limit as usize, &mut budget);
            let has_more = items.len() > q.limit as usize || cut;
            let page = DbRecordsPage { has_more, sorted, rows, time, ..base };
            if cut { page.mark(db_state::OK, format!("这一页太大，只给了前 {} 行", items.len().min(q.limit as usize))) } else { page }
        }
        Ok(Ok((other, _))) => base.mark(db_state::ERROR, format!("库给的不是一组记录：{}", text_of(&other))),
        Ok(Err((state, reason))) => base.mark(state, reason),
        Err(e) => base.mark(e.state(), e.reason()),
    }
}

async fn count(site: &Site, table: &str, filter: Option<&str>) -> DbCount {
    let base = DbCount { table: table.to_string(), ..DbCount::fresh() };
    if site.mock {
        return db_mock::count(site, table, filter, base);
    }
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return base.mark(e.state(), e.reason()),
    };
    let sql = count_sql(filter);
    let vars = vec![("tb".to_string(), Cbor::Text(table.to_string()))];
    match db_access::read_rpc(site.root(), &t, &sql, vars, Duration::from_secs(db_limits::COUNT_TIMEOUT_SECS)).await.map(single) {
        Ok(Ok((Cbor::Array(rows), _))) => {
            let n = rows.first().and_then(|r| match r {
                Cbor::Map(m) => m.iter().find_map(|(k, v)| match (k, v) {
                    (Cbor::Text(k), Cbor::Int(n)) if k == "count" => u64::try_from(*n).ok(),
                    _ => None,
                }),
                _ => None,
            });
            DbCount { count: Some(n.unwrap_or(0)), ..base }
        }
        Ok(Ok((other, _))) => base.mark(db_state::ERROR, format!("库给的不是总数：{}", text_of(&other))),
        Ok(Err((state, reason))) => base.mark(state, reason),
        Err(e) => base.mark(e.state(), e.reason()),
    }
}

async fn record(site: &Site, id: &str) -> DbRecord {
    let base = DbRecord { id: id.to_string(), ..DbRecord::fresh() };
    if site.mock {
        return db_mock::record(site, id, base);
    }
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return base.mark(e.state(), e.reason()),
    };
    // ID 作变量、由库自己解析（实测：夹带语句只会得到「不能转成记录」的错误）
    let vars = vec![("id".to_string(), Cbor::Text(id.to_string()))];
    match db_access::read_rpc(site.root(), &t, "SELECT * FROM ONLY <record> $id;", vars, READ_TIMEOUT).await.map(single) {
        Ok(Ok((v @ Cbor::Map(_), _))) => DbRecord { record: Some(surreal_cbor::to_json(&v)), ..base },
        Ok(Ok((Cbor::Array(a), _))) if a.is_empty() => base,
        Ok(Ok((Cbor::Null | Cbor::Undefined | Cbor::Tag(6, _), _))) => base,
        Ok(Ok((other, _))) => DbRecord { record: Some(surreal_cbor::to_json(&other)), ..base },
        Ok(Err((state, reason))) => base.mark(state, reason),
        Err(e) => base.mark(e.state(), e.reason()),
    }
}

// ───────────────────────── 查询与写 ─────────────────────────

fn sql_from(body: &[u8]) -> Result<String, Response> {
    let Ok(DbQueryRequest { sql }) = serde_json::from_slice::<DbQueryRequest>(body) else {
        return Err(bad("请求体要是 { \"sql\": \"…\" }"));
    };
    if sql.trim().is_empty() {
        return Err(bad("语句是空的"));
    }
    if sql.len() > db_limits::SQL_MAX_BYTES {
        return Err(bad(format!("语句不能超过 {} KB", db_limits::SQL_MAX_BYTES / 1024)));
    }
    Ok(sql)
}

/// 审计里的语句：截到 `max` 字节以内（按字符边界），再过一遍隐去规则。
fn audit_sql(sh: &Shared, sql: &str, max: usize) -> String {
    let mut end = sql.len().min(max);
    while !sql.is_char_boundary(end) {
        end -= 1;
    }
    let clipped = if end < sql.len() { format!("{}…", &sql[..end]) } else { sql.to_string() };
    redact(clipped, &sh.cfg.redact_keywords)
}

fn audit_args(sh: &Shared, sql: &str, max: usize, out: &DbQueryResult) -> Value {
    json!({
        "sql": audit_sql(sh, sql, max),
        "statements": out.statements.len(),
        "errors": out.statements.iter().filter(|s| s.status != "OK").count(),
        "truncated": out.truncated,
    })
}

async fn query(sh: &Shared, site: &Site, req: &Request) -> Response {
    let sql = match sql_from(&req.body) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let out = run(site, &sql, false).await;
    sh.audit(req, "db.query", audit_args(sh, &sql, 2048, &out), None, None, &out.state);
    ok(&out)
}

async fn write(sh: &Shared, site: &Site, req: &Request) -> Response {
    let parsed = serde_json::from_slice::<DbWriteRequest>(&req.body).ok();
    let sql_text = parsed.as_ref().map(|w| w.sql.as_str()).unwrap_or("");
    let refuse = |status: u16, c: &str, message: &str| {
        sh.audit(req, "db.write", json!({ "sql": audit_sql(sh, sql_text, 4096) }), None, parsed.as_ref().map(|w| w.confirm), c);
        err(status, c, message)
    };
    if !sh.cfg.db_write {
        return refuse(403, code::DB_WRITE_DISABLED, "这台代理关掉了数据管理的写模式（agent.toml 的 db_write = false）");
    }
    if !parsed.as_ref().is_some_and(|w| w.confirm) {
        return refuse(409, code::CONFIRM_REQUIRED, "用 root 改数据要带 confirm: true");
    }
    let sql = match sql_from(&req.body) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let out = run(site, &sql, true).await;
    sh.audit(req, "db.write", audit_args(sh, &sql, 4096, &out), None, Some(true), &out.state);
    let errors = out.statements.iter().filter(|s| s.status != "OK").count();
    let level = if out.state == db_state::OK && errors == 0 { LogLevel::Info } else { LogLevel::Warn };
    let outcome = if out.state == db_state::OK { format!("{} 条语句，{errors} 条报错", out.statements.len()) } else { format!("没执行（{}）", out.state) };
    sh.agent_log(level, format!("{}数据管理：写模式用 root 执行了一次，{outcome}", site.tag()));
    ok(&out)
}

/// 执行一段语句：只读账号（`write = false`）或 root。
async fn run(site: &Site, sql: &str, write: bool) -> DbQueryResult {
    let started = Instant::now();
    let base = DbQueryResult { mode: if write { db_mode::WRITE } else { db_mode::READ }.into(), ..DbQueryResult::fresh() };
    let mut out = if site.mock { db_mock::query(site, sql, write, base) } else { run_real(site, sql, write, base).await };
    out.elapsed_ms = started.elapsed().as_millis() as u64;
    out
}

async fn run_real(site: &Site, sql: &str, write: bool, base: DbQueryResult) -> DbQueryResult {
    let t = match db_access::target(site.root()) {
        Ok(t) => t,
        Err(e) => return base.mark(e.state(), e.reason()),
    };
    let timeout = Duration::from_secs(db_limits::QUERY_TIMEOUT_SECS);
    let reply = if write { db_access::rpc(&t, &Auth::Root, sql, Vec::new(), timeout).await } else { db_access::read_rpc(site.root(), &t, sql, Vec::new(), timeout).await };
    match reply {
        Err(e) => base.mark(e.state(), e.reason()),
        Ok(RpcReply::Error { message, .. }) => {
            let at = surreal_cbor::error_position(&message);
            DbQueryResult { error_line: at.map(|p| p.0), error_column: at.map(|p| p.1), ..base }.mark(parse_or_error(&message), message)
        }
        Ok(RpcReply::Statements(list)) => {
            let (statements, truncated) = statements_out(list);
            DbQueryResult { statements, truncated, ..base }
        }
    }
}

/// 库的逐条结果 → 答复里的逐条结果：每条最多 1000 行，整个答复最多 8 MB，超了的标 `truncated`。
pub(crate) fn statements_out(list: Vec<surreal_cbor::Statement>) -> (Vec<DbStatement>, bool) {
    let mut budget = db_limits::ANSWER_MAX_BYTES;
    let mut any = false;
    let out = list
        .into_iter()
        .map(|st| {
            if !st.ok {
                return DbStatement { status: "ERR".into(), time: st.time, result: Value::String(text_of(&st.result)), rows: None, truncated: false };
            }
            let (result, rows, truncated) = match &st.result {
                Cbor::Array(items) => {
                    let (rows, cut) = rows_within(items, db_limits::STATEMENT_ROWS_MAX, &mut budget);
                    let truncated = cut || items.len() > rows.len();
                    (Value::Array(rows), Some(items.len() as u64), truncated)
                }
                other => {
                    let v = surreal_cbor::to_json(other);
                    let size = serde_json::to_vec(&v).map_or(0, |b| b.len());
                    if size > budget {
                        (Value::Null, None, true)
                    } else {
                        budget -= size;
                        (v, None, false)
                    }
                }
            };
            any |= truncated;
            DbStatement { status: "OK".into(), time: st.time, result, rows, truncated }
        })
        .collect();
    (out, any)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_statement(result: Cbor) -> surreal_cbor::Statement {
        surreal_cbor::Statement { ok: true, time: "1ms".into(), result }
    }

    #[test]
    fn the_info_for_db_text_tells_the_table_kind() {
        let info = Cbor::Map(vec![(
            Cbor::Text("tables".into()),
            Cbor::Map(vec![
                (Cbor::Text("pe_owner".into()), Cbor::Text("DEFINE TABLE pe_owner TYPE RELATION IN pe OUT pe SCHEMALESS PERMISSIONS NONE".into())),
                (Cbor::Text("USER".into()), Cbor::Text("DEFINE TABLE USER TYPE ANY SCHEMALESS PERMISSIONS NONE".into())),
                (Cbor::Text("pe".into()), Cbor::Text("DEFINE TABLE pe TYPE NORMAL SCHEMALESS PERMISSIONS NONE".into())),
                (Cbor::Text("stats".into()), Cbor::Text("DEFINE TABLE stats TYPE ANY SCHEMALESS AS SELECT count() FROM pe GROUP ALL PERMISSIONS NONE".into())),
            ]),
        )]);
        let rows = table_rows(&info);
        let got: Vec<(&str, &str)> = rows.iter().map(|r| (r.name.as_str(), r.kind.as_str())).collect();
        assert_eq!(got, [("pe", "normal"), ("pe_owner", "relation"), ("stats", "view"), ("USER", "normal")], "按名字排（不分大小写）");
        assert!(table_rows(&Cbor::Null).is_empty());
    }

    #[test]
    fn the_records_statement_escapes_names_and_keeps_the_filter_in_parentheses() {
        let mut q = RecordsQuery { table: "pe".into(), start: 50, limit: 50, order: Some("a b".into()), desc: true, filter: Some("noun = 'SITE'".into()) };
        assert_eq!(
            records_sql(&q, true),
            "SELECT * FROM (SELECT id, ⟨a b⟩ FROM (SELECT id, ⟨a b⟩ FROM type::table($tb) WHERE (noun = 'SITE')) ORDER BY ⟨a b⟩ DESC, id ASC LIMIT $lim START $start).id;"
        );
        assert_eq!(records_sql(&q, false), "SELECT * FROM type::table($tb) WHERE (noun = 'SITE') LIMIT $lim START $start;");
        q.order = Some("name".into());
        q.filter = None;
        q.desc = false;
        assert_eq!(records_sql(&q, true), "SELECT * FROM type::table($tb) ORDER BY name ASC, id ASC LIMIT $lim START $start;");
    }

    #[test]
    fn a_filtered_sort_pages_over_a_subquery_and_sorting_by_id_needs_no_second_key() {
        let mut q = RecordsQuery {
            table: "pe".into(),
            start: 0,
            limit: 7,
            order: Some("name".into()),
            desc: false,
            filter: Some("dbnum = 8191 AND noun = 'USER'".into()),
        };
        assert_eq!(
            records_sql(&q, true),
            "SELECT * FROM (SELECT id, name FROM (SELECT id, name FROM type::table($tb) WHERE (dbnum = 8191 AND noun = 'USER')) ORDER BY name ASC, id ASC LIMIT $lim START $start).id;",
            "直接对表排序分页时，真库上这一页是 DRAFTADMIN…（按索引顺序截的），应为 ACCOM…"
        );
        q.order = Some("id".into());
        q.desc = true;
        assert_eq!(
            records_sql(&q, true),
            "SELECT * FROM (SELECT id FROM (SELECT id FROM type::table($tb) WHERE (dbnum = 8191 AND noun = 'USER')) ORDER BY id DESC LIMIT $lim START $start).id;"
        );
        q.filter = None;
        assert_eq!(records_sql(&q, true), "SELECT * FROM type::table($tb) ORDER BY id DESC LIMIT $lim START $start;");
        assert_eq!(records_sql(&q, false), "SELECT * FROM type::table($tb) LIMIT $lim START $start;");
    }

    #[test]
    fn a_filtered_count_counts_a_subquery_and_a_whole_table_count_stays_plain() {
        assert_eq!(count_sql(None), "SELECT count() AS count FROM type::table($tb) GROUP ALL;");
        assert_eq!(
            count_sql(Some("dbnum = 8191 AND noun = 'USER' AND name = 'NOBODY'")),
            "SELECT count() AS count FROM (SELECT id FROM type::table($tb) WHERE (dbnum = 8191 AND noun = 'USER' AND name = 'NOBODY')) GROUP ALL;",
            "直接对表 count() 时，真库上这句得 38（只算了库号和类型），实际 0 行"
        );
    }

    #[test]
    fn statements_are_cut_at_a_thousand_rows_and_errors_keep_their_text() {
        let many = Cbor::Array((0..1500).map(|i| Cbor::Int(i)).collect());
        let (out, any) = statements_out(vec![
            ok_statement(many),
            surreal_cbor::Statement { ok: false, time: "2ms".into(), result: Cbor::Text("IAM error: Not enough permissions to perform this action".into()) },
            ok_statement(Cbor::Array(Vec::new())),
            ok_statement(Cbor::Null),
        ]);
        assert!(any);
        assert_eq!((out[0].rows, out[0].truncated, out[0].result.as_array().map(Vec::len)), (Some(1500), true, Some(1000)));
        assert_eq!((out[1].status.as_str(), out[1].result.as_str()), ("ERR", Some("IAM error: Not enough permissions to perform this action")));
        assert_eq!((out[2].rows, out[2].truncated), (Some(0), false), "只读下不生效的 DELETE 就是这样的空结果");
        assert_eq!((out[3].rows, &out[3].result), (None, &Value::Null));
    }

    #[test]
    fn the_answer_size_budget_stops_further_rows() {
        let big = "x".repeat(1024 * 1024);
        let rows = Cbor::Array((0..12).map(|_| Cbor::Text(big.clone())).collect());
        let (out, any) = statements_out(vec![ok_statement(rows), ok_statement(Cbor::Text(big.clone()))]);
        assert!(any);
        let kept = out[0].result.as_array().unwrap().len();
        assert!((7..=8).contains(&kept), "8 MB 里放得下 7 到 8 行，实际 {kept}");
        assert!(out[0].truncated);
        assert!(out[1].truncated && out[1].result.is_null(), "预算用完了，后面的语句不给结果");
    }

    #[test]
    fn parse_errors_are_told_apart_from_other_errors() {
        assert_eq!(parse_or_error("There was a problem with the database: Parse error: Unexpected token"), db_state::PARSE_ERROR);
        assert_eq!(parse_or_error("Expected a record but cannot convert x into a record"), db_state::ERROR);
        assert_eq!(single(RpcReply::Statements(Vec::new())).unwrap_err().0, db_state::ERROR);
        assert_eq!(method_allow(&["v1", "db", "write"]), Some("POST"));
        assert_eq!(method_allow(&["v1", "db", "nope"]), None);
    }
}
