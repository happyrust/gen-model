use surrealdb::{Surreal, engine::any::Any};

pub use aios_increment::pe_batch::{
    ExceedsTxLimits, TxSize, batches_with_limits, insert_ignore_batches_with_limits, measure,
    require_no_event_on, retire_event_on, transaction_with_known_rows, transaction_with_limits,
};

pub fn transaction(dbnum: u32, ids: &[String], writes: &str) -> anyhow::Result<String> {
    transaction_with_limits(dbnum, ids, writes, super::tx_limits::data_tx_limits())
}

pub fn batches(dbnum: u32, entries: &[(Option<String>, String)]) -> anyhow::Result<Vec<String>> {
    batches_with_limits(dbnum, entries, super::tx_limits::data_tx_limits())
}

pub async fn execute_on(db: &Surreal<Any>, sql: &str) -> anyhow::Result<()> {
    crate::surreal_retry::execute_surreal_checked_on(db, sql, "PE batch").await
}

pub fn insert_ignore_batches(dbnum: u32, rows: &[(String, String)]) -> anyhow::Result<Vec<String>> {
    insert_ignore_batches_with_limits(dbnum, rows, super::tx_limits::data_tx_limits())
}
