use surrealdb::{Surreal, engine::any::Any};

use crate::statement_check::estimate_write_rows;
use crate::surreal_exec::execute_surreal_checked_on;
use crate::tx_limits::DataTxLimits;

fn write_rows(sql: &str) -> anyhow::Result<u64> {
    use surrealdb::sql::statements::IfelseStatement;
    use surrealdb::sql::{Data, Entry, Statement, Value};

    fn branches(branch: &IfelseStatement) -> u64 {
        branch
            .exprs
            .iter()
            .map(|(_, body)| body)
            .chain(branch.close.iter())
            .map(|body| {
                let Value::Block(block) = body else {
                    return 0;
                };
                block
                    .iter()
                    .map(|entry| match entry {
                        Entry::Create(write) => write.what.len() as u64,
                        Entry::Upsert(write) => write.what.len() as u64,
                        Entry::Update(write) => write.what.len().max(1) as u64,
                        Entry::Delete(write) => write.what.len().max(1) as u64,
                        Entry::Insert(write) => match &write.data {
                            Data::ValuesExpression(rows) => rows.len() as u64,
                            Data::SingleExpression(Value::Array(rows)) => rows.len() as u64,
                            _ => 1,
                        },
                        Entry::Ifelse(nested) => branches(nested),
                        _ => 0,
                    })
                    .sum::<u64>()
            })
            .sum()
    }
    let mut count = estimate_write_rows(sql)?;
    for statement in surrealdb::sql::parse(sql)?.iter() {
        if let Statement::Ifelse(branch) = statement {
            count += branches(branch);
        }
    }
    Ok(count)
}

fn batch_rows(_ids: &[String], writes: &str) -> anyhow::Result<u64> {
    write_rows(writes)
}

pub async fn retire_event_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    execute_surreal_checked_on(
        db,
        "REMOVE EVENT IF EXISTS update_dbnum_event ON pe;",
        "retire PE statistics event",
    )
    .await
}

pub async fn require_no_event_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    let mut response = db.query("INFO FOR TABLE pe;").await?.check()?;
    let info: Option<serde_json::Value> = response.take(0)?;
    anyhow::ensure!(
        info.as_ref()
            .and_then(|v| v.get("events"))
            .and_then(|v| v.get("update_dbnum_event"))
            .is_none(),
        "update_dbnum_event was reinstalled; stop the legacy writer and retire the event before writing PE"
    );
    Ok(())
}

fn render(_dbnum: u32, ids: &[String], writes: &str) -> anyhow::Result<String> {
    for id in ids {
        let (a, b) = id
            .split_once('_')
            .ok_or_else(|| anyhow::anyhow!("invalid PE id {id}"))?;
        let ref0: u32 = a.parse()?;
        let ref1: u32 = b.parse()?;
        anyhow::ensure!(*id == format!("{ref0}_{ref1}"), "noncanonical PE id {id}");
    }
    if writes.trim_end().ends_with(';') {
        Ok(writes.to_string())
    } else {
        Ok(format!("{writes};"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxSize {
    pub bytes: usize,
    pub rows: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExceedsTxLimits {
    pub bytes: usize,
    pub rows: Option<u64>,
    pub limits: DataTxLimits,
}

impl std::fmt::Display for ExceedsTxLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.rows {
            None => write!(
                f,
                "PE write transaction exceeds the byte limit: {} bytes > {}",
                self.bytes, self.limits.max_bytes
            ),
            Some(rows) => write!(
                f,
                "PE write transaction exceeds the write-row limit: {rows} write rows > {} ({} bytes)",
                self.limits.max_write_rows, self.bytes
            ),
        }
    }
}

impl std::error::Error for ExceedsTxLimits {}

pub fn transaction_with_limits(
    dbnum: u32,
    ids: &[String],
    writes: &str,
    limits: DataTxLimits,
) -> anyhow::Result<String> {
    let sql = format!(
        "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        render(dbnum, ids, writes)?
    );
    if sql.len() > limits.max_bytes {
        return Err(anyhow::Error::new(ExceedsTxLimits {
            bytes: sql.len(),
            rows: None,
            limits,
        }));
    }
    let rows = batch_rows(ids, writes)?;
    if rows > limits.max_write_rows {
        return Err(anyhow::Error::new(ExceedsTxLimits {
            bytes: sql.len(),
            rows: Some(rows),
            limits,
        }));
    }
    Ok(sql)
}

pub fn transaction_with_known_rows(
    dbnum: u32,
    ids: &[String],
    writes: &str,
    rows: u64,
    limits: DataTxLimits,
) -> anyhow::Result<String> {
    let sql = format!(
        "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        render(dbnum, ids, writes)?
    );
    if sql.len() > limits.max_bytes {
        return Err(anyhow::Error::new(ExceedsTxLimits {
            bytes: sql.len(),
            rows: None,
            limits,
        }));
    }
    if rows > limits.max_write_rows {
        return Err(anyhow::Error::new(ExceedsTxLimits {
            bytes: sql.len(),
            rows: Some(rows),
            limits,
        }));
    }
    Ok(sql)
}

pub fn measure(dbnum: u32, ids: &[String], writes: &str) -> anyhow::Result<TxSize> {
    let sql = format!(
        "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        render(dbnum, ids, writes)?
    );
    Ok(TxSize {
        bytes: sql.len(),
        rows: batch_rows(ids, writes)?,
    })
}

pub fn batches_with_limits(
    dbnum: u32,
    entries: &[(Option<String>, String)],
    limits: DataTxLimits,
) -> anyhow::Result<Vec<String>> {
    fn append(
        dbnum: u32,
        entries: &[(Option<String>, String)],
        limits: DataTxLimits,
        out: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let ids = entries
            .iter()
            .filter_map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        let writes = entries
            .iter()
            .map(|(_, sql)| sql.as_str())
            .collect::<Vec<_>>()
            .join(";\n");
        let sql = format!(
            "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
            render(dbnum, &ids, &writes)?
        );
        let fits = sql.len() <= limits.max_bytes && batch_rows(&ids, &writes)? <= limits.max_write_rows;
        if !fits && entries.len() > 1 {
            let middle = entries.len() / 2;
            append(dbnum, &entries[..middle], limits, out)?;
            append(dbnum, &entries[middle..], limits, out)?;
        } else {
            anyhow::ensure!(
                fits,
                "single PE replacement exceeds the data transaction limits: {} bytes (limits: {} bytes / {} write rows)",
                sql.len(),
                limits.max_bytes,
                limits.max_write_rows
            );
            out.push(sql);
        }
        Ok(())
    }
    let mut out = Vec::new();
    for chunk in entries.chunks(limits.elements.max(1)) {
        append(dbnum, chunk, limits, &mut out)?;
    }
    Ok(out)
}

pub async fn execute_on(db: &Surreal<Any>, sql: &str) -> anyhow::Result<()> {
    execute_surreal_checked_on(db, sql, "PE batch").await
}

pub fn insert_ignore_batches_with_limits(
    dbnum: u32,
    rows: &[(String, String)],
    limits: DataTxLimits,
) -> anyhow::Result<Vec<String>> {
    fn append(
        dbnum: u32,
        rows: &[(String, String)],
        limits: DataTxLimits,
        out: &mut Vec<String>,
    ) -> anyhow::Result<()> {
        let ids = rows.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let writes = format!(
            "INSERT IGNORE INTO pe [{}];",
            rows.iter()
                .map(|(_, row)| row.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        match transaction_with_limits(dbnum, &ids, &writes, limits) {
            Ok(sql) => out.push(sql),
            Err(_) if rows.len() > 1 => {
                let middle = rows.len() / 2;
                append(dbnum, &rows[..middle], limits, out)?;
                append(dbnum, &rows[middle..], limits, out)?;
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }
    let mut out = Vec::new();
    for chunk in rows.chunks(limits.elements.max(1)) {
        append(dbnum, chunk, limits, &mut out)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn database(label: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("pe_batch").use_db(label).await.unwrap();
        db
    }

    #[test]
    fn render_validates_ids_and_returns_the_writes_verbatim() {
        let ids = vec!["24384_1".to_string(), "24384_2".to_string()];
        let writes = "UPSERT pe:24384_1 SET dbnum=8000; UPSERT pe:24384_2 SET dbnum=8000;";
        assert_eq!(render(8000, &ids, writes).unwrap(), writes);
        assert_eq!(render(8000, &[], writes).unwrap(), writes);
        assert_eq!(
            render(8000, &ids, "UPSERT pe:24384_1 SET dbnum=8000").unwrap(),
            "UPSERT pe:24384_1 SET dbnum=8000;"
        );
        let sql = transaction_with_limits(8000, &ids, writes, DataTxLimits::default()).unwrap();
        assert_eq!(
            sql,
            format!("BEGIN TRANSACTION;\n{writes}\nCOMMIT TRANSACTION;")
        );
        for bad in ["24384", "024384_1", "24384_01", "1_2; DELETE pe", "a_b"] {
            assert!(render(8000, &[bad.to_string()], writes).is_err(), "{bad}");
        }
        let source = include_str!("pe_batch.rs");
        let render_body = source
            .split_once("fn render(")
            .expect("render")
            .1
            .split_once("pub struct TxSize")
            .expect("TxSize follows render")
            .0;
        for retired in [
            "LET $before_",
            "LET $after_",
            "array::len($before_",
            "PE statistics missing or inconsistent",
            "dbnum_info_table",
        ] {
            assert!(
                !render_body.contains(retired),
                "逐笔观测块已退，不得回来: {retired}"
            );
        }
    }

    #[tokio::test]
    async fn the_legacy_event_check_is_explicit_and_idempotent_to_retire() {
        let db = database("guards").await;
        db.query("DEFINE EVENT update_dbnum_event ON pe WHEN true THEN { RETURN NONE; };")
            .await
            .unwrap()
            .check()
            .unwrap();
        assert!(require_no_event_on(&db).await.is_err());
        for _ in 0..2 {
            retire_event_on(&db).await.unwrap();
        }
        require_no_event_on(&db).await.unwrap();
        let ids = vec!["30_1".into()];
        let sql = transaction_with_limits(
            7,
            &ids,
            "UPSERT pe:30_1 SET dbnum=7, sesno=1",
            DataTxLimits::default(),
        )
        .unwrap();
        execute_on(&db, &sql).await.unwrap();
        let mut result = db.query("RETURN pe:30_1.dbnum;").await.unwrap();
        assert_eq!(result.take::<Option<i64>>(0).unwrap(), Some(7));
        let source = include_str!("pe_batch.rs");
        let execute = source
            .split_once("pub async fn execute_on(")
            .expect("execute_on")
            .1
            .split_once("pub fn insert_ignore_batches_with_limits(")
            .expect("insert_ignore_batches_with_limits follows execute_on")
            .0;
        assert!(
            !execute.contains("require_no_event_on"),
            "每笔一次 INFO FOR TABLE pe 已退: {execute}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_batches_and_interrupted_replay_converge() {
        let db = database("concurrent").await;
        let limits = DataTxLimits::default();
        let per_batch = limits.elements;
        let entries = (1..=2 * per_batch + 5)
            .map(|n| {
                (
                    Some(format!("40_{n}")),
                    format!("UPSERT pe:40_{n} SET dbnum=7, sesno=2"),
                )
            })
            .collect::<Vec<_>>();
        let txs = batches_with_limits(7, &entries, limits).unwrap();
        assert!(txs.len() >= 3);
        execute_on(&db, &txs[0]).await.unwrap();
        let (a, b) = tokio::join!(execute_on(&db, &txs[1]), execute_on(&db, &txs[2]));
        a.unwrap();
        b.unwrap();
        for sql in &txs {
            execute_on(&db, sql).await.unwrap();
        }
        let mut result = db
            .query("SELECT count() AS n FROM pe WHERE dbnum = 7 GROUP ALL;")
            .await
            .unwrap();
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let rows: Vec<Count> = result.take(0).unwrap();
        assert_eq!(rows[0].n, (2 * per_batch + 5) as i64);
    }

    #[test]
    fn exceeding_a_limit_is_a_typed_error_that_states_the_size_and_the_limit() {
        let ids = vec!["40_1".to_string()];
        let writes =
            "INSERT IGNORE INTO pe [{ id: pe:40_1 }, { id: pe:40_2 }, { id: pe:40_3 }] RETURN NONE;";
        let roomy = DataTxLimits::default();
        let sql = transaction_with_limits(7, &ids, writes, roomy).unwrap();
        assert_eq!(
            measure(7, &ids, writes).unwrap(),
            TxSize {
                bytes: sql.len(),
                rows: 3
            }
        );
        let two_rows = DataTxLimits {
            max_write_rows: 2,
            ..roomy
        };
        let by_rows = transaction_with_limits(7, &ids, writes, two_rows).unwrap_err();
        let exceeded = by_rows
            .downcast_ref::<ExceedsTxLimits>()
            .expect("超限是带类型的错");
        assert_eq!((exceeded.bytes, exceeded.rows), (sql.len(), Some(3)));
        let text = by_rows.to_string();
        assert!(text.contains("3 write rows > 2"), "{text}");
        assert!(!text.contains("statistics"), "{text}");

        let tight = DataTxLimits {
            max_bytes: sql.len() - 1,
            ..two_rows
        };
        let by_bytes = transaction_with_limits(7, &ids, writes, tight).unwrap_err();
        let exceeded = by_bytes
            .downcast_ref::<ExceedsTxLimits>()
            .expect("超限是带类型的错");
        assert_eq!(exceeded.rows, None, "字节先超就不数行");
        let text = by_bytes.to_string();
        assert!(
            text.contains(&format!("{} bytes > {}", sql.len(), sql.len() - 1)),
            "{text}"
        );
        let invalid =
            transaction_with_limits(7, &["1_2; DELETE pe".into()], writes, roomy).unwrap_err();
        assert!(!invalid.is::<ExceedsTxLimits>(), "{invalid:#}");
        assert_eq!(
            transaction_with_known_rows(7, &ids, writes, 3, roomy).unwrap(),
            sql
        );
        let by_known_rows = transaction_with_known_rows(7, &ids, writes, 3, two_rows).unwrap_err();
        assert_eq!(
            by_known_rows.downcast_ref::<ExceedsTxLimits>(),
            by_rows.downcast_ref::<ExceedsTxLimits>()
        );
        assert!(
            transaction_with_known_rows(7, &ids, writes, 3, tight)
                .unwrap_err()
                .downcast_ref::<ExceedsTxLimits>()
                .is_some_and(|exceeded| exceeded.rows.is_none())
        );
        assert!(
            transaction_with_known_rows(7, &["1_2; DELETE pe".into()], writes, 3, roomy).is_err()
        );
    }

    #[test]
    fn batch_limits_validate_explicit_ids_and_split_by_bytes() {
        let limits = DataTxLimits::default();
        assert_eq!(
            write_rows(
                "IF true { UPSERT pe:1_1 SET name = '/*'; IF true { INSERT INTO pe [{id: pe:1_2}, {id: pe:1_3}]; }; };"
            )
            .unwrap(),
            3
        );
        assert!(transaction_with_limits(7, &["1_2; DELETE pe".into()], "RETURN NONE", limits).is_err());
        let payload = "x".repeat(limits.max_bytes / 2);
        let entries = (1..=3)
            .map(|n| {
                (
                    Some(format!("40_{n}")),
                    format!("UPSERT pe:40_{n} SET dbnum=7, payload='{payload}'"),
                )
            })
            .collect::<Vec<_>>();
        let txs = batches_with_limits(7, &entries, limits).unwrap();
        assert_eq!(txs.len(), 3);
        assert!(txs.iter().all(|sql| sql.len() <= limits.max_bytes));
    }
}
