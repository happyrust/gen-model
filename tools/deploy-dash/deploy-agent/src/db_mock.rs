//! 模拟站点的 `/v1/db/*`（ADR-109）：内存里一个小样例库，答和真站点同一组路由，网页单测和走查用它。
//!
//! - 样例用 SurrealQL 写法写，读成和真库 `/rpc` 答复一样的值（记录链接、时间、小数、浮点、时长都有）。
//! - 查询只认几种语句：`INFO FOR DB`、`INFO FOR TABLE`、`SELECT … FROM …`、`RETURN`、`DELETE`、`UPDATE … CONTENT / MERGE`、
//!   `CREATE … CONTENT`；只读时写语句不报错也不生效（同真库的 VIEWER），`DEFINE` / `REMOVE` 报权限错；开头是
//!   认不得的词就是整段语法错误（带行列）。写模式下的写真改内存里的样例。

use crate::db_admin::{Answer, RecordsQuery, statements_out, table_kind};
use crate::proto::{DbCount, DbDefine, DbInfo, DbQueryResult, DbRecord, DbRecordsPage, DbStorageVersionCheck, DbStorageVersionStampResult, DbTable, DbTableInfo, DbTables, StorageVersionStatus, db_state};
use crate::server::Site;
use crate::surreal_cbor::{self, Cbor, Statement, parse_literal, to_json};

const TAG_RECORD: u64 = 8;
const TAG_NONE: u64 = 6;

struct MockTable {
    name: String,
    define: String,
    fields: Vec<DbDefine>,
    indexes: Vec<DbDefine>,
    rows: Vec<Cbor>,
}

/// 一个模拟站点的样例库。
pub struct MockDb {
    tables: Vec<MockTable>,
    next_id: u64,
}

fn lit(text: &str) -> Cbor {
    parse_literal(text).unwrap_or_else(|e| panic!("模拟样例写错了（{e}）：{text}"))
}

fn define(name: &str, define: &str) -> DbDefine {
    DbDefine { name: name.into(), define: define.into() }
}

impl MockDb {
    fn sample() -> Self {
        let nouns = ["SITE", "ZONE", "EQUI", "PIPE", "BRAN"];
        let mut pe: Vec<Cbor> = (0..36)
            .map(|i: usize| {
                lit(&format!(
                    "{{ id: pe:13292_{i}, name: \"/1RX-RM01-{i:02}\", noun: \"{noun}\", dbnum: {dbnum}, owner: pe:13292_{owner}, modified: d\"2026-11-{day:02}T0{hour}:17:13.500Z\", weight: {w}.50dec, scale: 1f, ratio: 0.{r}5, ttl: {h}h30m, tags: [\"pipe\", \"中文\"] }}",
                    noun = nouns[i % nouns.len()],
                    dbnum = if i % 3 == 0 { 8000 } else { 7997 },
                    owner = i / 2,
                    day = 10 + i % 15,
                    hour = i % 10,
                    w = 10 + i,
                    r = i % 10,
                    h = 1 + i % 5,
                ))
            })
            .collect();
        pe.push(lit("{ id: pe:⟨123⟩, name: \"/2RX\", noun: \"ZONE\", dbnum: 8000, big: 9007199254740993, note: \"键是纯数字的字符串，写法要括起来\" }"));
        let users = vec![
            lit("{ id: USER:24575_314, NAME: \"SYSTEM\", PASS: \"Mock-Pass-314\", PASEXT: \"mock-ext\", TEAM: TEAM:24575_2 }"),
            lit("{ id: USER:24575_315, NAME: \"DESIGNER\", PASS: \"Mock-Pass-315\", PASEXT: \"\", TEAM: TEAM:24575_3 }"),
            lit("{ id: USER:24575_316, NAME: \"审核员\", PASS: \"Mock-Pass-316\", PASEXT: \"\", TEAM: TEAM:24575_3 }"),
        ];
        let teams = vec![
            lit("{ id: TEAM:24575_2, NAME: \"MASTER\", USERS: [USER:24575_314] }"),
            lit("{ id: TEAM:24575_3, NAME: \"DESIGN\", USERS: [USER:24575_315, USER:24575_316] }"),
        ];
        let owners = (1..6).map(|i| lit(&format!("{{ id: pe_owner:[pe:13292_{i}, 0], in: pe:13292_{i}, out: pe:13292_{} }}", i / 2))).collect();
        let stats = nouns.iter().map(|n| lit(&format!("{{ id: pe_stats:[\"{n}\"], noun: \"{n}\", n: {} }}", 7 + n.len()))).collect();
        let table = |name: &str, define: &str, fields: Vec<DbDefine>, indexes: Vec<DbDefine>, rows: Vec<Cbor>| MockTable { name: name.into(), define: define.into(), fields, indexes, rows };
        MockDb {
            tables: vec![
                table("pe", "DEFINE TABLE pe TYPE ANY SCHEMALESS PERMISSIONS NONE", vec![define("dbnum", "DEFINE FIELD dbnum ON pe TYPE int PERMISSIONS FULL"), define("noun", "DEFINE FIELD noun ON pe TYPE string PERMISSIONS FULL")], vec![define("pe_noun", "DEFINE INDEX pe_noun ON pe FIELDS noun")], pe),
                table("pe_owner", "DEFINE TABLE pe_owner TYPE RELATION IN pe OUT pe SCHEMALESS PERMISSIONS NONE", Vec::new(), Vec::new(), owners),
                table("pe_stats", "DEFINE TABLE pe_stats TYPE ANY SCHEMALESS AS SELECT count() AS n, noun FROM pe GROUP BY noun PERMISSIONS NONE", Vec::new(), Vec::new(), stats),
                table("TEAM", "DEFINE TABLE TEAM TYPE ANY SCHEMALESS PERMISSIONS NONE", Vec::new(), Vec::new(), teams),
                table("USER", "DEFINE TABLE USER TYPE ANY SCHEMALESS PERMISSIONS NONE", Vec::new(), Vec::new(), users),
            ],
            next_id: 1,
        }
    }

    fn table(&self, name: &str) -> Option<&MockTable> {
        self.tables.iter().find(|t| t.name == name)
    }

    fn table_mut(&mut self, name: &str) -> Option<&mut MockTable> {
        self.tables.iter_mut().find(|t| t.name == name)
    }

    /// 按记录 ID 找一条：（表、在表里的位置）。
    fn find(&self, id: &Cbor) -> Option<(usize, usize)> {
        let tb = record_table(id)?;
        let ti = self.tables.iter().position(|t| t.name == tb)?;
        let ri = self.tables[ti].rows.iter().position(|r| field(r, "id") == Some(id))?;
        Some((ti, ri))
    }

    fn info_for_db(&self) -> Cbor {
        let tables = self.tables.iter().map(|t| (Cbor::Text(t.name.clone()), Cbor::Text(t.define.clone()))).collect();
        Cbor::Map(vec![(Cbor::Text("tables".into()), Cbor::Map(tables))])
    }
}

fn with_db<R>(site: &Site, f: impl FnOnce(&mut MockDb) -> R) -> R {
    let mut guard = site.db_mock.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(MockDb::sample))
}

fn migration_sample() -> MockDb {
    let mut db = MockDb::sample();
    for (name, count) in [("review_tasks", 401), ("datacenter_version", 3), ("parse_error", 2), ("inst_relate", 1), ("queue_control", 1)] {
        db.tables.push(MockTable {
            name: name.into(),
            define: format!("DEFINE TABLE {name} TYPE ANY SCHEMALESS PERMISSIONS NONE"),
            fields: vec![],
            indexes: vec![],
            rows: (1..=count).map(|i| lit(&format!("{{ id: {name}:{i}, seq: {i}, title: '模拟记录 {i}' }}"))).collect(),
        });
    }
    db
}

pub(crate) fn migration_catalogs(site: &Site) -> (crate::db_migration::catalog::Catalog, crate::db_migration::catalog::Catalog) {
    use crate::db_migration::catalog::{Catalog, Schema};
    fn catalog(db: &MockDb) -> Catalog {
        let mut out = Catalog::default();
        for t in &db.tables {
            let defs = |v: &[DbDefine]| v.iter().map(|d| (d.name.clone(), d.define.clone())).collect();
            out.tables.insert(t.name.clone(), Schema {
                name: t.name.clone(), kind: table_kind(&t.define).into(), inspected: true, plain: true,
                fields: defs(&t.fields), indexes: defs(&t.indexes), ..Default::default()
            });
            out.counts.insert(t.name.clone(), t.rows.len() as u64);
        }
        out
    }
    (catalog(&migration_sample()), with_db(site, |db| catalog(db)))
}

pub(crate) fn migration_rows(name: &str) -> Vec<Cbor> {
    migration_sample().tables.into_iter().find(|t| t.name == name).map(|t| t.rows).unwrap_or_default()
}

pub(crate) fn migration_batch(site: &Site, name: &str, rows: &[Cbor], replace: bool) -> u64 {
    with_db(site, |db| {
        if db.table(name).is_none() {
            db.tables.push(MockTable {
                name: name.into(), define: format!("DEFINE TABLE {name} TYPE ANY SCHEMALESS PERMISSIONS NONE"),
                fields: vec![], indexes: vec![], rows: vec![],
            });
        }
        let table = db.table_mut(name).unwrap();
        let mut existing = 0;
        for row in rows {
            if let Some(old) = table.rows.iter_mut().find(|old| field(old, "id") == field(row, "id")) {
                existing += 1;
                if replace { *old = row.clone(); }
            } else {
                table.rows.push(row.clone());
            }
        }
        existing
    })
}

fn field<'a>(row: &'a Cbor, name: &str) -> Option<&'a Cbor> {
    let Cbor::Map(m) = row else { return None };
    m.iter().find(|(k, _)| matches!(k, Cbor::Text(t) if t == name)).map(|(_, v)| v)
}

fn record_table(id: &Cbor) -> Option<&str> {
    match id {
        Cbor::Tag(TAG_RECORD, inner) => match inner.as_ref() {
            Cbor::Array(parts) => match parts.first() {
                Some(Cbor::Text(t)) => Some(t),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

fn none() -> Cbor {
    Cbor::Tag(TAG_NONE, Box::new(Cbor::Null))
}

// ───────────────────────── 过滤与排序 ─────────────────────────

enum Op {
    Eq,
    Ne,
    Contains,
}

/// 模拟数据只认「字段 = 值」「字段 != 值」「字段 CONTAINS 值」这三种过滤。
fn parse_filter(f: &str) -> Result<(String, Op, Cbor), String> {
    let f = f.trim();
    let (name_end, rest) = match f.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        Some(i) => (i, f[i..].trim_start()),
        None => return Err(String::new()),
    };
    let (op, value) = if let Some(v) = rest.strip_prefix("!=") {
        (Op::Ne, v)
    } else if let Some(v) = rest.strip_prefix("==").or_else(|| rest.strip_prefix('=')) {
        (Op::Eq, v)
    } else if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case("CONTAINS") {
        (Op::Contains, &rest[8..])
    } else {
        return Err(String::new());
    };
    let value = parse_literal(value.trim()).map_err(|e| e.to_string())?;
    Ok((f[..name_end].to_string(), op, value))
}

fn filter_error(f: &str) -> String {
    format!("Parse error（模拟数据）：只认「字段 = 值」「字段 != 值」「字段 CONTAINS 值」这三种过滤，认不出：{f}")
}

fn same(a: &Cbor, b: &Cbor) -> bool {
    match (a, b) {
        (Cbor::Int(x), Cbor::Float(y)) | (Cbor::Float(y), Cbor::Int(x)) => (*x as f64) == *y,
        _ => a == b,
    }
}

fn matches(row: &Cbor, filter: &(String, Op, Cbor)) -> bool {
    let (name, op, want) = filter;
    let got = field(row, name);
    match op {
        Op::Eq => got.is_some_and(|g| same(g, want)),
        Op::Ne => !got.is_some_and(|g| same(g, want)),
        Op::Contains => match (got, want) {
            (Some(Cbor::Text(g)), Cbor::Text(w)) => g.contains(w.as_str()),
            (Some(Cbor::Array(items)), w) => items.iter().any(|i| same(i, w)),
            _ => false,
        },
    }
}

/// 排序用的键：数字在前按大小，其余按写法；没有这个字段的排最前（同 NONE）。
fn sort_key(row: &Cbor, name: &str) -> (u8, f64, String) {
    match field(row, name) {
        None => (0, 0.0, String::new()),
        Some(Cbor::Int(i)) => (1, *i as f64, String::new()),
        Some(Cbor::Float(f)) => (1, *f, String::new()),
        Some(Cbor::Text(t)) => (2, 0.0, t.clone()),
        Some(other) => (3, 0.0, surreal_cbor::surql(other).unwrap_or_default()),
    }
}

fn select_rows<'a>(rows: &'a [Cbor], filter: Option<&(String, Op, Cbor)>) -> Vec<&'a Cbor> {
    rows.iter().filter(|r| filter.is_none_or(|f| matches(r, f))).collect()
}

// ───────────────────────── 各端点 ─────────────────────────

pub(crate) fn info(site: &Site, out: DbInfo) -> DbInfo {
    let tables = with_db(site, |db| db.tables.len() as u32);
    DbInfo { version: "surrealdb-2.1.4（模拟）".into(), ns: "1516".into(), db: "AvevaMarineSample".into(), viewer_ready: true, tables, ..out }
}

pub(crate) fn tables(site: &Site) -> DbTables {
    let mut tables: Vec<DbTable> = with_db(site, |db| db.tables.iter().map(|t| DbTable { name: t.name.clone(), kind: table_kind(&t.define).into(), define: t.define.clone() }).collect());
    tables.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name)));
    DbTables { tables, ..DbTables::fresh() }
}

pub(crate) fn table(site: &Site, name: &str) -> DbTableInfo {
    with_db(site, |db| match db.table(name) {
        Some(t) => DbTableInfo { name: name.into(), fields: t.fields.clone(), indexes: t.indexes.clone(), ..DbTableInfo::fresh() },
        None => DbTableInfo { name: name.into(), ..DbTableInfo::fresh() },
    })
}

pub(crate) fn records(site: &Site, q: &RecordsQuery, base: DbRecordsPage) -> DbRecordsPage {
    let filter = match q.filter.as_deref().map(parse_filter) {
        None => None,
        Some(Ok(f)) => Some(f),
        Some(Err(_)) => return base.mark(db_state::PARSE_ERROR, filter_error(q.filter.as_deref().unwrap_or(""))),
    };
    with_db(site, |db| {
        let Some(t) = db.table(&q.table) else { return base };
        let mut rows = select_rows(&t.rows, filter.as_ref());
        if let Some(col) = &q.order {
            rows.sort_by(|a, b| sort_key(a, col).partial_cmp(&sort_key(b, col)).unwrap_or(std::cmp::Ordering::Equal));
            if q.desc {
                rows.reverse();
            }
        }
        let start = usize::try_from(q.start).unwrap_or(usize::MAX).min(rows.len());
        let end = start.saturating_add(q.limit as usize).min(rows.len());
        DbRecordsPage { has_more: end < rows.len(), sorted: q.order.is_some(), rows: rows[start..end].iter().map(|r| to_json(r)).collect(), time: "0.1ms".into(), ..base }
    })
}

pub(crate) fn count(site: &Site, table: &str, filter: Option<&str>, base: DbCount) -> DbCount {
    let parsed = match filter.map(parse_filter) {
        None => None,
        Some(Ok(f)) => Some(f),
        Some(Err(_)) => return base.mark(db_state::PARSE_ERROR, filter_error(filter.unwrap_or(""))),
    };
    let n = with_db(site, |db| db.table(table).map_or(0, |t| select_rows(&t.rows, parsed.as_ref()).len()));
    DbCount { count: Some(n as u64), ..base }
}

pub(crate) fn record(site: &Site, id: &str, base: DbRecord) -> DbRecord {
    let parsed = parse_literal(id).ok().filter(|v| record_table(v).is_some());
    let Some(id_value) = parsed else {
        return base.mark(db_state::ERROR, format!("Expected a record but cannot convert {id} into a record"));
    };
    let record = with_db(site, |db| db.find(&id_value).map(|(ti, ri)| to_json(&db.tables[ti].rows[ri])));
    DbRecord { record, ..base }
}

// ───────────────────────── 查询 ─────────────────────────

/// 把一段语句按分号切开（字符串、`⟨…⟩`、括号里的分号不算），带上每条在原文里的起点。
fn split_statements(sql: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    let mut chars = sql.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some(q), '\\') if q != '⟨' => {
                chars.next();
            }
            (Some('⟨'), '\\') => {
                chars.next();
            }
            (Some('⟨'), '⟩') => quote = None,
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '⟨') => quote = Some(c),
            (None, '{' | '[' | '(') => depth += 1,
            (None, '}' | ']' | ')') => depth -= 1,
            (None, ';') if depth <= 0 => {
                out.push((start, &sql[start..i]));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push((start, &sql[start..]));
    out.into_iter()
        .filter_map(|(at, s)| {
            let lead = s.len() - s.trim_start().len();
            let s = s.trim();
            (!s.is_empty()).then_some((at + lead, s))
        })
        .collect()
}

fn first_word(s: &str) -> String {
    s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap_or("").to_ascii_uppercase()
}

/// 模仿库的语法错误文字：带 ` --> [行:列]` 和插入符。
fn parse_error_text(sql: &str, at: usize, word: &str) -> (String, u32, u32) {
    let before = &sql[..at];
    let line = before.matches('\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let col = sql[line_start..at].chars().count() as u32 + 1;
    let line_text = sql[line_start..].lines().next().unwrap_or("");
    let carets = "^".repeat(word.chars().count().max(1));
    let pad = " ".repeat(col as usize - 1);
    (format!("There was a problem with the database: Parse error: Unexpected token `{word}`（模拟数据）\n --> [{line}:{col}]\n  |\n{line} | {line_text}\n  | {pad}{carets} \n"), line, col)
}

const KNOWN: [&str; 22] = [
    "SELECT", "INFO", "RETURN", "DELETE", "UPDATE", "CREATE", "UPSERT", "INSERT", "RELATE", "DEFINE", "REMOVE", "LET", "BEGIN", "COMMIT", "CANCEL", "IF", "FOR", "LIVE", "KILL", "SLEEP", "USE", "ALTER",
];

pub(crate) fn query(site: &Site, sql: &str, write: bool, base: DbQueryResult) -> DbQueryResult {
    let parts = split_statements(sql);
    for (at, s) in &parts {
        let word = first_word(s);
        if !KNOWN.contains(&word.as_str()) {
            let shown = s.split_whitespace().next().unwrap_or(s);
            let (text, line, col) = parse_error_text(sql, *at, shown);
            return DbQueryResult { error_line: Some(line), error_column: Some(col), ..base }.mark(db_state::PARSE_ERROR, text);
        }
    }
    let results = with_db(site, |db| parts.iter().map(|(_, s)| statement(db, s, write)).collect::<Vec<_>>());
    let (statements, truncated) = statements_out(results);
    DbQueryResult { statements, truncated, ..base }
}

fn ok(result: Cbor) -> Statement {
    Statement { ok: true, time: "0.1ms".into(), result }
}

fn fail(message: impl Into<String>) -> Statement {
    Statement { ok: false, time: "0.1ms".into(), result: Cbor::Text(message.into()) }
}

fn after<'a>(s: &'a str, word: &str) -> &'a str {
    s[word.len()..].trim()
}

/// 不分大小写地找一个关键字（前后是空白或头尾），返回它的位置。
fn keyword_at(s: &str, word: &str) -> Option<usize> {
    let up = s.to_ascii_uppercase();
    let mut from = 0;
    while let Some(i) = up[from..].find(word) {
        let at = from + i;
        let before_ok = at == 0 || up.as_bytes()[at - 1].is_ascii_whitespace();
        let end = at + word.len();
        let after_ok = end == up.len() || up.as_bytes()[end].is_ascii_whitespace();
        if before_ok && after_ok {
            return Some(at);
        }
        from = at + word.len();
    }
    None
}

fn statement(db: &mut MockDb, s: &str, write: bool) -> Statement {
    let word = first_word(s);
    match word.as_str() {
        "INFO" => {
            let rest = after(s, "INFO");
            let up = rest.to_ascii_uppercase();
            if up.starts_with("FOR DB") {
                ok(db.info_for_db())
            } else if up.starts_with("FOR TABLE") {
                let name = rest["FOR TABLE".len()..].trim();
                let name = name.trim_start_matches('⟨').trim_end_matches('⟩');
                let (fields, indexes) = db.table(name).map(|t| (t.fields.clone(), t.indexes.clone())).unwrap_or_default();
                let as_map = |list: Vec<crate::proto::DbDefine>| Cbor::Map(list.into_iter().map(|d| (Cbor::Text(d.name), Cbor::Text(d.define))).collect());
                ok(Cbor::Map(vec![(Cbor::Text("fields".into()), as_map(fields)), (Cbor::Text("indexes".into()), as_map(indexes))]))
            } else {
                fail("模拟数据只认 INFO FOR DB 和 INFO FOR TABLE")
            }
        }
        "RETURN" => match parse_literal(after(s, "RETURN")) {
            Ok(v) => ok(v),
            Err(e) => fail(format!("模拟数据认不出要返回的值：{e}")),
        },
        "SELECT" => select(db, s),
        "DELETE" => {
            let ids: Vec<Cbor> = match split_list(after(s, "DELETE")) {
                Ok(ids) => ids,
                Err(e) => return fail(e),
            };
            if write {
                for id in &ids {
                    if let Some((ti, ri)) = db.find(id) {
                        db.tables[ti].rows.remove(ri);
                    }
                }
            }
            ok(Cbor::Array(Vec::new()))
        }
        "UPDATE" => update(db, after(s, "UPDATE"), write),
        "CREATE" => create(db, after(s, "CREATE"), write),
        "DEFINE" | "REMOVE" if !write => fail("IAM error: Not enough permissions to perform this action"),
        "DEFINE" | "REMOVE" => ok(Cbor::Null),
        _ => fail("模拟数据不认这条语句（真站点上会照常执行）"),
    }
}

/// 逗号隔开的几个记录 ID。
fn split_list(text: &str) -> Result<Vec<Cbor>, String> {
    let wrapped = format!("[{text}]");
    match parse_literal(&wrapped) {
        Ok(Cbor::Array(items)) if !items.is_empty() && items.iter().all(|i| record_table(i).is_some()) => Ok(items),
        _ => Err(format!("模拟数据只认「DELETE 记录 ID, 记录 ID」：{text}")),
    }
}

fn select(db: &MockDb, s: &str) -> Statement {
    let Some(from) = keyword_at(s, "FROM") else { return fail("模拟数据只认 SELECT … FROM …") };
    let projection = s["SELECT".len()..from].trim().to_ascii_lowercase();
    let mut rest = s[from + 4..].trim();
    let only = rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("ONLY") && rest[4..].starts_with(char::is_whitespace);
    if only {
        rest = rest[4..].trim();
    }
    let clause_at = ["WHERE", "ORDER", "LIMIT", "START", "GROUP"].iter().filter_map(|w| keyword_at(rest, w)).min().unwrap_or(rest.len());
    let target = rest[..clause_at].trim();
    let clauses = &rest[clause_at..];
    let number_after = |w: &str| keyword_at(clauses, w).and_then(|i| clauses[i + w.len()..].split_whitespace().next()).and_then(|n| n.parse::<usize>().ok());
    let limit = number_after("LIMIT");
    let start = number_after("START").unwrap_or(0);

    let rows: Vec<Cbor> = if target.contains(':') {
        match parse_literal(target) {
            Ok(id) if record_table(&id).is_some() => db.find(&id).map(|(ti, ri)| vec![db.tables[ti].rows[ri].clone()]).unwrap_or_default(),
            _ => return fail(format!("模拟数据认不出要查的记录：{target}")),
        }
    } else {
        let name = target.trim_start_matches('⟨').trim_end_matches('⟩');
        let filter = match keyword_at(clauses, "WHERE") {
            None => None,
            Some(i) => {
                let text = &clauses[i + 5..];
                let end = ["ORDER", "LIMIT", "START", "GROUP"].iter().filter_map(|w| keyword_at(text, w)).min().unwrap_or(text.len());
                match parse_filter(text[..end].trim().trim_start_matches('(').trim_end_matches(')')) {
                    Ok(f) => Some(f),
                    Err(_) => return fail(filter_error(text[..end].trim())),
                }
            }
        };
        db.table(name).map(|t| select_rows(&t.rows, filter.as_ref()).into_iter().cloned().collect()).unwrap_or_default()
    };
    if projection.starts_with("count()") {
        return ok(Cbor::Array(vec![Cbor::Map(vec![(Cbor::Text("count".into()), Cbor::Int(rows.len() as i128))])]));
    }
    if only {
        return ok(rows.into_iter().next().unwrap_or_else(none));
    }
    let page: Vec<Cbor> = rows.into_iter().skip(start).take(limit.unwrap_or(usize::MAX)).collect();
    ok(Cbor::Array(page))
}

/// `<目标> CONTENT <对象>` 或 `<目标> MERGE <对象>`。
fn target_and_body(text: &str) -> Result<(Cbor, bool, Cbor), String> {
    let (at, merge) = match (keyword_at(text, "CONTENT"), keyword_at(text, "MERGE")) {
        (Some(i), _) => (i, false),
        (None, Some(i)) => (i, true),
        _ => return Err("模拟数据只认 … CONTENT { … } 和 … MERGE { … }".into()),
    };
    let target = text[..at].trim();
    let body_text = text[at + if merge { 5 } else { 7 }..].trim();
    let body = parse_literal(body_text).map_err(|e| format!("模拟数据认不出要写的内容：{e}"))?;
    if !matches!(body, Cbor::Map(_)) {
        return Err("要写的内容得是一个对象".into());
    }
    let target = if target.contains(':') {
        parse_literal(target).map_err(|e| format!("模拟数据认不出记录 ID：{e}"))?
    } else {
        Cbor::Text(target.trim_start_matches('⟨').trim_end_matches('⟩').to_string())
    };
    Ok((target, merge, body))
}

/// 把 `id` 放进对象里（替掉里面已有的），键保持有序。
fn with_id(body: Cbor, id: &Cbor) -> Cbor {
    let Cbor::Map(mut m) = body else { return body };
    m.retain(|(k, _)| !matches!(k, Cbor::Text(t) if t == "id"));
    m.push((Cbor::Text("id".into()), id.clone()));
    m.sort_by(|a, b| key(&a.0).cmp(key(&b.0)));
    Cbor::Map(m)
}

fn key(k: &Cbor) -> &str {
    if let Cbor::Text(t) = k { t } else { "" }
}

fn update(db: &mut MockDb, text: &str, write: bool) -> Statement {
    let (target, merge, body) = match target_and_body(text) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    if record_table(&target).is_none() {
        return fail("模拟数据只认 UPDATE <记录 ID> …");
    }
    if !write {
        return ok(Cbor::Array(Vec::new()));
    }
    let Some((ti, ri)) = db.find(&target) else { return ok(Cbor::Array(Vec::new())) };
    let next = if merge {
        let Cbor::Map(mut current) = db.tables[ti].rows[ri].clone() else { return fail("记录不是对象") };
        if let Cbor::Map(changes) = body {
            for (k, v) in changes {
                current.retain(|(ck, _)| ck != &k);
                current.push((k, v));
            }
        }
        with_id(Cbor::Map(current), &target)
    } else {
        with_id(body, &target)
    };
    db.tables[ti].rows[ri] = next.clone();
    ok(Cbor::Array(vec![next]))
}

fn create(db: &mut MockDb, text: &str, write: bool) -> Statement {
    let (target, _, body) = match target_and_body(text) {
        Ok(x) => x,
        Err(e) => return fail(e),
    };
    if !write {
        return ok(Cbor::Array(Vec::new()));
    }
    let id = match &target {
        Cbor::Text(table) => {
            let n = db.next_id;
            db.next_id += 1;
            Cbor::Tag(TAG_RECORD, Box::new(Cbor::Array(vec![Cbor::Text(table.clone()), Cbor::Text(format!("mock{n}"))])))
        }
        other => other.clone(),
    };
    if db.find(&id).is_some() {
        return fail(format!("Database record `{}` already exists", surreal_cbor::surql(&id).unwrap_or_default()));
    }
    let Some(table) = record_table(&id).map(str::to_string) else { return fail("记录 ID 认不出来") };
    let row = with_id(body, &id);
    if let Some(t) = db.table_mut(&table) {
        t.rows.push(row.clone());
    } else {
        db.tables.push(MockTable { define: format!("DEFINE TABLE {} TYPE ANY SCHEMALESS PERMISSIONS NONE", surreal_cbor::table_ident(&table)), name: table, fields: Vec::new(), indexes: Vec::new(), rows: vec![row.clone()] });
    }
    ok(Cbor::Array(vec![row]))
}

const STORAGE_VERSION_TABLE: &str = "storage_version";
const STORAGE_VERSION_KEY: &str = "current";

fn storage_version_record_id() -> Cbor {
    Cbor::Tag(TAG_RECORD, Box::new(Cbor::Array(vec![Cbor::Text(STORAGE_VERSION_TABLE.into()), Cbor::Text(STORAGE_VERSION_KEY.into())])))
}

enum MockVersionField {
    Missing,
    Valid(u32),
    Corrupted(String),
}

fn cbor_version_field(row: &Cbor) -> MockVersionField {
    match field(row, "version") {
        None | Some(Cbor::Null | Cbor::Undefined | Cbor::Tag(TAG_NONE, _)) => MockVersionField::Missing,
        Some(Cbor::Int(n)) => u32::try_from(*n).map_or_else(|_| MockVersionField::Corrupted(format!("数值 {n} 超出范围")), MockVersionField::Valid),
        Some(other) => MockVersionField::Corrupted(format!("{other:?}")),
    }
}

fn cbor_u32(row: &Cbor, key: &str) -> Option<u32> {
    match field(row, key) {
        Some(Cbor::Int(n)) => u32::try_from(*n).ok(),
        _ => None,
    }
}

fn cbor_text(row: &Cbor, key: &str) -> Option<String> {
    match field(row, key) {
        Some(Cbor::Text(s)) => Some(s.clone()),
        _ => None,
    }
}

fn storage_version_check_on(db: &MockDb, expected: u32) -> DbStorageVersionCheck {
    let mut out = DbStorageVersionCheck {
        expected,
        addr: "127.0.0.1:8009".into(),
        ns: "1516".into(),
        db: "MockProject".into(),
        ..DbStorageVersionCheck::fresh()
    };
    let id = storage_version_record_id();
    let row = db.find(&id).map(|(ti, ri)| &db.tables[ti].rows[ri]);
    let has_pe = db.table("pe").is_some_and(|t| !t.rows.is_empty());
    let ver = row.map_or(MockVersionField::Missing, cbor_version_field);
    out.schema_version = row.and_then(|r| cbor_u32(r, "schema_version"));
    out.shape = row.and_then(|r| cbor_text(r, "shape"));
    out.rebuild = row.and_then(|r| cbor_text(r, "rebuild"));
    match ver {
        MockVersionField::Valid(v) if v == expected => {
            out.stored = Some(v);
            out.status = StorageVersionStatus::Matched;
        }
        MockVersionField::Valid(v) => {
            out.stored = Some(v);
            out.status = StorageVersionStatus::Mismatch;
        }
        MockVersionField::Corrupted(detail) => {
            out.stored = None;
            out.status = StorageVersionStatus::Mismatch;
            out.reason = format!("库里 storage_version:current.version 格式异常（{detail}），无法确认兼容版本；请切换配置或在确认后强制写入");
        }
        MockVersionField::Missing if !has_pe => {
            out.stored = None;
            out.status = StorageVersionStatus::Missing;
        }
        MockVersionField::Missing => {
            out.stored = None;
            out.status = StorageVersionStatus::Mismatch;
            out.reason = "库内已有模型数据（pe 表非空）但缺少 storage_version:current.version，疑似未迁移的旧库；请切换配置，或在确认数据兼容后强制写入".into();
        }
    }
    out
}

pub(crate) fn storage_version_check(site: &Site, expected: u32) -> DbStorageVersionCheck {
    with_db(site, |db| storage_version_check_on(db, expected))
}

fn storage_version_stamp_on(
    db: &mut MockDb,
    expected: u32,
    shape: &str,
    rebuild: &str,
    force: bool,
) -> Result<DbStorageVersionStampResult, (u16, &'static str, String)> {
    let id = storage_version_record_id();
    let found = db.find(&id);
    let has_pe = db.table("pe").is_some_and(|t| !t.rows.is_empty());
    let ver = found.map_or(MockVersionField::Missing, |(ti, ri)| cbor_version_field(&db.tables[ti].rows[ri]));
    let previous = match ver {
        MockVersionField::Valid(v) => Some(v),
        _ => None,
    };
    let base = DbStorageVersionStampResult {
        previous,
        current: expected,
        addr: "127.0.0.1:8009".into(),
        ns: "1516".into(),
        db: "MockProject".into(),
        ..DbStorageVersionStampResult::fresh()
    };
    if !force {
        match ver {
            MockVersionField::Valid(prev) if prev == expected => {
                return Ok(DbStorageVersionStampResult { written: false, forced: false, ..base });
            }
            MockVersionField::Valid(prev) => {
                return Err((
                    409,
                    crate::proto::error_code::VERSION_MISMATCH,
                    format!("库里的存储版本是 v{prev}，当前后端期望 v{expected}：若确认继续请强制写入，否则请取消并切换配置"),
                ));
            }
            MockVersionField::Corrupted(_) => {
                return Err((
                    409,
                    crate::proto::error_code::VERSION_MISMATCH,
                    format!("库里的存储版本格式异常，当前后端期望 v{expected}：若确认继续请强制写入，否则请取消并切换配置"),
                ));
            }
            MockVersionField::Missing if has_pe => {
                return Err((
                    409,
                    crate::proto::error_code::VERSION_MISMATCH,
                    "库内已有模型数据（pe 表非空）但缺少 storage_version:current.version，禁止静默写入：若确认继续请强制写入，否则请取消并切换配置".into(),
                ));
            }
            MockVersionField::Missing => {}
        }
    }
    let patch = [
        ("version", Cbor::Int(i128::from(expected))),
        ("shape", Cbor::Text(shape.to_string())),
        ("rebuild", Cbor::Text(rebuild.to_string())),
    ];
    if let Some((ti, ri)) = found {
        if let Cbor::Map(ref mut entries) = db.tables[ti].rows[ri] {
            for (k, v) in patch {
                if let Some((_, existing)) = entries.iter_mut().find(|(ek, _)| matches!(ek, Cbor::Text(t) if t == k)) {
                    *existing = v;
                } else {
                    entries.push((Cbor::Text(k.into()), v));
                }
            }
        }
    } else {
        let mut entries = vec![(Cbor::Text("id".into()), id)];
        for (k, v) in patch {
            entries.push((Cbor::Text(k.into()), v));
        }
        let row = Cbor::Map(entries);
        if let Some(tb) = db.table_mut(STORAGE_VERSION_TABLE) {
            tb.rows.push(row);
        } else {
            db.tables.push(MockTable {
                define: format!("DEFINE TABLE {STORAGE_VERSION_TABLE} TYPE ANY SCHEMALESS PERMISSIONS NONE"),
                name: STORAGE_VERSION_TABLE.into(),
                fields: Vec::new(),
                indexes: Vec::new(),
                rows: vec![row],
            });
        }
    }
    Ok(DbStorageVersionStampResult { written: true, forced: force, ..base })
}

pub(crate) fn storage_version_stamp(
    site: &Site,
    expected: u32,
    shape: &str,
    rebuild: &str,
    force: bool,
) -> Result<DbStorageVersionStampResult, (u16, &'static str, String)> {
    with_db(site, |db| storage_version_stamp_on(db, expected, shape, rebuild, force))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(db: &mut MockDb, sql: &str, write: bool) -> Vec<Statement> {
        split_statements(sql).iter().map(|(_, s)| statement(db, s, write)).collect()
    }

    #[test]
    fn the_sample_has_typed_values_and_every_kind_of_table() {
        let db = MockDb::sample();
        let pe = db.table("pe").unwrap();
        assert_eq!(pe.rows.len(), 37);
        let j = to_json(&pe.rows[1]);
        assert_eq!((j["owner"]["q"].as_str(), j["scale"]["q"].as_str(), j["weight"]["v"].as_str()), (Some("pe:13292_0"), Some("1f"), Some("11.50")));
        let kinds: Vec<&str> = db.tables.iter().map(|t| table_kind(&t.define)).collect();
        assert!(kinds.contains(&"relation") && kinds.contains(&"view") && kinds.contains(&"normal"));
    }

    #[test]
    fn statements_split_on_semicolons_outside_strings_and_brackets() {
        let parts = split_statements("RETURN \"a;b\";\n  RETURN { a: \"x;y\" }; RETURN pe:⟨a;b⟩ ;; ");
        let texts: Vec<&str> = parts.iter().map(|(_, s)| *s).collect();
        assert_eq!(texts, ["RETURN \"a;b\"", "RETURN { a: \"x;y\" }", "RETURN pe:⟨a;b⟩"]);
        assert_eq!(parts[1].0, 16, "起点跳过前面的空白");
    }

    #[test]
    fn read_only_writes_change_nothing_and_definitions_are_refused() {
        let mut db = MockDb::sample();
        let out = run(&mut db, "DELETE pe:13292_0; DEFINE TABLE sneaky; UPDATE pe:13292_1 CONTENT { name: \"x\" }", false);
        assert!(out[0].ok && out[0].result == Cbor::Array(Vec::new()));
        assert_eq!(out[1].result, Cbor::Text("IAM error: Not enough permissions to perform this action".into()));
        assert!(out[2].ok);
        assert_eq!(db.table("pe").unwrap().rows.len(), 37, "只读下什么都没变");
        assert!(db.table("sneaky").is_none());
    }

    #[test]
    fn write_mode_updates_keep_types_and_deletes_remove() {
        let mut db = MockDb::sample();
        let out = run(&mut db, "UPDATE pe:13292_1 CONTENT { name: \"改过\", owner: pe:13292_0, modified: d\"2026-11-26T06:17:13.500Z\" }; DELETE pe:13292_2, pe:13292_3", true);
        assert!(out.iter().all(|s| s.ok), "{out:?}");
        let row = to_json(&db.table("pe").unwrap().rows[1]);
        assert_eq!((row["name"].as_str(), row["owner"]["$surreal"].as_str(), row["id"]["q"].as_str()), (Some("改过"), Some("record"), Some("pe:13292_1")));
        assert!(row.get("noun").is_none(), "CONTENT 是整条换掉");
        assert_eq!(db.table("pe").unwrap().rows.len(), 35);

        let out = run(&mut db, "UPDATE pe:13292_4 MERGE { noun: \"PIPE\" }; CREATE dash_write_check CONTENT { v: 1.5dec }", true);
        let merged = to_json(&db.table("pe").unwrap().rows[2]);
        assert_eq!((merged["noun"].as_str(), merged["dbnum"].as_i64()), (Some("PIPE"), Some(7997)), "MERGE 只改给的字段");
        assert!(out[1].ok);
        assert_eq!(db.table("dash_write_check").unwrap().rows.len(), 1, "写到还没有的表就建表");
    }

    #[test]
    fn select_supports_records_tables_counts_filters_and_paging() {
        let mut db = MockDb::sample();
        let out = run(&mut db, "SELECT * FROM pe:13292_5; SELECT * FROM ONLY pe:nothing; SELECT count() AS count FROM pe WHERE noun = \"SITE\" GROUP ALL; SELECT * FROM pe LIMIT 5 START 30", false);
        assert_eq!(out[0].result, Cbor::Array(vec![db.table("pe").unwrap().rows[5].clone()]));
        assert_eq!(out[1].result, none());
        assert_eq!(out[2].result, Cbor::Array(vec![Cbor::Map(vec![(Cbor::Text("count".into()), Cbor::Int(8))])]));
        assert!(matches!(&out[3].result, Cbor::Array(a) if a.len() == 5));
        assert!(parse_filter("noun LIKE 'x'").is_err());
        assert!(parse_filter("tags CONTAINS \"中文\"").is_ok());
    }

    #[test]
    fn an_unknown_word_is_a_parse_error_at_its_line_and_column() {
        let (text, line, col) = parse_error_text("SELECT 1;\n  SELEC nope;", 12, "SELEC");
        assert_eq!((line, col), (2, 3));
        assert_eq!(surreal_cbor::error_position(&text), Some((2, 3)));
        assert!(text.contains("  | ") && text.contains("^^^^^"));
    }

    #[test]
    fn storage_version_blocks_legacy_non_empty_pe_and_allows_empty_db() {
        let mut db = MockDb::sample();

        let legacy = storage_version_check_on(&db, 1);
        assert_eq!((legacy.status, legacy.stored), (StorageVersionStatus::Mismatch, None));
        assert!(legacy.reason.contains("pe 表非空"));
        let err = storage_version_stamp_on(&mut db, 1, "s", "r", false).unwrap_err();
        assert_eq!((err.0, err.1), (409, crate::proto::error_code::VERSION_MISMATCH));

        db.table_mut("pe").unwrap().rows.clear();
        let fresh = storage_version_check_on(&db, 1);
        assert_eq!((fresh.status, fresh.stored), (StorageVersionStatus::Missing, None));
        let ok = storage_version_stamp_on(&mut db, 1, "s", "r", false).unwrap();
        assert_eq!((ok.written, ok.forced, ok.previous, ok.current), (true, false, None, 1));
    }
}
