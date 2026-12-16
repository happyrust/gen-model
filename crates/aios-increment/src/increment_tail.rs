use surrealdb::{Surreal, engine::any::Any};

use crate::surql::{escape_surql_str, sha256_hex};
use crate::tree_idx_sql::render_restore_state;

pub const FINALIZE_WINDOW_TX_CHUNK: usize = 500;

#[derive(Debug, Clone)]
pub struct FinalizeRender {
    pub window_batches: Vec<String>,
    pub tail: String,
}

pub fn render_watermark_advance(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    source_token: Option<&str>,
) -> String {
    let time_clause = end_sesno_time
        .map(|time| {
            format!(
                "applied_sesno_time = IF {end_sesno} >= (applied_sesno ?: 0) \
                 THEN '{}' ELSE applied_sesno_time END, ",
                escape_surql_str(time)
            )
        })
        .unwrap_or_default();
    let source_clause = source_token
        .map(|token| sha256_hex(token.as_bytes()))
        .map(|hash| {
            format!(
                "applied_source_hash = IF {end_sesno} >= (applied_sesno ?: 0) \
                 THEN '{hash}' ELSE applied_source_hash END, "
            )
        })
        .unwrap_or_else(|| {
            format!(
                "applied_source_hash = IF {end_sesno} > (applied_sesno ?: 0) \
                 THEN NONE ELSE applied_source_hash END, "
            )
        });
    format!(
        "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, \
         {time_clause}{source_clause}\
         applied_sesno = math::max([applied_sesno?:0, {end_sesno}]), \
         sesno = math::max([sesno?:0, {end_sesno}]), \
         state_revision = (state_revision ?? 0) + 1, \
         applied_at = time::now(), updated_at = time::now();"
    )
}

pub fn render_model_root_observation(dbnum: u32, lazy_roots: u32, observed_at: i32) -> String {
    format!(
        "UPDATE dbnum_watermark:{dbnum} SET model_lazy_roots = {lazy_roots}, \
         model_roots_observed_at = {observed_at}, updated_at = time::now();"
    )
}

fn render_window_statement_batches(window_statements: &[String]) -> Vec<String> {
    window_statements
        .chunks(FINALIZE_WINDOW_TX_CHUNK)
        .map(|chunk| {
            format!(
                "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
                chunk.join("\n")
            )
        })
        .collect()
}

pub fn render_finalize_tail(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    lazy_roots: Option<u32>,
    window_statements: &[String],
    source_token: Option<&str>,
) -> FinalizeRender {
    render_finalize_tail_with_index(
        dbnum,
        end_sesno,
        end_sesno_time,
        lazy_roots,
        window_statements,
        None,
        source_token,
    )
}

pub fn render_finalize_tail_with_index(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    lazy_roots: Option<u32>,
    window_statements: &[String],
    tree_index_rows: Option<u64>,
    source_token: Option<&str>,
) -> FinalizeRender {
    let mut statements: Vec<String> = Vec::new();
    if let Some(lazy_roots) = lazy_roots {
        statements.push(render_model_root_observation(dbnum, lazy_roots, end_sesno));
    }
    statements.push(render_watermark_advance(
        dbnum,
        end_sesno,
        end_sesno_time,
        source_token,
    ));
    if let Some(rows) = tree_index_rows {
        statements.push(render_restore_state(dbnum, rows));
    }
    FinalizeRender {
        window_batches: render_window_statement_batches(window_statements),
        tail: statements.join("\n"),
    }
}

pub fn render_confirmed_empty_baseline(
    dbnum: u32,
    end_sesno: i32,
    confirmed_empty: bool,
) -> String {
    if confirmed_empty {
        format!("UPDATE dbnum_watermark:{dbnum} SET confirmed_empty_baseline_sesno = {end_sesno};")
    } else {
        format!("UPDATE dbnum_watermark:{dbnum} SET confirmed_empty_baseline_sesno = NONE;")
    }
}

pub fn render_baseline_finalize(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    confirmed_empty: bool,
    source_token: Option<&str>,
) -> FinalizeRender {
    let tail = vec![
        render_watermark_advance(dbnum, end_sesno, end_sesno_time, source_token),
        render_confirmed_empty_baseline(dbnum, end_sesno, confirmed_empty),
    ];
    FinalizeRender {
        window_batches: Vec::new(),
        tail: tail.join("\n"),
    }
}

pub async fn finalize_attempt_on(
    db: &Surreal<Any>,
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    lazy_roots: Option<u32>,
    window_statements: &[String],
    tree_index_rows: Option<u64>,
    source_token: Option<&str>,
) -> anyhow::Result<()> {
    let render = render_finalize_tail_with_index(
        dbnum,
        end_sesno,
        end_sesno_time,
        lazy_roots,
        window_statements,
        tree_index_rows,
        source_token,
    );
    for (index, batch) in render.window_batches.iter().enumerate() {
        db.query(batch)
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "finalize increment attempt dbnum={dbnum} window batch {index} failed: {error}"
                )
            })?
            .check()
            .map_err(|error| {
                anyhow::anyhow!(
                    "finalize increment attempt dbnum={dbnum} window batch {index} \
                     statement failed: {error}"
                )
            })?;
    }
    db.query(format!(
        "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        render.tail
    ))
    .await
    .map_err(|error| anyhow::anyhow!("finalize increment attempt dbnum={dbnum} failed: {error}"))?
    .check()
    .map_err(|error| {
        anyhow::anyhow!("finalize increment attempt dbnum={dbnum} statement failed: {error}")
    })?;
    Ok(())
}

pub async fn finalize_baseline_on(
    db: &Surreal<Any>,
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
    confirmed_empty: bool,
    source_token: Option<&str>,
) -> anyhow::Result<()> {
    let render =
        render_baseline_finalize(dbnum, end_sesno, end_sesno_time, confirmed_empty, source_token);
    db.query(format!(
        "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
        render.tail
    ))
    .await
    .map_err(|error| anyhow::anyhow!("finalize baseline dbnum={dbnum} failed: {error}"))?
    .check()
    .map_err(|error| {
        anyhow::anyhow!("finalize baseline dbnum={dbnum} statement failed: {error}")
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use aios_surreal_compat::TakeSerde;
    use super::*;

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Watermark {
        applied_sesno: Option<i64>,
        applied_sesno_time: Option<String>,
        confirmed_empty_baseline_sesno: Option<i64>,
    }

    async fn mem_library(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("increment_tail")
            .use_db(name)
            .await
            .expect("use db");
        db
    }

    async fn watermark(db: &Surreal<Any>, dbnum: u32) -> Option<Watermark> {
        db.query(format!(
            "SELECT applied_sesno, applied_sesno_time, confirmed_empty_baseline_sesno \
             FROM ONLY dbnum_watermark:{dbnum};"
        ))
        .await
        .expect("read transport")
        .check()
        .expect("read watermark")
        .take_serde(0)
        .expect("decode watermark")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finalize_attempt_lands_the_window_and_the_watermark_in_the_library_it_is_given() {
        let db = mem_library("finalize_attempt").await;
        let window = vec!["UPSERT tail_probe:window SET landed = true;".to_string()];
        finalize_attempt_on(
            &db,
            7993,
            12,
            Some("2026-11-07T10:00:00+08:00"),
            None,
            &window,
            None,
            None,
        )
        .await
        .expect("finalize on the given library");
        let landed: Option<bool> = db
            .query("SELECT VALUE landed FROM ONLY tail_probe:window;")
            .await
            .expect("read transport")
            .check()
            .expect("read probe")
            .take_serde(0)
            .expect("decode probe");
        assert_eq!(landed, Some(true), "窗口语句批落在同一个库");
        assert_eq!(
            watermark(&db, 7993).await,
            Some(Watermark {
                applied_sesno: Some(12),
                applied_sesno_time: Some("2026-11-07T10:00:00+08:00".to_string()),
                confirmed_empty_baseline_sesno: None,
            })
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn finalize_baseline_on_advances_the_library_it_is_given_monotonically() {
        let db = mem_library("finalize_baseline").await;
        finalize_baseline_on(&db, 7994, 25, None, true, None)
            .await
            .expect("baseline on the given library");
        assert_eq!(
            watermark(&db, 7994).await,
            Some(Watermark {
                applied_sesno: Some(25),
                applied_sesno_time: None,
                confirmed_empty_baseline_sesno: Some(25),
            })
        );

        finalize_baseline_on(&db, 7994, 18, None, false, None)
            .await
            .expect("older baseline");
        let after = watermark(&db, 7994).await.expect("row stays");
        assert_eq!(after.applied_sesno, Some(25), "低于存量的基线不回退水位");
    }
}
