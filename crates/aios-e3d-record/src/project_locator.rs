//! 项目定位：项目码 → 库目录（ADR-078 D2）。实现在 e3d-io（[`e3d_io::mdb::locate`]），规则与当初这里的一致：
//! 三种摆法、同根两处不答、先到的根赢、每根一线程共用截止时刻、跳过 `back`/`backup`。这里只补 gen-model 的
//! `[root-scan]` 日志行：远程盘上掉线时，它们是现场唯一能指着「哪个根在卡」的证据。

use std::path::PathBuf;
use std::time::Duration;

pub use e3d_io::mdb::{
    DEFAULT_ROOT_SCAN_TIMEOUT, DbDirHit, LocateFailure, ProjectLocation, RootScan, locate_code,
    locate_project_folder,
};

/// 扫全部搜索根（[`e3d_io::mdb::scan_roots`]）。每个根先打一行开始、扫完打一行结论，读不动而跳过的子目录
/// 逐条报警。
pub fn scan_roots(roots: &[PathBuf], timeout: Duration) -> Vec<RootScan> {
    for root in roots {
        println!("[root-scan] 搜索根扫描开始: root={}", root.display());
    }
    let scans = e3d_io::mdb::scan_roots(roots, timeout);
    for scan in &scans {
        if scan.reachable {
            println!(
                "[root-scan] 搜索根扫描完成: root={} hits={} elapsed_ms={}",
                scan.root.display(),
                scan.hits.len(),
                scan.elapsed.as_millis()
            );
        } else {
            println!(
                "[root-scan] 搜索根不可达: root={} reason={} elapsed_ms={}",
                scan.root.display(),
                scan.problem.as_deref().unwrap_or(""),
                scan.elapsed.as_millis()
            );
        }
        for skipped in &scan.skipped {
            log::warn!("跳过读不动的目录：{skipped}");
        }
    }
    scans
}
