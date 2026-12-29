//! Immutable, session-pinned history. Only capture may contact E3D. Read paths
//! take a loader supplied by the caller, so a missing archive row is an error.
mod collect;
mod freeze;
pub use freeze::{HistorySourceSnapshot, validate_proof, prefix_matches};
mod offline;
pub use collect::{Source, capture, capture_after, inspect};
pub use offline::{query, query_shared};

use aios_e3d_record::refno_route::refno_dbnum_of;
use e3d_io::refno::RefNo;

/// Fresh fingerprint for a single read, including the other MDB pins. Does not
/// enumerate history or use the short-lived source-set memo.
pub fn demand_source(dbnum: u32) -> anyhow::Result<(String, std::path::PathBuf)> {
    let svc = super::historical_model::source_service()?;
    let file = svc.source_file(dbnum)?;
    let design = super::historical_model::source_fingerprint(file)?;
    let sources = super::realtime::digest::fingerprint_of(file, &svc.pins)?;
    Ok((format!("{design}-{sources}"), svc.mesh_dir.clone()))
}

fn key(id: RefNo) -> String {
    format!("{}_{}", id.word0, id.word1)
}
fn database(id: RefNo) -> anyhow::Result<u32> {
    refno_dbnum_of(id).ok_or_else(|| anyhow::anyhow!("无效参考号 {id}"))
}

/// Independent notification for archive reconciliation. Durable progress is
/// rechecked at startup and periodically, including missed notifications.
pub fn archive_wakeup() -> &'static tokio::sync::Notify {
    static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();
    &WAKE
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod regression;
