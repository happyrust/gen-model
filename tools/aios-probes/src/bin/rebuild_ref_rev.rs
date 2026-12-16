//! Explicit cold-start/backfill operation for the ADR-003 reverse-reference index.
//! 用法（在含 `DbOption.toml` 的目录下执行）：
//!     rebuild_ref_rev
//! —— 与 `run_app` 同一条路（尊重 `store_mode` 的 mem/rocksdb 选择），**不能**用
//! `aios_core::init_test_surreal()`：那是 `src/test/` 下的测试初始化，通篇

use aios_database::runtime_exec::manual_update::rebuild_reverse_index;

fn main() -> anyhow::Result<()> {
    aios_probes::run_with_store(run())
}

async fn run() -> anyhow::Result<()> {
    aios_database::attach_store_connected().await?;
    let report = rebuild_reverse_index().await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
