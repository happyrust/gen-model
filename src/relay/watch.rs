//! 中继模式（`sync_relay_mode = true`）的广播轮询——`watch_incremental` 的 SQLite-only 替身。
//!
//! 完整站点靠 SurrealDB 里的 Committed Watermark 决定「哪些文件要广播」（`watch_incremental.rs:154`），
//! 中继站点没有模型库，这里改为：
//! - 水位存 SQLite（`relay_sync_watermark`，P1 建表，收包端校验通过也写它防回声）；
//! - 变更由 e3d-io 直接读源 db 文件的会话链判定（`diff_sessions(AtOrBefore(水位), Latest)`）；
//! - 有变更才压缩进 `paths.archives` 并广播到 `Sync/E3d/<group_id>`，tally / RefNo 清单随发布进
//!   `e3d_sync_ledger` / `e3d_sync_changes`。
//!
//! 每轮（周期 = 激活配置的 `detect_interval_secs`）：
//! 1. `db_index::rebuild_file_index`：e3d-io 读每个 db 文件头（latest_sesno）+ 指纹，写入 `paths.sqlite` 的 `db_file_index`；
//! 2. 只广播 `location_dbs` 里的自有库（空表 = 只接收，不把别家的库再发一遍）；
//! 3. 每个文件按 [`decide`]：无水位 → 写基线不广播；`latest_sesno <= 水位` → 跳过；指纹与上一轮不同 →
//!    记指纹、本轮跳过（一拍去抖，文件还在变就等它停下来）；否则进 e3d-io：打不开 → `open_failed`；
//!    打开时最新会话已不是扫描时那一版（扫描后 E3D 又提交了）→ 本轮跳过、下一轮再判；diff 为空 → 只推水位；
//!    diff 判不了 → `unavailable` 仍广播（判不了变更不等于没变更）；有变更 → 广播；
//! 4. 广播成功才推水位；失败记台账、水位不动、下轮重试（CBA 已写到 `paths.archives`，无害）。
//!
//! 任何一步失败都不让循环退出，与 `watch_incremental` 的常驻语义一致。全程不碰 SurrealDB。
//! 同一个文件连续几轮同一种失败只记一行台账（内存去重），避免 30 s 一行把表撑爆。
//!
//! 设计见 `plant-collab-monitor/docs/plans/2026-09-15-sqlite-only-remote-collab-plan.md` P3。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;


use super::config::RelayConfig;
use super::context::MqttIdentity;
use super::db_index::{self, DbFileRecord, DbIndexStore};
use super::file_sync::{MqttFilePublisher, PublishSourceFile};
use super::ledger::{
    self, ChangeEntry, DiffStatus, DiffTally, Direction, LedgerRow, MAX_CHANGES_PER_ROW,
    VerifyStatus, Watermark,
};
use super::paths::RelayPaths;

pub struct RelaySyncOptions {
    pub config: Arc<RelayConfig>,
    pub paths: RelayPaths,
    pub project_roots: Vec<(String, PathBuf)>,
    pub files: Arc<db_index::LocalFileIndex>,
    /// 只跑一轮就返回（测试 / 手工触发）。
    pub once: bool,
    pub publisher: Option<super::health::ConnReporter>,
    pub watch: Option<super::health::WatchReporter>,
    pub stop_rx: Option<tokio::sync::watch::Receiver<bool>>,
}

/// 一轮的统计（日志用）。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CycleReport {
    /// 过滤后进入判定的文件数。
    pub candidates: usize,
    pub baseline: usize,
    pub unchanged: usize,
    pub debounced: usize,
    pub broadcast: usize,
    pub empty_diff: usize,
    /// open_failed / publish_failed。
    pub problems: usize,
}

impl CycleReport {
    fn is_quiet(&self) -> bool {
        self.baseline + self.debounced + self.broadcast + self.empty_diff + self.problems == 0
    }
}

/// 一个文件在本轮该走哪一步（纯判定，便于单测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// 水位表里没有这个 dbnum：写基线，不广播。
    Baseline,
    /// `latest_sesno <= 水位`：没有新会话。
    Unchanged,
    /// sesno 前进了，但指纹与上一轮不同：文件可能还在写，记指纹、等下一轮。
    Debounce,
    /// sesno 前进且指纹稳定：进 e3d-io。
    Inspect { watermark: u32 },
}

pub fn decide(latest_sesno: u32, fingerprint: &str, watermark: Option<&Watermark>) -> Step {
    let Some(watermark) = watermark else {
        return Step::Baseline;
    };
    if latest_sesno <= watermark.sesno {
        return Step::Unchanged;
    }
    if watermark.last_seen_fingerprint.as_deref() != Some(fingerprint) {
        return Step::Debounce;
    }
    Step::Inspect {
        watermark: watermark.sesno,
    }
}

#[derive(Default)]
struct RelayState {
    /// dbnum → 上一次记进台账的问题签名；相同签名不再重复落行。
    last_problem: HashMap<u32, String>,
    index_bootstrapped: bool,
    /// `location_dbs` 为空的告警只打一次。
    warned_no_own_dbs: bool,
}

/// 常驻中继轮询。`once = true` 时跑一轮返回；否则错误只记日志、循环不退出。
///
/// 连接、清单、轮询周期都用 `options.config`（这一次激活的配置），不再读环境变量或别的 toml。
pub async fn run_relay_watch(options: RelaySyncOptions) -> anyhow::Result<()> {
    let RelaySyncOptions {
        config,
        paths,
        project_roots,
        files,
        once,
        publisher: conn_reporter,
        watch: watch_reporter,
        mut stop_rx,
    } = options;
    let identity = MqttIdentity::from_config(&config);
    let publisher = MqttFilePublisher::start_with_reporter(
        Arc::clone(&config),
        paths.clone(),
        conn_reporter,
    );
    let mut state = RelayState::default();
    let mut manifest_state = super::manifest::PublishState::default();
    log::info!(
        "relay-sync 启动: group={} location={} mqtt={identity} file_server_host={} dbs={:?} interval={}s manifest_interval={}s",
        config.group_id,
        config.location,
        config.archives_url(),
        config.location_dbs,
        config.detect_interval_secs,
        config.manifest_interval_secs
    );

    let mut push_requested = false;
    loop {
        if stop_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Ok(());
        }
        let interval = config.detect_interval_secs.max(1);
        if let Some(reporter) = &watch_reporter {
            reporter.interval(interval);
        }
        let outcome = run_cycle(&config, &paths, &project_roots, &files, &publisher, &mut state).await;
        let broadcast_now = outcome.as_ref().map(|report| report.broadcast > 0).unwrap_or(false);
        match &outcome {
            Ok(report) if report.is_quiet() => log::debug!(
                "relay-sync 本轮无事: candidates={} unchanged={}",
                report.candidates,
                report.unchanged
            ),
            Ok(report) => log::info!(
                "relay-sync 本轮: candidates={} baseline={} unchanged={} debounced={} broadcast={} empty_diff={} problems={}",
                report.candidates,
                report.baseline,
                report.unchanged,
                report.debounced,
                report.broadcast,
                report.empty_diff,
                report.problems
            ),
            Err(error) => log::warn!("relay-sync 本轮失败，{interval}s 后重试: {error:#}"),
        }
        if outcome.is_ok() {
            if let Some(reporter) = &watch_reporter {
                reporter.round_completed();
            }
            super::manifest::maybe_publish(
                &publisher,
                &config,
                &paths,
                &project_roots,
                &mut manifest_state,
                broadcast_now || push_requested,
            )
            .await;
            push_requested = false;
        }
        if once {
            return outcome.map(|_| ());
        }
        let stop_wait = async {
            match &mut stop_rx {
                Some(rx) => loop {
                    if *rx.borrow() {
                        return;
                    }
                    if rx.changed().await.is_err() {
                        return;
                    }
                },
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
            _ = super::manifest::wait_push_request() => {
                log::info!("relay-sync 收到 relay/push，提前进入下一轮并重发清单");
                push_requested = true;
            }
            _ = stop_wait => {
                return Ok(());
            }
        }
    }
}

/// 跑一轮：刷文件索引 → 读水位 → 逐文件判定 / 广播。
///
/// `location_dbs` 用这一次激活的配置，不重读 toml。工程根是调用方传入的那份，本轮按它重扫文件。
async fn run_cycle(
    config: &RelayConfig,
    paths: &RelayPaths,
    project_roots: &[(String, PathBuf)],
    files: &db_index::LocalFileIndex,
    publisher: &MqttFilePublisher,
    state: &mut RelayState,
) -> anyhow::Result<CycleReport> {
    let force = !state.index_bootstrapped && !paths.sqlite.exists();
    let scan = db_index::rebuild_file_index(paths, project_roots, force).await?;
    state.index_bootstrapped = true;
    log::debug!(
        "relay-sync db_index: scanned={} skipped={} db_files={}",
        scan.scanned,
        scan.skipped,
        scan.db_files
    );

    let sqlite = paths.sqlite.clone();
    let records = tokio::task::spawn_blocking(move || {
        Ok::<_, anyhow::Error>(DbIndexStore::open(&sqlite)?.all_db_files())
    })
    .await??;
    files.merge_records(&records);
    let sqlite_for_wm = paths.sqlite.clone();
    let watermarks = tokio::task::spawn_blocking(move || ledger::load_watermarks_blocking_at(&sqlite_for_wm)).await??;
    // 自有库：只广播 `location_dbs` 里的库。空 = 本站没有自有库 = 什么都不广播。
    let own_dbs = &config.location_dbs;
    let mut report = CycleReport::default();
    if own_dbs.is_empty() {
        if !state.warned_no_own_dbs {
            state.warned_no_own_dbs = true;
            log::warn!(
                "relay-sync location_dbs 为空：本站不广播任何库，只接收。要让本站成为某些库的源站请在 relay.toml 里填 location_dbs"
            );
        }
        return Ok(report);
    }

    for record in records {
        if !own_dbs.contains(&record.dbnum) {
            continue;
        }
        report.candidates += 1;
        process_record(
            &record,
            watermarks.get(&record.dbnum),
            config,
            paths,
            publisher,
            state,
            &mut report,
        )
        .await;
    }
    Ok(report)
}

async fn process_record(
    record: &DbFileRecord,
    watermark: Option<&Watermark>,
    config: &RelayConfig,
    paths: &RelayPaths,
    publisher: &MqttFilePublisher,
    state: &mut RelayState,
    report: &mut CycleReport,
) {
    let location = config.location.as_str();
    let dbnum = record.dbnum;
    let file_name = record.file_name.as_str();
    let fingerprint = record.fingerprint.as_str();
    let latest = record.latest_sesno;

    let watermark_sesno = match decide(latest, fingerprint, watermark) {
        Step::Baseline => {
            set_watermark(&paths.sqlite, dbnum, file_name, latest, Some(fingerprint)).await;
            log::info!(
                "relay-sync 基线 dbnum={dbnum} {file_name}: sesno={latest}（首次见到，只记水位不广播）"
            );
            report.baseline += 1;
            return;
        }
        Step::Unchanged => {
            report.unchanged += 1;
            state.last_problem.remove(&dbnum);
            return;
        }
        Step::Debounce => {
            let previous = watermark.map(|w| w.sesno).unwrap_or_default();
            log::info!(
                "relay-sync 去抖 dbnum={dbnum} {file_name}: sesno {previous} -> {latest}，指纹刚变，等下一轮"
            );
            touch_fingerprint(&paths.sqlite, dbnum, fingerprint).await;
            report.debounced += 1;
            return;
        }
        Step::Inspect { watermark } => watermark,
    };

    let path = PathBuf::from(&record.file_path);
    let inspected = match tokio::task::spawn_blocking({
        let path = path.clone();
        move || inspect_blocking(&path, watermark_sesno, latest)
    })
    .await
    {
        Ok(inspected) => inspected,
        Err(error) => Inspected::OpenFailed(format!("inspect task panicked: {error}")),
    };
    let msg_id = format!("relay:{dbnum}:{watermark_sesno}->{latest}");
    let mut row = LedgerRow::new(
        msg_id,
        Direction::Outbound,
        location,
        file_name,
        VerifyStatus::Skipped,
    );
    row.sesno_from = Some(watermark_sesno);
    row.sesno_to = Some(latest);

    match inspected {
        Inspected::OpenFailed(detail) => {
            row.verify_status = VerifyStatus::OpenFailed;
            row.verify_detail = Some(detail);
            report.problems += 1;
            record_problem(&paths.sqlite, state, dbnum, format!("open_failed:{latest}"), row).await;
        }
        Inspected::ChangedSinceScan { seen } => {
            log::info!(
                "relay-sync dbnum={dbnum} {file_name}: 扫描时 sesno={latest}，打开时已是 {seen}（扫描后 E3D 又提交了），下一轮再判"
            );
            report.debounced += 1;
        }
        Inspected::Ready(inspection) if inspection.diff_status == DiffStatus::Empty => {
            set_watermark(&paths.sqlite, dbnum, file_name, inspection.seen, Some(fingerprint)).await;
            row.sesno_seen = Some(inspection.seen);
            row.diff = inspection.tally;
            row.diff_status = Some(DiffStatus::Empty);
            row.verify_detail = Some(join_notes(
                format!(
                    "empty_diff: 水位 {watermark_sesno} -> {} 只推水位，未广播",
                    inspection.seen
                ),
                inspection.detail,
            ));
            log::info!(
                "relay-sync dbnum={dbnum} {file_name}: sesno {watermark_sesno} -> {} 无元素变更，只推水位",
                inspection.seen
            );
            report.empty_diff += 1;
            state.last_problem.remove(&dbnum);
            ledger::record_at(paths.sqlite.clone(), vec![row]).await;
        }
        Inspected::Ready(inspection) => {
            let file = PublishSourceFile {
                path,
                sesno: Some(inspection.seen),
                sesno_from: Some(watermark_sesno),
                sesno_seen: Some(inspection.seen),
                diff: inspection.tally,
                diff_status: Some(inspection.diff_status),
                changes: inspection.changes,
                verify_detail: inspection.detail,
                dbnum: Some(dbnum),
            };
            let tally = inspection.tally.unwrap_or_default();
            match publisher
                .publish_source_files(std::slice::from_ref(&file))
                .await
            {
                Ok(()) => {
                    set_watermark(&paths.sqlite, dbnum, file_name, inspection.seen, Some(fingerprint)).await;
                    log::info!(
                        "relay-sync 已广播 dbnum={dbnum} {file_name}: sesno {watermark_sesno} -> {} diff={} (+{} -{} ~{}) changes={}",
                        inspection.seen,
                        inspection.diff_status.as_str(),
                        tally.inserted,
                        tally.deleted,
                        tally.modified,
                        file.changes.len()
                    );
                    report.broadcast += 1;
                    state.last_problem.remove(&dbnum);
                }
                Err(error) => {
                    // 水位不动，下轮重试；判定结果一起进台账，排障时能看到「检测到了但没发出去」。
                    row.verify_status = VerifyStatus::PublishFailed;
                    row.sesno_seen = Some(inspection.seen);
                    row.diff = file.diff;
                    row.diff_status = Some(inspection.diff_status);
                    row.changes = file.changes;
                    row.verify_detail = Some(join_notes(
                        format!("publish_failed: {error:#}"),
                        file.verify_detail,
                    ));
                    report.problems += 1;
                    record_problem(
                        &paths.sqlite,
                        state,
                        dbnum,
                        format!("publish_failed:{latest}"),
                        row,
                    )
                    .await;
                }
            }
        }
    }
}

/// 同一 dbnum 连续几轮同一个问题只落一行台账；签名变了（如 sesno 又前进）才再记。
async fn record_problem(
    sqlite_path: &Path,
    state: &mut RelayState,
    dbnum: u32,
    signature: String,
    row: LedgerRow,
) {
    let detail = row.verify_detail.clone().unwrap_or_default();
    if state.last_problem.get(&dbnum) == Some(&signature) {
        log::debug!(
            "relay-sync dbnum={dbnum} {}: {} 仍未恢复（{detail}）",
            row.file_name,
            row.verify_status.as_str()
        );
        return;
    }
    log::warn!(
        "relay-sync dbnum={dbnum} {}: {} {detail}",
        row.file_name,
        row.verify_status.as_str()
    );
    state.last_problem.insert(dbnum, signature);
    ledger::record_at(sqlite_path.to_path_buf(), vec![row]).await;
}

async fn set_watermark(
    sqlite_path: &Path,
    dbnum: u32,
    file_name: &str,
    sesno: u32,
    fingerprint: Option<&str>,
) {
    let sqlite_path = sqlite_path.to_path_buf();
    let file_name = file_name.to_string();
    let fingerprint = fingerprint.map(str::to_string);
    let result = tokio::task::spawn_blocking(move || {
        ledger::set_watermark_blocking_at(&sqlite_path, dbnum, &file_name, sesno, fingerprint.as_deref())
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::warn!("relay-sync 写水位失败 dbnum={dbnum} sesno={sesno}: {error}"),
        Err(error) => log::warn!("relay-sync 写水位任务异常 dbnum={dbnum}: {error}"),
    }
}

async fn touch_fingerprint(sqlite_path: &Path, dbnum: u32, fingerprint: &str) {
    let sqlite_path = sqlite_path.to_path_buf();
    let fingerprint = fingerprint.to_string();
    let result = tokio::task::spawn_blocking(move || {
        ledger::touch_watermark_fingerprint_blocking_at(&sqlite_path, dbnum, &fingerprint)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => log::warn!("relay-sync 记去抖指纹失败 dbnum={dbnum}: {error}"),
        Err(error) => log::warn!("relay-sync 记去抖指纹任务异常 dbnum={dbnum}: {error}"),
    }
}

fn join_notes(head: String, tail: Option<String>) -> String {
    match tail {
        Some(tail) if !tail.is_empty() => format!("{head}; {tail}"),
        _ => head,
    }
}

// ---------------------------------------------------------------------------
// e3d-io 判定（同步 IO，调用方放 spawn_blocking）
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Inspected {
    /// e3d-io 打不开。
    OpenFailed(String),
    /// 打开时最新会话已不是扫描时那一版：扫描之后文件又被提交过，这一轮不判。
    ChangedSinceScan { seen: u32 },
    Ready(Inspection),
}

#[derive(Debug)]
pub struct Inspection {
    /// e3d-io 读到的 latest sesno（== db_index 的 latest_sesno）。
    pub seen: u32,
    /// Ok（有变更）| Empty | Unavailable（diff 报错，仍广播）。
    pub diff_status: DiffStatus,
    pub tally: Option<DiffTally>,
    /// RefNo 清单，最多 [`MAX_CHANGES_PER_ROW`] 条。
    pub changes: Vec<ChangeEntry>,
    /// 进台账 `verify_detail` 的备注：diff 报错原文、`changes_truncated:<总数>`、水位落在被 MERGE 掉的会话上等。
    pub detail: Option<String>,
}

/// 打开源 db 文件，确认还是扫描时那一版，再对 `AtOrBefore(watermark) → Latest` 做会话 diff。
pub fn inspect_blocking(path: &Path, watermark: u32, latest_sesno: u32) -> Inspected {
    use e3d_io::session::{ChangeKind, SessionSelector};

    let mut engine = match e3d_io::ReadOnlyEngine::open(path) {
        Ok(engine) => engine,
        Err(error) => {
            return Inspected::OpenFailed(truncate_detail(format!(
                "e3d-io open: {error} ({})",
                path.display()
            )));
        }
    };
    let seen = engine.session().sesno;
    if seen != latest_sesno {
        return Inspected::ChangedSinceScan { seen };
    }

    let diff = match engine.diff_sessions(SessionSelector::AtOrBefore(watermark), SessionSelector::Latest)
    {
        Ok(diff) => diff,
        Err(error) => {
            return Inspected::Ready(Inspection {
                seen,
                diff_status: DiffStatus::Unavailable,
                tally: None,
                changes: Vec::new(),
                detail: Some(truncate_detail(format!("diff_unavailable: {error}"))),
            });
        }
    };

    let tally = diff.tally();
    let tally = DiffTally {
        inserted: tally.inserted,
        deleted: tally.deleted,
        modified: tally.modified,
    };
    let mut notes: Vec<String> = Vec::new();
    if diff.from.sesno != watermark {
        // MERGE CHANGES 把水位那一节会话折掉了：从不晚于水位的最新保留会话起算，中间的变更会被重报而不是漏掉。
        notes.push(format!(
            "diff_from_resolved={} (watermark={watermark} 已不在会话链上)",
            diff.from.sesno
        ));
    }
    if diff.is_empty() {
        return Inspected::Ready(Inspection {
            seen,
            diff_status: DiffStatus::Empty,
            tally: Some(tally),
            changes: Vec::new(),
            detail: (!notes.is_empty()).then(|| notes.join("; ")),
        });
    }

    let total = diff.changes().len();
    let mut changes = Vec::with_capacity(total.min(MAX_CHANGES_PER_ROW));
    let mut unreadable = 0usize;
    for item in engine.changed_elements(&diff).take(MAX_CHANGES_PER_ROW) {
        match item {
            Ok(element) => changes.push(ChangeEntry {
                refno: element.refno.to_string(),
                kind: match element.kind {
                    ChangeKind::Inserted => "inserted",
                    ChangeKind::Deleted => "deleted",
                    ChangeKind::Modified {
                        relocated_only: true,
                    } => "relocated",
                    ChangeKind::Modified { .. } => "modified",
                },
            }),
            Err(_) => unreadable += 1,
        }
    }
    if total > MAX_CHANGES_PER_ROW {
        notes.push(format!("changes_truncated:{total}"));
    }
    if unreadable > 0 {
        notes.push(format!("changes_unreadable:{unreadable}"));
    }
    Inspected::Ready(Inspection {
        seen,
        diff_status: DiffStatus::Ok,
        tally: Some(tally),
        changes,
        detail: (!notes.is_empty()).then(|| notes.join("; ")),
    })
}

fn truncate_detail(text: String) -> String {
    const MAX: usize = 400;
    if text.chars().count() <= MAX {
        text
    } else {
        let mut cut: String = text.chars().take(MAX).collect();
        cut.push('…');
        cut
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watermark(sesno: u32, fingerprint: Option<&str>) -> Watermark {
        Watermark {
            dbnum: 7001,
            file_name: "acp7001_0001".into(),
            sesno,
            last_seen_fingerprint: fingerprint.map(str::to_string),
        }
    }

    #[test]
    fn decide_follows_plan_order() {
        // 无水位 → 基线，不管 sesno / 指纹
        assert_eq!(decide(270, "1:1", None), Step::Baseline);
        // sesno 没前进 → 跳过（指纹变了也不管）
        assert_eq!(decide(270, "2:2", Some(&watermark(270, Some("1:1")))), Step::Unchanged);
        assert_eq!(decide(269, "1:1", Some(&watermark(270, Some("1:1")))), Step::Unchanged);
        // sesno 前进但指纹刚变 → 去抖；收包端写的水位指纹为 None 也算「变了」
        assert_eq!(decide(271, "2:2", Some(&watermark(270, Some("1:1")))), Step::Debounce);
        assert_eq!(decide(271, "2:2", Some(&watermark(270, None))), Step::Debounce);
        // sesno 前进且指纹稳定 → 进 e3d-io，带上水位
        assert_eq!(
            decide(271, "2:2", Some(&watermark(270, Some("2:2")))),
            Step::Inspect { watermark: 270 }
        );
    }

    #[test]
    fn inspect_non_e3d_file_is_open_failed() {
        let dir = std::env::temp_dir().join(format!("relay-sync-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("not_a_db_0001");
        std::fs::write(&file, b"definitely not an e3d database").unwrap();
        match inspect_blocking(&file, 1, 2) {
            Inspected::OpenFailed(detail) => assert!(detail.starts_with("e3d-io open:"), "{detail}"),
            other => panic!("expected OpenFailed, got {other:?}"),
        }
        match inspect_blocking(&dir.join("missing_0001"), 1, 2) {
            Inspected::OpenFailed(_) => {}
            other => panic!("expected OpenFailed, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_report_quietness_and_notes() {
        let mut report = CycleReport::default();
        report.candidates = 3;
        report.unchanged = 3;
        assert!(report.is_quiet());
        report.debounced = 1;
        assert!(!report.is_quiet());

        assert_eq!(join_notes("a".into(), None), "a");
        assert_eq!(join_notes("a".into(), Some(String::new())), "a");
        assert_eq!(join_notes("a".into(), Some("b".into())), "a; b");
        assert_eq!(truncate_detail("x".repeat(10)), "x".repeat(10));
        assert_eq!(truncate_detail("x".repeat(500)).chars().count(), 401);
    }
}
