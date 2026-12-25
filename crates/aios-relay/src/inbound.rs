//! 中继入站域：MQTT 订阅循环、签名与组隔离门禁、收件箱队列、断点落盘、对账与对端视图。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::activity::ActivityTracker;
use super::config::same_ident;
use super::conflicts::{ConflictRegistry, ConflictWarning};
use super::health::{ConnReporter, SubReporter};
use super::protocol::{self, Manifest, SyncE3dFileMsg};
use super::runtime::{RelayContext, SharedContext};
use super::store::{Direction, InboxSettlement, LedgerRow, RelayStore, StoredPeer, VerifyStatus};
use super::transport::{ArchiveTransfer, MqttBus};
use super::verify;

pub const POLL_INTERVAL: Duration = Duration::from_secs(2);
pub const BACKOFF_BASE_SECS: u64 = 2;
pub const BACKOFF_MAX_SECS: u64 = 300;
pub const MANIFEST_MSG_PREFIX: &str = "manifest:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxState {
    Pending,
    Running,
    Done,
    Dead,
    Superseded,
    Quarantined,
    SettlementPending,
}

impl InboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            InboxState::Pending => "pending",
            InboxState::Running => "running",
            InboxState::Done => "done",
            InboxState::Dead => "dead",
            InboxState::Quarantined => "quarantined",
            InboxState::SettlementPending => "settlement_pending",
            InboxState::Superseded => "superseded",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(InboxState::Pending),
            "running" => Some(InboxState::Running),
            "done" => Some(InboxState::Done),
            "dead" => Some(InboxState::Dead),
            "quarantined" => Some(InboxState::Quarantined),
            "settlement_pending" => Some(InboxState::SettlementPending),
            "superseded" => Some(InboxState::Superseded),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxItem {
    pub msg_id: String,
    pub location: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub url: String,
    pub declared_hash: Option<String>,
    pub declared_sesno: Option<u32>,
    pub msg_timestamp: Option<String>,
    pub target_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InboxRow {
    pub id: String,
    pub msg_id: String,
    pub location: String,
    pub file_name: String,
    pub dbnum: Option<u32>,
    pub url: String,
    pub declared_hash: Option<String>,
    pub declared_sesno: Option<u32>,
    pub msg_timestamp: Option<String>,
    pub target_path: Option<String>,
    pub state: InboxState,
    pub attempts: u32,
    pub next_retry_at: String,
    pub last_error: Option<String>,
    pub last_status: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub settled_at: Option<String>,
    pub settle_attempts: u32,
    pub group_id: Option<String>,
    pub project_code: Option<String>,
    pub receiver: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueOutcome {
    Queued { id: String, superseded: usize },
    Duplicate { id: String },
    Refreshed { id: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct InboxCounts {
    pub unavailable: bool,
    pub pending: usize,
    pub running: usize,
    pub retrying: usize,
    pub dead: usize,
    pub done: usize,
    pub quarantined: usize,
    pub settlement_pending: usize,
}

pub fn backoff_secs(attempts: u32) -> u64 {
    let pow = 1u64 << attempts.min(20);
    pow.saturating_mul(BACKOFF_BASE_SECS).min(BACKOFF_MAX_SECS)
}

async fn enqueue_current(context: &RelayContext, items: Vec<InboxItem>) -> Vec<EnqueueOutcome> {
    let store = context.store.clone();
    let activation = context.activation.clone();
    let now = context.clock.now_utc();
    match tokio::task::spawn_blocking(move || store.enqueue_scoped(&items, now, &activation)).await {
        Ok(Ok(v)) => v,
        _ => {
            log::warn!("协同组已切换或收件写入失败，等待新清单");
            vec![]
        }
    }
}

#[cfg(test)]
pub async fn enqueue_at(sqlite_path: PathBuf, items: Vec<InboxItem>, now: DateTime<Utc>) -> Vec<EnqueueOutcome> {
    if items.is_empty() {
        return Vec::new();
    }
    let result = tokio::task::spawn_blocking(move || RelayStore::new(&sqlite_path).enqueue_inbox_blocking(&items, now))
        .await;
    match result {
        Ok(Ok(outcomes)) => outcomes,
        Ok(Err(error)) => {
            log::error!("[relay-inbox] 入队失败（消息丢失，等对账清单补）: {error}");
            Vec::new()
        }
        Err(error) => {
            log::error!("[relay-inbox] 入队任务异常: {error}");
            Vec::new()
        }
    }
}

pub async fn counts_at(sqlite_path: PathBuf) -> InboxCounts {
    match tokio::task::spawn_blocking(move || RelayStore::new(&sqlite_path).inbox_counts_ro()).await {
        Ok(Ok(counts)) => counts,
        Ok(Err(error)) => {
            log::debug!("[relay-inbox] 读计数失败: {error}");
            InboxCounts {
                unavailable: true,
                ..InboxCounts::default()
            }
        }
        Err(_) => InboxCounts {
            unavailable: true,
            ..InboxCounts::default()
        },
    }
}

pub async fn list_at(
    sqlite_path: PathBuf,
    state: Option<InboxState>,
    limit: usize,
) -> Result<Vec<InboxRow>, String> {
    tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path)
            .list_inbox_ro(state, limit)
            .map_err(|e| e.to_string())
    })
    .await
    .unwrap_or_else(|error| Err(format!("inbox list task panicked: {error}")))
}

pub async fn retry_at(sqlite_path: PathBuf, id: String, now: DateTime<Utc>) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || RelayStore::new(&sqlite_path).retry_inbox(&id, now).map_err(|e| e.to_string()))
        .await
        .unwrap_or_else(|error| Err(format!("inbox retry task panicked: {error}")))
}

pub async fn housekeeping_at(sqlite_path: PathBuf, now: DateTime<Utc>) {
    let _ = tokio::task::spawn_blocking(move || {
        let Ok((recovered, pruned)) = RelayStore::new(&sqlite_path).recover_running_and_prune_inbox(7, now) else {
            return;
        };
        if recovered > 0 {
            log::info!("[relay-inbox] 把上次没跑完的 {recovered} 行拨回 pending");
        }
        if pruned > 0 {
            log::info!("[relay-inbox] 清理 {pruned} 行 7 天前的 done / superseded");
        }
    })
    .await;
}

async fn sleep_or_stop(stop_rx: &mut tokio::sync::watch::Receiver<bool>, dur: Duration) -> bool {
    if *stop_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(dur) => *stop_rx.borrow(),
        changed = stop_rx.changed() => match changed {
            Ok(()) => *stop_rx.borrow(),
            Err(_) => true,
        }
    }
}

pub(crate) async fn run_worker(
    shared: SharedContext,
    max_attempts: u32,
    backup_keep: usize,
    poll_interval: Duration,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let max_attempts = max_attempts.max(1);
    let poll_interval = poll_interval.max(Duration::from_millis(10));
    log::info!("[relay-inbox] worker 启动：轮询 {poll_interval:?}，最多重试 {max_attempts} 次，保留 {backup_keep} 个备份");
    let mut landed_since_idle = false;
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let context = shared.current();
        let store = context.store.clone();
        let claim_now = context.clock.now_utc();
        let claimed = tokio::task::spawn_blocking(move || store.claim_next_inbox(claim_now)).await;
        let row = match claimed {
            Ok(Ok(Some(row))) => row,
            Ok(Ok(None)) => {
                if landed_since_idle {
                    landed_since_idle = false;
                    context.manifest.request_push();
                }
                if sleep_or_stop(&mut stop_rx, poll_interval).await {
                    return;
                }
                continue;
            }
            Ok(Err(error)) => {
                log::warn!("[relay-inbox] 取队失败，{poll_interval:?} 后再试: {error}");
                if sleep_or_stop(&mut stop_rx, poll_interval).await {
                    return;
                }
                continue;
            }
            Err(error) => {
                log::warn!("[relay-inbox] 取队任务异常: {error}");
                if sleep_or_stop(&mut stop_rx, poll_interval).await {
                    return;
                }
                continue;
            }
        };
        let sqlite = context.paths.sqlite.clone();
        let _guard = context.activity.begin(&row);
        let outcome = if row.state == InboxState::SettlementPending {
            recover_swap(&context, &row).await
        } else {
            land_inbox_item(&context, &row, backup_keep).await
        };
        let finished = context.clock.now_utc();
        if matches!(outcome, LandOutcome::Landed { .. }) {
            let _ = context.store.mark_landed(&row.id, finished);
        }
        let id = row.id.clone();
        let target = context
            .files
            .path_of(&row.file_name)
            .or_else(|| row.target_path.as_ref().map(PathBuf::from));
        if let LandOutcome::NeedsRepair(reason) = &outcome {
            if let Err(error) = context.store.postpone_settlement(&id, reason, finished) {
                log::warn!("收件恢复失败 {id}: {error}");
            }
            if sleep_or_stop(&mut stop_rx, Duration::from_millis(300)).await {
                return;
            }
            continue;
        }
        let landed = matches!(outcome, LandOutcome::Landed { .. });
        let mut retries = 0;
        loop {
            if settle_result(
                sqlite.clone(),
                row.clone(),
                outcome.clone(),
                max_attempts,
                finished,
                context.clock.now_utc(),
            )
            .await
            {
                if landed {
                    landed_since_idle = true;
                    context.manifest.note_held_changed();
                    if let Some(target) = target.as_ref() {
                        prune_ordered(&context.store, target, backup_keep);
                    }
                }
                break;
            }
            retries += 1;
            if let Ok(Some(_)) = context.store.pending_swap(&id) {
                let _ =
                    context
                        .store
                        .postpone_settlement(&id, "台账结算失败，正在核对副本", context.clock.now_utc());
                break;
            }
            if sleep_or_stop(&mut stop_rx, Duration::from_secs(1u64 << retries.min(5))).await {
                return;
            }
        }
    }
}

#[cfg(test)]
async fn settle_at(sqlite: PathBuf, row: InboxRow, outcome: LandOutcome, attempts: u32, now: DateTime<Utc>) {
    assert!(settle_result(sqlite, row, outcome, attempts, now, now).await);
}

async fn settle_result(
    sqlite_path: PathBuf,
    row: InboxRow,
    outcome: LandOutcome,
    max_attempts: u32,
    now: DateTime<Utc>,
    settled: DateTime<Utc>,
) -> bool {
    let receipt = match &outcome {
        LandOutcome::Landed {
            sesno_seen: Some(sn), ..
        } => row.dbnum.map(|n| (n, row.file_name.clone(), *sn)),
        LandOutcome::Skipped { reason } if reason.starts_with("already_current:") => row
            .dbnum
            .zip(row.declared_sesno)
            .map(|(n, s)| (n, row.file_name.clone(), s)),
        _ => None,
    };
    let make_row = |status: VerifyStatus, detail: Option<String>, sesno_seen: Option<u32>| {
        let mut ledger_row = LedgerRow::new(
            row.msg_id.clone(),
            Direction::Inbound,
            row.location.clone(),
            row.file_name.clone(),
            status,
        );
        ledger_row.file_hash = row.declared_hash.clone();
        ledger_row.sesno_to = row.declared_sesno;
        ledger_row.sesno_seen = sesno_seen;
        ledger_row.verify_detail = detail;
        ledger_row.msg_timestamp = row.msg_timestamp.clone();
        ledger_row
    };

    let (ledger_rows, inbox_update) = match outcome {
        LandOutcome::NeedsRepair(_) => return false,
        LandOutcome::Landed {
            status,
            detail,
            sesno_seen,
        } => {
            log::info!(
                "[relay-inbox] {} 落盘完成 ({}) sesno={:?} 第 {} 次尝试",
                row.file_name,
                status.as_str(),
                sesno_seen,
                row.attempts + 1
            );
            (
                vec![make_row(status, detail, sesno_seen)],
                InboxSettlement::Complete { status: status.as_str() },
            )
        }
        LandOutcome::Skipped { reason } => {
            log::info!("[relay-inbox] {} 跳过: {reason}", row.file_name);
            (
                vec![make_row(VerifyStatus::Skipped, Some(reason), None)],
                InboxSettlement::Complete { status: VerifyStatus::Skipped.as_str() },
            )
        }
        LandOutcome::Retry { status, error, sesno_seen } => {
            let error = super::text::redact_url_queries(&error);
            let attempts = row.attempts + 1;
            let dead = attempts >= max_attempts;
            let wait = backoff_secs(attempts);
            let next = now + chrono::Duration::seconds(wait as i64);
            let mut rows = Vec::new();
            if dead {
                log::error!(
                    "[relay-inbox] {} 第 {attempts} 次失败，达到上限，标 dead: {} {error}",
                    row.file_name,
                    status.as_str()
                );
                rows.push(make_row(status, Some(format!("dead after {attempts} attempts: {error}")), sesno_seen));
            } else {
                log::warn!(
                    "[relay-inbox] {} 第 {attempts} 次失败，{wait}s 后重试: {} {error}",
                    row.file_name,
                    status.as_str()
                );
                if attempts == 1 {
                    rows.push(make_row(status, Some(error.clone()), sesno_seen));
                }
            }
            (
                rows,
                InboxSettlement::Fail {
                    attempts,
                    next,
                    status: status.as_str(),
                    error,
                    dead,
                },
            )
        }
    };

    let id_for_log = row.id.clone();
    let row_id = row.id;
    match tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).settle_inbox_and_ledger(
            &row_id,
            &ledger_rows,
            &inbox_update,
            now,
            receipt.as_ref().map(|(n, f, s)| (*n, f.as_str(), *s)),
            settled,
        )
    })
    .await
    {
        Ok(Ok(())) => return true,
        Ok(Err(error)) => log::warn!("[relay-inbox] settle {id_for_log} 失败: {error}"),
        Err(error) => log::warn!("[relay-inbox] settle {id_for_log} 任务异常: {error}"),
    }
    false
}

async fn enqueue_sync_message(context: &RelayContext, msg: &SyncE3dFileMsg, msg_id: &str) -> usize {
    let msg_timestamp = msg.timestamp.clone();
    let mut skipped_rows = Vec::new();
    let mut items = Vec::new();
    for (index, file_name) in msg.file_names.iter().enumerate() {
        let skip = |detail: String| {
            let mut row = LedgerRow::new(
                msg_id,
                Direction::Inbound,
                msg.location.clone(),
                file_name.clone(),
                VerifyStatus::Skipped,
            );
            row.file_hash = msg.declared_hash(index).map(str::to_string);
            row.sesno_to = msg.declared_sesno(index);
            row.verify_detail = Some(detail);
            row.msg_timestamp = Some(msg_timestamp.clone());
            row
        };
        let Some(path) = context.files.path_of(file_name) else {
            log::warn!("MQTT 文件同步跳过未知本地 db 文件: {file_name}");
            skipped_rows.push(skip("unknown_local_file: 本站文件索引里没有这个 db 文件".to_string()));
            continue;
        };
        let dbnum = context.files.dbnum_of(&path);
        if let Some(dbnum) = dbnum
            && context.config.location_dbs.contains(&dbnum)
        {
            skipped_rows.push(skip(format!(
                "own_location_db: dbnum={dbnum} 在本站 location_dbs 内，不接受远端覆盖"
            )));
            continue;
        }
        let Some(url) = msg.download_url(index) else {
            continue;
        };
        items.push(InboxItem {
            msg_id: msg_id.to_string(),
            location: msg.location.clone(),
            file_name: file_name.clone(),
            dbnum,
            url,
            declared_hash: msg.declared_hash(index).map(str::to_string),
            declared_sesno: msg.declared_sesno(index),
            msg_timestamp: Some(msg_timestamp.clone()),
            target_path: None,
        });
    }
    RelayStore::new(&context.paths.sqlite).record_ledger(skipped_rows).await;
    let outcomes = enqueue_current(context, items).await;
    let queued = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, EnqueueOutcome::Queued { .. }))
        .count();
    let refreshed = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, EnqueueOutcome::Refreshed { .. }))
        .count();
    if !outcomes.is_empty() {
        log::info!(
            "MQTT 同步来自 {}：{} 个文件入收件箱，{} 个刷新了待处理行，{} 个重复",
            msg.location,
            queued,
            refreshed,
            outcomes.len() - queued - refreshed
        );
    }
    queued + refreshed
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LandOutcome {
    NeedsRepair(String),
    Landed { status: VerifyStatus, detail: Option<String>, sesno_seen: Option<u32> },
    Skipped { reason: String },
    Retry { status: VerifyStatus, error: String, sesno_seen: Option<u32> },
}

pub(crate) async fn land_inbox_item(context: &RelayContext, row: &InboxRow, _backup_keep: usize) -> LandOutcome {
    if !context.activation.is_empty() && !context.store.authorized(&row.id, &context.activation) {
        return LandOutcome::Skipped {
            reason: "inactive_membership".into(),
        };
    }
    let indexed = context.files.path_of(&row.file_name);
    let (path, is_new_file) = match (indexed, row.target_path.as_deref()) {
        (Some(path), _) => (path, false),
        (None, Some(target)) if !target.trim().is_empty() => (PathBuf::from(target), true),
        (None, _) => {
            return LandOutcome::Skipped {
                reason: "unknown_local_file: 本站文件索引里没有这个 db 文件".to_string(),
            };
        }
    };
    if is_new_file {
        let has_parent_dir = path.components().any(|c| matches!(c, std::path::Component::ParentDir));
        let inside_root = context
            .project_roots
            .iter()
            .any(|(_, root)| !root.as_os_str().is_empty() && path.starts_with(root) && path != *root);
        if has_parent_dir || !inside_root {
            return LandOutcome::Skipped {
                reason: "unsafe_target_path: 落盘路径不在工程根内".to_string(),
            };
        }
    }
    if is_new_file
        && let Some(parent) = path.parent()
        && let Err(error) = tokio::fs::create_dir_all(parent).await
    {
        return LandOutcome::Retry {
            status: VerifyStatus::CloneFailed,
            error: format!("mkdir_failed: {error} ({})", parent.display()),
            sesno_seen: None,
        };
    }
    let dbnum = context.files.dbnum_of(&path).or(row.dbnum);
    if let Some(dbnum) = dbnum
        && context.config.location_dbs.contains(&dbnum)
    {
        return LandOutcome::Skipped {
            reason: format!("own_location_db: dbnum={dbnum} 在本站 location_dbs 内，不接受远端覆盖"),
        };
    }

    let mut foreign_edit_note: Option<String> = None;
    if let Some(declared) = row.declared_sesno
        && path.exists()
    {
        let probe_path = path.clone();
        let local = tokio::task::spawn_blocking(move || verify::latest_sesno_of(&probe_path))
            .await
            .ok()
            .flatten();
        if let Some(local) = local {
            if local > declared {
                let sqlite_for_wm = context.paths.sqlite.clone();
                let watermark = match dbnum {
                    Some(dbnum) => tokio::task::spawn_blocking(move || RelayStore::new(&sqlite_for_wm).get_watermark(dbnum))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .flatten()
                        .map(|w| w.sesno),
                    None => None,
                };
                match decide_local_ahead(local, declared, watermark) {
                    LocalAheadDecision::RevertForeignEdit => {
                        let watermark = watermark.unwrap_or_default();
                        log::warn!(
                            "MQTT 收包 {}: 本地 sesno={local} 高于最近一次从源站 {} 收到的 {watermark}——这份别家的库在本站被改过，用源站的 sesno={declared} 覆盖（旧文件进 .bak）",
                            row.file_name,
                            row.location
                        );
                        context.conflicts.record_foreign_edit(
                            dbnum,
                            &row.file_name,
                            &row.location,
                            local,
                            watermark,
                            declared,
                        );
                        foreign_edit_note = Some(format!(
                            "foreign_edit_reverted: 本地 sesno={local} > 水位 {watermark}（本站改过别家的库），已用 {} 的 sesno={declared} 覆盖，旧文件在 .bak",
                            row.location
                        ));
                    }
                    LocalAheadDecision::SkipStale | LocalAheadDecision::Land => {
                        return LandOutcome::Skipped {
                            reason: format!("local_ahead: 本地 sesno={local} 已高于消息声明的 {declared}，不回退"),
                        };
                    }
                }
            }
            if local == declared
                && let Some(expected) = row.declared_hash.as_deref()
            {
                let hash_path = path.clone();
                let actual = tokio::task::spawn_blocking(move || verify::blake2b512_file_hex(&hash_path))
                    .await
                    .ok()
                    .and_then(Result::ok);
                if actual.is_some_and(|actual| actual.eq_ignore_ascii_case(expected.trim())) {
                    context.manifest.note_held_changed();
                    if context.config.readonly_copies {
                        if !set_readonly(&path, true) {
                            return LandOutcome::Retry {
                                status: VerifyStatus::CloneFailed,
                                error: "副本只读保护失败".into(),
                                sesno_seen: Some(local),
                            };
                        }
                    }
                    return LandOutcome::Skipped {
                        reason: format!("already_current: 本地 sesno={local} 且 hash 一致，无需下载"),
                    };
                }
            }
        }
    }

    let safe_url = super::text::strip_url_query(&row.url);
    if url::Url::parse(&row.url).is_err() {
        return LandOutcome::Retry {
            status: VerifyStatus::CloneFailed,
            error: format!("clone_failed: 下载地址不合法 {safe_url}"),
            sesno_seen: None,
        };
    }

    let incoming = incoming_path(&path);
    let _ = tokio::fs::remove_file(&incoming).await;

    context.activity.set_stage(&row.id, super::activity::Stage::Download);
    let started = std::time::Instant::now();
    if let Err(error) = clone_to_incoming(
        context.transfer.as_ref(),
        &row.url,
        &path,
        &incoming,
        &row.id,
        &context.activity,
    )
    .await
    {
        let _ = tokio::fs::remove_file(&incoming).await;
        let detail = super::text::redact_url_queries(&format!("{error:#}"));
        return LandOutcome::Retry {
            status: VerifyStatus::CloneFailed,
            error: super::text::redact_url_queries(&format!("clone_failed: {detail} (url={safe_url})")),
            sesno_seen: None,
        };
    }
    log::info!("MQTT clone {} -> {} cost={:.3}s", row.file_name, incoming.display(), started.elapsed().as_secs_f64());

    context.activity.set_stage(&row.id, super::activity::Stage::Verify);
    let verdict = verify::verify_cloned_file(incoming.clone(), row.declared_hash.clone(), row.declared_sesno).await;
    if !verdict.file_is_trustworthy() {
        let _ = tokio::fs::remove_file(&incoming).await;
        log::warn!(
            "MQTT 收包校验未通过 {}: {} {}",
            row.file_name,
            verdict.verify_status.as_str(),
            verdict.verify_detail.as_deref().unwrap_or("")
        );
        return LandOutcome::Retry {
            status: verdict.verify_status,
            error: verdict
                .verify_detail
                .clone()
                .unwrap_or_else(|| verdict.verify_status.as_str().to_string()),
            sesno_seen: verdict.sesno_seen,
        };
    }

    context.activity.set_stage(&row.id, super::activity::Stage::Swap);
    let swap_path = path.clone();
    let swap_incoming = incoming.clone();
    let swap_now = context.clock.now_utc();
    let swap_guard = super::landing::begin_swap(&path).await;
    if !context.activation.is_empty() && !context.store.authorized(&row.id, &context.activation) {
        let _ = tokio::fs::remove_file(&incoming).await;
        return LandOutcome::Skipped {
            reason: "inactive_membership".into(),
        };
    }
    if path.is_symlink()
        || incoming.is_symlink()
        || context
            .files
            .dbnum_of(&path)
            .or(row.dbnum)
            .is_none_or(|n| context.config.location_dbs.contains(&n))
    {
        return LandOutcome::Skipped {
            reason: "无法确认外库身份".into(),
        };
    }
    let previous = path
        .exists()
        .then(|| backup_path(&path, verify::latest_sesno_of(&path), swap_now));
    let hash = match row
        .declared_hash
        .clone()
        .filter(|h| !h.is_empty())
        .or_else(|| verify::blake2b512_file_hex(&incoming).ok())
    {
        Some(v) => v,
        None => {
            return LandOutcome::Retry {
                status: VerifyStatus::CloneFailed,
                error: "无法核对换入文件".into(),
                sesno_seen: None,
            };
        }
    };
    let Some(sn) = verdict.sesno_seen else {
        return LandOutcome::Retry {
            status: VerifyStatus::OpenFailed,
            error: "缺少已核对的会话".into(),
            sesno_seen: None,
        };
    };
    if let Err(e) = context.store.journal_swap(
        &row.id,
        &context.activation,
        &path,
        previous.as_deref(),
        &hash,
        sn,
        swap_now,
    ) {
        let _ = tokio::fs::remove_file(&incoming).await;
        return LandOutcome::Retry {
            status: VerifyStatus::CloneFailed,
            error: format!("无法登记换入记录: {e}"),
            sesno_seen: Some(sn),
        };
    }
    let readonly = context.config.readonly_copies;
    let swapped = tokio::task::spawn_blocking(move || {
        let _guard = swap_guard;
        apply_swap(&swap_path, &swap_incoming, previous.as_deref(), readonly)
    })
    .await;
    if !matches!(swapped, Ok(Ok(()))) {
        return LandOutcome::NeedsRepair("换入或保护未完成，保留原文件和备份待核对".into());
    }
    if is_new_file {
        context.files.insert(&row.file_name, &path, row.dbnum);
    }
    match verdict.verify_status {
        VerifyStatus::Ok => log::info!(
            "MQTT 收包校验通过 {}: sesno={}",
            row.file_name,
            verdict.sesno_seen.unwrap_or(0)
        ),
        _ => log::info!(
            "MQTT 收包校验部分跳过 {}: {}",
            row.file_name,
            verdict.verify_detail.as_deref().unwrap_or("")
        ),
    }
    let detail = match (verdict.verify_detail, foreign_edit_note) {
        (Some(detail), Some(note)) => Some(format!("{detail}; {note}")),
        (None, Some(note)) => Some(note),
        (detail, None) => detail,
    };
    LandOutcome::Landed { status: verdict.verify_status, detail, sesno_seen: verdict.sesno_seen }
}

pub(crate) fn incoming_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".incoming");
    path.with_file_name(name)
}

async fn clone_to_incoming(
    transfer: &dyn ArchiveTransfer,
    url: &str,
    seed: &Path,
    incoming: &Path,
    inbox_id: &str,
    activity: &ActivityTracker,
) -> anyhow::Result<()> {
    let inbox_id = inbox_id.to_string();
    let tracker = activity.clone();
    let progress: Arc<dyn Fn(u64, Option<u64>) + Send + Sync> = Arc::new(move |done, total| {
        tracker.set_bytes(&inbox_id, done, total);
    });
    let seed_opt = seed.is_file().then_some(seed);
    transfer.download_to_file(url, seed_opt, incoming, progress).await
}

async fn recover_swap(context: &RelayContext, row: &InboxRow) -> LandOutcome {
    let Ok(Some((path, previous, hash, sn))) = context.store.pending_swap(&row.id) else {
        return LandOutcome::NeedsRepair("无法读取换入记录".into());
    };
    let _guard = super::landing::begin_swap(&path).await;
    if path
        .file_name()
        .is_none_or(|n| n != std::ffi::OsStr::new(&row.file_name))
        || path.is_symlink()
        || incoming_path(&path).is_symlink()
        || previous
            .as_ref()
            .is_some_and(|b| b.is_symlink() || b.parent() != path.parent())
    {
        return LandOutcome::NeedsRepair("换入路径异常，请核对文件".into());
    }
    if !context.store.authorized(&row.id, &context.activation)
        || !context.project_roots.iter().any(|(_, root)| path.starts_with(root))
        || context
            .files
            .dbnum_of(&path)
            .or(row.dbnum)
            .is_none_or(|n| context.config.location_dbs.contains(&n))
    {
        return LandOutcome::NeedsRepair("换入归属需要核对".into());
    }
    let matches = |file: &Path| {
        verify::latest_sesno_of(file) == Some(sn)
            && verify::blake2b512_file_hex(file).is_ok_and(|v| v.eq_ignore_ascii_case(&hash))
    };
    if !matches(&path) {
        let incoming = incoming_path(&path);
        if matches(&incoming) && (previous.as_ref().is_some_and(|b| !b.exists()) || !path.exists()) {
            if apply_swap(&path, &incoming, previous.as_deref(), context.config.readonly_copies).is_err() {
                return LandOutcome::NeedsRepair("换入重试失败，保留现场".into());
            }
        } else {
            if !path.exists()
                && let Some(b) = previous.as_ref()
                && b.is_file()
            {
                if std::fs::rename(b, &path).is_err() {
                    return LandOutcome::NeedsRepair("备份恢复失败，请核对文件".into());
                }
            }
            return LandOutcome::NeedsRepair("副本与换入记录不一致，请核对文件".into());
        }
    }
    if context.config.readonly_copies && !set_readonly(&path, true) {
        return LandOutcome::NeedsRepair("副本只读保护失败".into());
    }
    context.files.insert(&row.file_name, &path, row.dbnum);
    LandOutcome::Landed {
        status: VerifyStatus::Ok,
        detail: Some("已核对换入文件并恢复结算".into()),
        sesno_seen: Some(sn),
    }
}

fn apply_swap(path: &Path, incoming: &Path, previous: Option<&Path>, readonly: bool) -> std::io::Result<()> {
    let _window = super::landing::WindowGuard::open(path);
    if readonly && incoming.is_file() && !set_readonly(incoming, true) {
        return Err(std::io::Error::other("无法预设只读属性"));
    }
    if path.exists() {
        let backup = previous.ok_or_else(|| std::io::Error::other("目标文件在换入前发生变化"))?;
        if backup.exists() {
            return Err(std::io::Error::other("禁止覆盖已有备份"));
        }
        std::fs::rename(path, backup)?;
    }
    if let Err(err) = std::fs::rename(incoming, path) {
        if let Some(b) = previous
            && b.exists()
        {
            std::fs::rename(b, path)?;
        }
        return Err(err);
    }
    if readonly && !set_readonly(path, true) {
        return Err(std::io::Error::other("副本只读保护失败"));
    }
    Ok(())
}

fn prune_ordered(store: &RelayStore, path: &Path, keep: usize) {
    let Ok(ordered) = store.backup_order(path) else { return };
    let Some(dir) = path.parent() else { return };
    let prefix = format!("{}.bak.", path.file_name().unwrap_or_default().to_string_lossy());
    let mut files = vec![];
    for old in ordered {
        if old.parent() != Some(dir)
            || !old
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .starts_with(&prefix)
        {
            continue;
        }
        if old.is_file() {
            files.push(old);
        } else {
            store.forget_backup(&old);
        }
    }
    let mut legacy = vec![];
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with(&prefix)
                && !files.contains(&e.path())
                && e.file_type().is_ok_and(|t| t.is_file())
            {
                legacy.push(e.path());
            }
        }
    }
    legacy.sort_by_key(|p| std::cmp::Reverse(verify::latest_sesno_of(p)));
    files.extend(legacy);
    for old in files.into_iter().skip(keep) {
        if old.is_symlink() {
            continue;
        }
        if old.is_file() {
            #[cfg(windows)]
            set_readonly(&old, false);
            if std::fs::remove_file(&old).is_err() {
                log::warn!("协同旧备份清理失败");
                continue;
            }
        }
        store.forget_backup(&old);
    }
}

#[cfg(test)]
pub(crate) fn swap_in_place(
    path: &Path,
    incoming: &Path,
    keep: usize,
    now: DateTime<Utc>,
) -> std::io::Result<Option<PathBuf>> {
    let backup = path
        .exists()
        .then(|| backup_path(path, verify::latest_sesno_of(path), now));
    apply_swap(path, incoming, backup.as_deref(), false)?;
    let store = RelayStore::in_memory().unwrap();
    if let Some(b) = &backup {
        store
            .test_with_rw(|db| {
                db.execute(
                    "INSERT INTO relay_backup_order(path,target) VALUES(?1,?2)",
                    rusqlite::params![b.to_string_lossy(), path.to_string_lossy()],
                )
            })
            .unwrap();
    }
    prune_ordered(&store, path, keep);
    Ok(backup)
}

fn backup_path(path: &Path, sesno: Option<u32>, now: DateTime<Utc>) -> PathBuf {
    let base = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let candidate = match sesno {
        Some(sesno) => path.with_file_name(format!("{base}.bak.s{sesno}")),
        None => path.with_file_name(format!("{base}.bak.{}", now.timestamp())),
    };
    if candidate.exists() {
        path.with_file_name(format!(
            "{base}.bak.{}.{}",
            now.timestamp_millis(),
            uuid::Uuid::new_v4()
        ))
    } else {
        candidate
    }
}

pub(crate) fn set_readonly(path: &Path, readonly: bool) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    let mut perm = meta.permissions();
    if perm.readonly() == readonly {
        return true;
    }
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(readonly);
    std::fs::set_permissions(path, perm).is_ok() && is_readonly(path) == readonly
}

pub(crate) fn is_readonly(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.permissions().readonly()).unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LocalAheadDecision {
    Land,
    SkipStale,
    RevertForeignEdit,
}

pub(crate) fn decide_local_ahead(local: u32, declared: u32, watermark: Option<u32>) -> LocalAheadDecision {
    if local <= declared {
        return LocalAheadDecision::Land;
    }
    match watermark {
        Some(watermark) if local > watermark && declared >= watermark => LocalAheadDecision::RevertForeignEdit,
        _ => LocalAheadDecision::SkipStale,
    }
}

pub(crate) async fn poll_sync_e3d_mqtt_events_with_stop(
    mqtt_bus: Arc<dyn MqttBus>,
    shared: SharedContext,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,
    conn_reporter: Option<ConnReporter>,
    sub_reporter: Option<SubReporter>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut backoff = initial_backoff_ms.max(100);
    let max_backoff = max_backoff_ms.max(backoff);
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let identity = shared.current().identity();
        let sync_topic = protocol::sync_topic(&identity.group_id);
        let manifest_filter = protocol::manifest_filter(&identity.group_id);
        let manifest_prefix = protocol::manifest_prefix(&identity.group_id);
        let topics = vec![(sync_topic, true), (manifest_filter, false)];
        let stream = mqtt_bus
            .open_subscriber(&identity, topics, true, conn_reporter.clone(), sub_reporter.clone())
            .await;
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                if let Some(reporter) = &conn_reporter {
                    reporter.error(&error);
                }
                log::error!("MQTT 文件订阅连接建立失败: {error}");
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(backoff)) => {}
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            return;
                        }
                    }
                }
                backoff = backoff.saturating_mul(2).min(max_backoff);
                continue;
            }
        };
        loop {
            match stream.next_message(&mut stop_rx).await {
                None => return,
                Some(Ok(message)) => {
                    let context = shared.current();
                    if message.topic.starts_with(manifest_prefix.as_str()) {
                        handle_incoming_manifest(&context, &message.topic, &message.payload).await;
                    } else {
                        handle_sync_publish(&context, &message.payload).await;
                    }
                    backoff = initial_backoff_ms.max(100);
                }
                Some(Err(error)) => {
                    log::error!("MQTT 文件订阅连接异常: {error}");
                    break;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(backoff)) => {}
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    return;
                }
            }
        }
        backoff = backoff.saturating_mul(2).min(max_backoff);
    }
}

pub(crate) async fn handle_sync_publish(context: &RelayContext, payload: &[u8]) {
    let sync_message: SyncE3dFileMsg = match serde_json::from_slice(payload) {
        Ok(parsed) => parsed,
        Err(error) => {
            log::warn!("MQTT 同步消息无法解析，已跳过（{} 字节）: {error}", payload.len());
            return;
        }
    };
    let msg_id = verify::msg_id_from_bytes(payload);
    if let Some(reason) = reject_reason(context, payload) {
        log::warn!("MQTT 同步消息来自 {} 被拒收: {reason}", sync_message.location);
        let rows = sync_message
            .file_names
            .iter()
            .enumerate()
            .map(|(index, file_name)| {
                let mut row = LedgerRow::new(
                    msg_id.clone(),
                    Direction::Inbound,
                    sync_message.location.clone(),
                    file_name.clone(),
                    VerifyStatus::Rejected,
                );
                row.file_hash = sync_message.declared_hash(index).map(str::to_string);
                row.sesno_to = sync_message.declared_sesno(index);
                row.verify_detail = Some(reason.clone());
                row.msg_timestamp = Some(sync_message.timestamp.clone());
                row
            })
            .collect();
        RelayStore::new(&context.paths.sqlite).record_ledger(rows).await;
        return;
    }
    if same_ident(&sync_message.location, &context.config.location) {
        let ours = context.config.archives_url();
        let theirs = sync_message.file_server_host.trim_end_matches('/');
        let ours_host = ours.trim_end_matches('/');
        if theirs != ours_host {
            context.conflicts.record_duplicate_location(
                &sync_message.location,
                &ours,
                &sync_message.file_server_host,
                "sync_on_own_location",
            );
        }
        return;
    }
    enqueue_sync_message(context, &sync_message, &msg_id).await;
}

pub(crate) fn reject_reason(context: &RelayContext, payload: &[u8]) -> Option<String> {
    let group_id = serde_json::from_slice::<SyncE3dFileMsg>(payload)
        .map(|msg| msg.group_id)
        .unwrap_or_default();
    protocol::verify_inbound_envelope(
        payload,
        None,
        &group_id,
        &context.config.group_id,
        context.config.shared_secret_opt(),
        context.config.require_signature,
    )
}

fn host_key(value: &str) -> &str { value.trim().trim_end_matches('/') }

fn hosts_differ(left: &str, right: &str) -> bool {
    let left = host_key(left);
    let right = host_key(right);
    !left.is_empty() && left != right
}

fn same_host(left: &str, right: &str) -> bool {
    let left = host_key(left);
    let right = host_key(right);
    !left.is_empty() && left == right
}

pub(crate) async fn handle_incoming_manifest(context: &RelayContext, topic: &str, payload: &[u8]) {
    let manifest: Manifest = match serde_json::from_slice(payload) {
        Ok(parsed) => parsed,
        Err(error) => {
            log::warn!("relay-manifest {topic} 无法解析，已跳过（{} 字节）: {error}", payload.len());
            return;
        }
    };
    let (topic_group, topic_location) = protocol::parse_manifest_topic(topic).unwrap_or(("", ""));
    if !topic_location.is_empty() && !same_ident(topic_location, &manifest.location) {
        log::warn!("relay-manifest 主题 {topic} 与清单 location={} 不一致，按清单内容记录", manifest.location);
    }
    let rejected = protocol::verify_inbound_envelope(
        payload,
        Some(topic_group),
        &manifest.group_id,
        &context.config.group_id,
        context.config.shared_secret_opt(),
        context.config.require_signature,
    );
    let own_echo = same_ident(&manifest.location, &context.config.location);
    if let Some(reason) = rejected {
        if !own_echo {
            store_peer_at(
                context.paths.sqlite.clone(),
                &context.conflicts,
                &manifest,
                payload,
                Some(&reason),
                context.clock.now_utc(),
            )
            .await;
        }
        log::warn!("relay-manifest 来自 {} 的清单被拒收: {reason}", manifest.location);
        return;
    }
    let our_host = context.config.archives_url();
    let self_host = same_host(&manifest.file_server_host, &our_host);
    if self_host && !own_echo {
        if forget_stored_self_at(context.paths.sqlite.clone(), &manifest.location, &our_host).await {
            context.conflicts.clear_dbnums_overlap(&manifest.location);
        }
        context.conflicts.clear_duplicate_location(&manifest.location);
        log::debug!("relay-manifest 忽略本站留在旧 location={} 上的清单", manifest.location);
        return;
    }
    if own_echo && hosts_differ(&manifest.file_server_host, &our_host) {
        // 重连可能按任意顺序收到旧保留主题和已更名站点的新清单。
        let store = context.store.clone();
        let host = manifest.file_server_host.clone();
        let group = manifest.group_id.clone();
        let location = manifest.location.clone();
        let ts = DateTime::parse_from_rfc3339(&manifest.generated_at).ok();
        let newer = tokio::task::spawn_blocking(move || {
            store.list_peers_ro().unwrap_or_default().iter().any(|p| {
                p.outcome == "ok" && serde_json::from_str::<Manifest>(&p.manifest).is_ok_and(|m| {
                    same_ident(&m.group_id, &group) && !same_ident(&m.location, &location)
                        && same_host(&m.file_server_host, &host)
                        && ts.is_some() && DateTime::parse_from_rfc3339(&m.generated_at).ok() > ts
                })
            })
        }).await.unwrap_or(false);
        if newer { return; }
        context.conflicts.record_duplicate_location(
            &manifest.location,
            &our_host,
            &manifest.file_server_host,
            "manifest_on_own_topic",
        );
    }
    if own_echo {
        return;
    }
    context.conflicts.peer_renamed(&context.config.location, &manifest.file_server_host);
    let overlap: Vec<u32> = manifest
        .location_dbs
        .iter()
        .copied()
        .filter(|db| context.config.location_dbs.contains(db))
        .collect();
    if overlap.is_empty() {
        context.conflicts.clear_dbnums_overlap(&manifest.location);
    } else {
        context.conflicts.record_dbnums_overlap(&manifest.location, &overlap);
    }
    store_peer_at(
        context.paths.sqlite.clone(),
        &context.conflicts,
        &manifest,
        payload,
        None,
        context.clock.now_utc(),
    )
    .await;
    let queued = reconcile(context, &manifest).await;
    if queued > 0 {
        log::info!("relay-manifest 来自 {} 的清单对账：{queued} 个文件入收件箱", manifest.location);
    } else {
        log::debug!("relay-manifest 来自 {} 的清单对账：无需补", manifest.location);
    }
}

async fn forget_stored_self_at(sqlite_path: PathBuf, location: &str, our_host: &str) -> bool {
    let location = location.to_string();
    let our_host = our_host.to_string();
    tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).forget_peer_if_matches(&location, |body| {
            let Ok(previous) = serde_json::from_str::<Manifest>(body) else {
                return false;
            };
            same_host(&previous.file_server_host, &our_host)
        })
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false)
}

async fn store_peer_at(
    sqlite_path: PathBuf,
    conflicts: &ConflictRegistry,
    manifest: &Manifest,
    payload: &[u8],
    rejected: Option<&str>,
    now: DateTime<Utc>,
) {
    let location = manifest.location.clone();
    let text = String::from_utf8_lossy(payload).to_string();
    let outcome = if rejected.is_some() { "rejected" } else { "ok" };
    let detail = rejected.map(str::to_string);
    let incoming_host = manifest.file_server_host.clone();
    let conflicts = conflicts.clone();
    let result = tokio::task::spawn_blocking(move || {
        let store = RelayStore::new(&sqlite_path);
        let prev = store
            .upsert_peer(&location, &text, outcome, detail.as_deref(), now)
            .map_err(|e| e.to_string())?;
        if outcome == "ok"
            && let Some(body) = prev
            && let Ok(previous) = serde_json::from_str::<Manifest>(&body)
            && hosts_differ(&previous.file_server_host, &incoming_host)
        {
            conflicts.record_duplicate_location(
                &location,
                &previous.file_server_host,
                &incoming_host,
                "peer_host_flip",
            );
        }
        Ok::<(), String>(())
    })
    .await;
    if let Ok(Err(error)) = result {
        log::warn!("relay-manifest 记对端清单失败: {error}");
    }
}

pub(crate) fn sanitize_rel_path(rel_path: &str) -> Option<PathBuf> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let mut clean = PathBuf::new();
    let mut count = 0usize;
    for seg in trimmed.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(':') {
            return None;
        }
        let mut comps = Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(std::path::Component::Normal(c)), None) => {
                clean.push(c);
                count += 1;
            }
            _ => return None,
        }
    }
    (count > 0).then_some(clean)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LocalCopy {
    pub present: bool,
    pub hash: Option<String>,
}

pub(crate) fn plan_reconcile(
    manifest: &Manifest,
    own_dbs: &BTreeSet<u32>,
    watermarks: &BTreeMap<u32, u32>,
    indexed: &BTreeMap<String, PathBuf>,
    roots: &[(String, PathBuf)],
    local: &BTreeMap<String, LocalCopy>,
) -> Vec<InboxItem> {
    // 同一个时钟刻度可以生成多份清单。区分升版和同会话修复，重复投递仍然幂等。
    let manifest_id = format!("{}{}:{}", MANIFEST_MSG_PREFIX, manifest.location, manifest.generated_at);
    let mut items = Vec::new();
    for entry in &manifest.owned {
        if own_dbs.contains(&entry.dbnum) {
            continue;
        }
        if let Some(have) = watermarks.get(&entry.dbnum)
            && *have >= entry.sesno
        {
            let needs_repair = match local.get(&entry.file_name) {
                Some(copy) if !copy.present => true,
                Some(copy) if *have == entry.sesno && !entry.hash.trim().is_empty() => copy
                    .hash
                    .as_deref()
                    .is_some_and(|hash| !hash.is_empty() && !hash.eq_ignore_ascii_case(entry.hash.trim())),
                _ => false,
            };
            if !needs_repair {
                continue;
            }
        }
        let target_path = match indexed.get(&entry.file_name) {
            Some(_) => None,
            None => {
                let Some((_, root)) = roots.iter().find(|(project, _)| *project == entry.project) else {
                    continue;
                };
                let Some(clean_rel) = sanitize_rel_path(&entry.rel_path) else {
                    continue;
                };
                Some(root.join(clean_rel).to_string_lossy().to_string())
            }
        };
        items.push(InboxItem {
            msg_id: format!("{manifest_id}:{}:{}", entry.sesno, entry.hash.trim().to_ascii_lowercase()),
            location: manifest.location.clone(),
            file_name: entry.file_name.clone(),
            dbnum: Some(entry.dbnum),
            url: entry.url.clone(),
            declared_hash: Some(entry.hash.clone()),
            declared_sesno: Some(entry.sesno),
            msg_timestamp: Some(manifest.generated_at.clone()),
            target_path,
        });
    }
    items
}

pub(crate) async fn reconcile(context: &RelayContext, manifest: &Manifest) -> usize {
    if !context.config.project_matches(&manifest.project_code)
        || !same_ident(&manifest.group_id, &context.config.group_id)
        || same_ident(&manifest.location, &context.config.location)
    {
        return 0;
    }
    let own_dbs: BTreeSet<u32> = context.config.location_dbs.iter().copied().collect();
    let sqlite = context.paths.sqlite.clone();
    let watermarks: BTreeMap<u32, u32> = match tokio::task::spawn_blocking(move || RelayStore::new(&sqlite).load_watermarks())
        .await
    {
        Ok(Ok(map)) => map.into_iter().map(|(dbnum, w)| (dbnum, w.sesno)).collect(),
        _ => BTreeMap::new(),
    };
    let indexed: BTreeMap<String, PathBuf> = context.files.snapshot();
    let roots = context.project_roots.as_slice();
    let local = {
        let probes: Vec<(String, PathBuf)> = manifest
            .owned
            .iter()
            .filter(|entry| !own_dbs.contains(&entry.dbnum))
            .filter(|entry| watermarks.get(&entry.dbnum).is_some_and(|have| *have >= entry.sesno))
            .filter_map(|entry| indexed.get(&entry.file_name).map(|path| (entry.file_name.clone(), path.clone())))
            .collect();
        let sqlite = context.paths.sqlite.clone();
        tokio::task::spawn_blocking(move || local_copies_blocking(&sqlite, &probes))
            .await
            .unwrap_or_default()
    };
    if context
        .store
        .reconcile_sessions(&context.activation, manifest, context.clock.now_utc())
        .is_err()
    {
        log::warn!("无法核对历史收件，等待下一次清单");
        return 0;
    }
    let items = plan_reconcile(manifest, &own_dbs, &watermarks, &indexed, roots, &local);
    if context.config.readonly_copies {
        protect_current_copies(manifest, &indexed, &local, &items);
    }
    if items.is_empty() {
        return 0;
    }
    for item in &items {
        if let Some(copy) = local.get(&item.file_name) {
            log::info!(
                "relay-manifest 对账：{} 需修复（{}），重新从 {} 拉取 sesno={}",
                item.file_name,
                if copy.present { "同 sesno 但 hash 与清单不符" } else { "水位在而文件不在盘上" },
                manifest.location,
                item.declared_sesno.unwrap_or_default()
            );
        }
    }
    enqueue_current(context, items)
        .await
        .iter()
        .filter(|o| matches!(o, EnqueueOutcome::Queued { .. } | EnqueueOutcome::Refreshed { .. }))
        .count()
}

fn protect_current_copies(
    manifest: &Manifest,
    indexed: &BTreeMap<String, PathBuf>,
    local: &BTreeMap<String, LocalCopy>,
    queued: &[InboxItem],
) {
    for entry in &manifest.owned {
        if !local.get(&entry.file_name).is_some_and(|copy| copy.present)
            || queued.iter().any(|item| item.file_name == entry.file_name)
        {
            continue;
        }
        if let Some(path) = indexed.get(&entry.file_name)
            && !is_readonly(path)
        {
            set_readonly(path, true);
            log::info!("relay-manifest 对账：{} 是 {} 的库、本站副本已对齐，设为只读", entry.file_name, manifest.location);
        }
    }
}

fn local_copies_blocking(sqlite_path: &Path, probes: &[(String, PathBuf)]) -> BTreeMap<String, LocalCopy> {
    let mut map = BTreeMap::new();
    for (file_name, path) in probes {
        let copy = if path.is_file() {
            match verify::cached_copy_hash_blocking_at(sqlite_path, path, file_name) {
                Ok(hash) => LocalCopy { present: true, hash: Some(hash) },
                Err(error) => {
                    log::debug!("relay-manifest 算本地副本 hash 失败 {}: {error}", path.display());
                    LocalCopy { present: true, hash: None }
                }
            }
        } else {
            LocalCopy { present: false, hash: None }
        };
        map.insert(file_name.clone(), copy);
    }
    map
}

pub(crate) async fn pull_all(context: &RelayContext) -> (usize, usize) {
    let peers = load_peers_at(context.paths.sqlite.clone()).await;
    let mut queued = 0;
    let mut considered = 0;
    for peer in peers.into_iter().filter(|peer| peer.outcome == "ok") {
        let Ok(manifest) = serde_json::from_str::<Manifest>(&peer.manifest) else {
            continue;
        };
        if !same_ident(&manifest.group_id, &context.config.group_id)
            || protocol::verify_inbound_envelope(
                peer.manifest.as_bytes(),
                None,
                &manifest.group_id,
                &context.config.group_id,
                context.config.shared_secret_opt(),
                context.config.require_signature,
            )
            .is_some()
        {
            continue;
        }
        considered += 1;
        queued += reconcile(context, &manifest).await;
    }
    (considered, queued)
}

pub(crate) async fn load_peers_at(sqlite_path: PathBuf) -> Vec<StoredPeer> {
    tokio::task::spawn_blocking(move || RelayStore::new(&sqlite_path).list_peers_ro())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnSummary {
    pub location: String,
    pub location_dbs: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerOwnedSummary {
    pub dbnum: u32,
    pub file_name: String,
    pub sesno: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerLagStatus {
    NeverReceived,
    Behind,
    Ahead,
    Synced,
    NoLocalWatermark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LagEntry {
    pub dbnum: u32,
    pub mine: Option<u32>,
    pub theirs: Option<u32>,
    pub lag: Option<i64>,
    pub status: PeerLagStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerManifestItem {
    pub location: String,
    pub group_id: String,
    pub project_code: String,
    pub location_dbs: Vec<u32>,
    pub file_server_host: String,
    pub relay_version: String,
    pub generated_at: String,
    pub received_at: String,
    pub age_secs: Option<i64>,
    pub stale: bool,
    pub outcome: String,
    pub detail: Option<String>,
    pub owned: Vec<PeerOwnedSummary>,
    pub held_count: usize,
    pub lag: Vec<LagEntry>,
    pub behind_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CorruptedPeerItem {
    pub location: String,
    pub outcome: String,
    pub detail: Option<String>,
    pub received_at: String,
    pub age_secs: Option<i64>,
    pub parse_error: bool,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum PeerItem {
    Valid(PeerManifestItem),
    Corrupted(CorruptedPeerItem),
}

impl PeerItem {
    pub fn location(&self) -> &str {
        match self {
            PeerItem::Valid(item) => &item.location,
            PeerItem::Corrupted(item) => &item.location,
        }
    }

    pub fn outcome(&self) -> &str {
        match self {
            PeerItem::Valid(item) => &item.outcome,
            PeerItem::Corrupted(item) => &item.outcome,
        }
    }

    pub fn is_stale(&self) -> bool {
        match self {
            PeerItem::Valid(item) => item.stale,
            PeerItem::Corrupted(item) => item.stale,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeersSnapshot {
    pub own: OwnSummary,
    pub items: Vec<PeerItem>,
    pub total: usize,
    pub warnings: Vec<ConflictWarning>,
    pub generated_at: String,
    pub relay_active: bool,
}

pub(crate) async fn peers_snapshot_at(
    sqlite_path: PathBuf,
    own_group: &str,
    own_location: &str,
    own_dbs: &[u32],
    manifest_interval_secs: u64,
    relay_active: bool,
    conflicts: &ConflictRegistry,
    now: DateTime<Utc>,
) -> PeersSnapshot {
    let peers = load_peers_at(sqlite_path.clone()).await;
    let last_broadcast: BTreeMap<u32, u32> = match tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).load_watermarks_ro()
    })
    .await
    {
        Ok(Ok(map)) => map.into_iter().map(|(dbnum, w)| (dbnum, w.sesno)).collect(),
        _ => BTreeMap::new(),
    };
    let mut snapshot = peers_snapshot_from(
        own_group,
        own_location,
        own_dbs,
        &last_broadcast,
        &peers,
        manifest_interval_secs,
        relay_active,
        now,
    );
    merge_conflict_warnings(&mut snapshot.warnings, conflicts.as_warnings());
    snapshot
}

fn merge_conflict_warnings(warnings: &mut Vec<ConflictWarning>, extra: Vec<ConflictWarning>) {
    for conflict in extra {
        let dup = warnings
            .iter()
            .any(|w| w.kind == conflict.kind && w.location == conflict.location);
        if !dup {
            warnings.push(conflict);
        }
    }
}

pub(crate) fn peers_snapshot_from(
    own_group: &str,
    own_location: &str,
    own_dbs: &[u32],
    own_watermarks: &BTreeMap<u32, u32>,
    peers: &[StoredPeer],
    manifest_interval_secs: u64,
    relay_active: bool,
    now: DateTime<Utc>,
) -> PeersSnapshot {
    let own_set: BTreeSet<u32> = own_dbs.iter().copied().collect();
    let stale_limit = (manifest_interval_secs as i64).saturating_mul(3);
    let mut items = Vec::new();
    let mut warnings = Vec::new();
    for peer in peers {
        let received = DateTime::parse_from_rfc3339(&peer.received_at).ok().map(|t| t.with_timezone(&Utc));
        let age_secs = received.map(|t| (now - t).num_seconds().max(0));
        let stale = age_secs.unwrap_or(0) > stale_limit;
        let manifest: Option<Manifest> = serde_json::from_str(&peer.manifest).ok();
        let Some(manifest) = manifest else {
            items.push(PeerItem::Corrupted(CorruptedPeerItem {
                location: peer.location.clone(),
                outcome: peer.outcome.clone(),
                detail: peer.detail.clone(),
                received_at: peer.received_at.clone(),
                age_secs,
                parse_error: true,
                stale,
            }));
            continue;
        };
        let (outcome, detail) = if same_ident(&manifest.group_id, own_group) {
            (peer.outcome.clone(), peer.detail.clone())
        } else {
            let detail = match peer.detail.as_deref() {
                Some(text) if text.contains("group_mismatch") => text.to_string(),
                Some(text) => format!("{text}; group_mismatch"),
                None => "rejected: group_mismatch".to_string(),
            };
            ("rejected".to_string(), Some(detail))
        };
        let held: BTreeMap<u32, u32> = manifest.held.iter().map(|h| (h.dbnum, h.sesno)).collect();
        let lag: Vec<LagEntry> = own_dbs
            .iter()
            .filter(|_| outcome == "ok")
            .map(|&dbnum| {
                let mine = own_watermarks.get(&dbnum).copied();
                let theirs = held.get(&dbnum).copied();
                let lag_val = match (mine, theirs) {
                    (Some(m), Some(t)) => Some(m as i64 - t as i64),
                    _ => None,
                };
                let status = match (mine, theirs) {
                    (Some(_), None) => PeerLagStatus::NeverReceived,
                    (Some(m), Some(t)) if t < m => PeerLagStatus::Behind,
                    (Some(m), Some(t)) if t > m => PeerLagStatus::Ahead,
                    (Some(_), Some(_)) => PeerLagStatus::Synced,
                    (None, _) => PeerLagStatus::NoLocalWatermark,
                };
                LagEntry { dbnum, mine, theirs, lag: lag_val, status }
            })
            .collect();
        let overlap: Vec<u32> = manifest.location_dbs.iter().copied().filter(|d| own_set.contains(d)).collect();
        if outcome == "ok" && same_ident(&manifest.location, own_location) {
            warnings.push(ConflictWarning {
                kind: "duplicate_location".into(),
                location: manifest.location.clone(),
                dbnums: Vec::new(),
            });
        }
        if outcome == "ok" && !overlap.is_empty() {
            warnings.push(ConflictWarning {
                kind: "dbnums_overlap".into(),
                location: manifest.location.clone(),
                dbnums: overlap,
            });
        }
        let behind_count = lag
            .iter()
            .filter(|l| matches!(l.status, PeerLagStatus::Behind | PeerLagStatus::NeverReceived))
            .count();
        items.push(PeerItem::Valid(PeerManifestItem {
            location: manifest.location,
            group_id: manifest.group_id,
            project_code: manifest.project_code,
            location_dbs: manifest.location_dbs,
            file_server_host: manifest.file_server_host,
            relay_version: manifest.relay_version,
            generated_at: manifest.generated_at,
            received_at: peer.received_at.clone(),
            age_secs,
            stale,
            outcome,
            detail,
            owned: manifest
                .owned
                .into_iter()
                .map(|o| PeerOwnedSummary { dbnum: o.dbnum, file_name: o.file_name, sesno: o.sesno })
                .collect(),
            held_count: manifest.held.len(),
            lag,
            behind_count,
        }));
    }
    let total = items.len();
    PeersSnapshot {
        own: OwnSummary { location: own_location.to_string(), location_dbs: own_dbs.to_vec() },
        items,
        total,
        warnings,
        generated_at: now.to_rfc3339(),
        relay_active,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RelayConfig, RelayPaths};
    use crate::protocol::{HeldEntry, MANIFEST_VERSION, OwnedEntry};

    fn item(msg_id: &str, file: &str, sesno: Option<u32>) -> InboxItem {
        InboxItem {
            msg_id: msg_id.into(),
            location: "site-a".into(),
            file_name: file.into(),
            dbnum: Some(6000),
            url: format!("http://a/assets/archives/{file}.cba"),
            declared_hash: Some("abc".into()),
            declared_sesno: sesno,
            msg_timestamp: None,
            target_path: None,
        }
    }

    fn ts(secs: i64) -> DateTime<Utc> { DateTime::<Utc>::from_timestamp(1_700_000_000 + secs, 0).unwrap() }

    fn manifest() -> Manifest {
        Manifest {
            version: MANIFEST_VERSION,
            group_id: "scb-main".into(),
            location: "site-a".into(),
            project_code: "1516".into(),
            location_dbs: vec![6000, 6001],
            file_server_host: "http://a:4100/assets/archives".into(),
            relay_version: "0.1".into(),
            generated_at: "2026-11-06T10:00:00Z".into(),
            owned: vec![
                OwnedEntry { dbnum: 6000, file_name: "scb6000_0001".into(), project: "SCB".into(), rel_path: "scb000/scb6000_0001".into(), sesno: 33, hash: "h33".into(), url: "http://a/x.s33.cba".into() },
                OwnedEntry { dbnum: 6001, file_name: "scb6001_0001".into(), project: "SCB".into(), rel_path: "scb000/scb6001_0001".into(), sesno: 7, hash: "h7".into(), url: "http://a/y.s7.cba".into() },
                OwnedEntry { dbnum: 6002, file_name: "zdj6002_0001".into(), project: "ZDJ".into(), rel_path: "zdj000/zdj6002_0001".into(), sesno: 2, hash: "h2".into(), url: "http://a/z.s2.cba".into() },
            ],
            held: vec![
                HeldEntry { dbnum: 6000, file_name: "scb6000_0001".into(), sesno: 33 },
                HeldEntry { dbnum: 7000, file_name: "scb7000_0001".into(), sesno: 5 },
            ],
            sig: String::new(),
        }
    }

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_secs(1), 4);
        assert_eq!(backoff_secs(2), 8);
        assert_eq!(backoff_secs(3), 16);
        assert_eq!(backoff_secs(7), 256);
        assert_eq!(backoff_secs(8), 300);
        assert_eq!(backoff_secs(40), 300);
    }

    #[test]
    fn enqueue_dedupes_and_supersedes() {
        let store = RelayStore::in_memory().unwrap();
        let now = ts(0);
        let first = store.enqueue_inbox_blocking(&[item("m1", "scb6000_0001", Some(33))], now).unwrap();
        let EnqueueOutcome::Queued { id: first_id, superseded } = &first[0] else { panic!("{first:?}") };
        assert_eq!(*superseded, 0);
        let first_id = first_id.clone();
        assert_eq!(
            store.enqueue_inbox_blocking(&[item("m1", "scb6000_0001", Some(33))], now).unwrap()[0],
            EnqueueOutcome::Duplicate { id: first_id.clone() }
        );
        let mut moved = item("m2", "scb6000_0001", Some(33));
        moved.url = "http://b/assets/archives/scb6000_0001.s33.cba".into();
        assert_eq!(
            store.enqueue_inbox_blocking(&[moved.clone()], now).unwrap()[0],
            EnqueueOutcome::Refreshed { id: first_id.clone() }
        );
        let refreshed = store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap();
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].url, moved.url);
        assert_eq!(refreshed[0].msg_id, "m2");
        store.claim_next_inbox(now).unwrap().unwrap();
        assert_eq!(
            store.enqueue_inbox_blocking(&[item("m2b", "scb6000_0001", Some(33))], now).unwrap()[0],
            EnqueueOutcome::Duplicate { id: first_id.clone() }
        );
        store.fail_inbox(&first_id, 1, now, "clone_failed", "x", false, now).unwrap();
        let newer = store.enqueue_inbox_blocking(&[item("m3", "scb6000_0001", Some(34))], ts(1)).unwrap();
        let EnqueueOutcome::Queued { superseded, .. } = newer[0] else { panic!("{newer:?}") };
        assert_eq!(superseded, 1);
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!(counts.pending, 1);
        assert_eq!(counts.retrying, 0);
        let states: Vec<_> = store
            .list_inbox_ro(None, 10)
            .unwrap()
            .into_iter()
            .map(|r| (r.declared_sesno, r.state))
            .collect();
        assert!(states.contains(&(Some(33), InboxState::Superseded)));
        assert!(states.contains(&(Some(34), InboxState::Pending)));
        let EnqueueOutcome::Queued { superseded, .. } =
            store.enqueue_inbox_blocking(&[item("m4", "scb6001_0001", None)], now).unwrap()[0]
        else {
            panic!()
        };
        assert_eq!(superseded, 0);
    }

    #[test]
    fn manifest_item_does_not_hijack_pending_broadcast_row() {
        let store = RelayStore::in_memory().unwrap();
        let now = ts(0);
        let EnqueueOutcome::Queued { id, .. } = &store
            .enqueue_inbox_blocking(&[item("ef3620aef6e4170a89b09f9d9b492037", "scb6003_0001", Some(5))], now)
            .unwrap()[0]
        else {
            panic!()
        };
        let id = id.clone();
        let mut manifest_item = item("manifest:sim-a:2026-11-06T19:05:30Z", "scb6003_0001", Some(5));
        manifest_item.url = "http://a/assets/archives/scb6003_0001.s5.cba?e=1&t=2".into();
        assert_eq!(
            store.enqueue_inbox_blocking(&[manifest_item.clone()], now).unwrap()[0],
            EnqueueOutcome::Duplicate { id: id.clone() }
        );
        let row = &store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap()[0];
        assert_eq!(row.msg_id, "ef3620aef6e4170a89b09f9d9b492037");
        assert!(row.url.ends_with("scb6003_0001.cba"));
        let mut changed = manifest_item;
        changed.declared_hash = Some("def".into());
        assert_eq!(
            store.enqueue_inbox_blocking(&[changed], now).unwrap()[0],
            EnqueueOutcome::Refreshed { id }
        );
        assert_eq!(
            store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap()[0].declared_hash.as_deref(),
            Some("def")
        );
    }

    #[test]
    fn claim_fail_retry_dead_lifecycle() {
        let store = RelayStore::in_memory().unwrap();
        let EnqueueOutcome::Queued { id, .. } = &store
            .enqueue_inbox_blocking(&[item("m1", "f", Some(1))], ts(0))
            .unwrap()[0]
        else {
            panic!()
        };
        let id = id.clone();
        assert!(store.claim_next_inbox(ts(-1)).unwrap().is_none());
        let claimed = store.claim_next_inbox(ts(0)).unwrap().unwrap();
        assert_eq!(claimed.id, id);
        assert_eq!(claimed.state, InboxState::Running);
        assert!(store.claim_next_inbox(ts(0)).unwrap().is_none());
        store.fail_inbox(&id, 1, ts(4), "clone_failed", "boom", false, ts(0)).unwrap();
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!((counts.pending, counts.retrying, counts.dead), (1, 1, 0));
        assert!(store.claim_next_inbox(ts(3)).unwrap().is_none());
        let again = store.claim_next_inbox(ts(4)).unwrap().unwrap();
        assert_eq!(again.attempts, 1);
        assert_eq!(again.last_error.as_deref(), Some("boom"));
        store.fail_inbox(&id, 12, ts(10), "hash_mismatch", "still bad", true, ts(5)).unwrap();
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!((counts.pending, counts.dead), (0, 1));
        assert!(store.claim_next_inbox(ts(100)).unwrap().is_none());
        assert!(store.retry_inbox(&id, ts(6)).unwrap());
        let retried = store.claim_next_inbox(ts(6)).unwrap().unwrap();
        assert_eq!(retried.attempts, 0);
        store
            .settle_inbox_and_ledger(
                &id,
                &[],
                &InboxSettlement::Complete { status: "ok" },
                ts(7),
                None,
                ts(7),
            )
            .unwrap();
        let counts = store.inbox_counts_ro().unwrap();
        assert_eq!((counts.pending, counts.running, counts.done), (0, 0, 1));
        assert!(!store.retry_inbox(&id, ts(8)).unwrap());
        assert!(!store.retry_inbox("nope", ts(8)).unwrap());
    }

    #[test]
    fn recover_running_and_prune() {
        let store = RelayStore::in_memory().unwrap();
        let EnqueueOutcome::Queued { id, .. } = &store
            .enqueue_inbox_blocking(&[item("m1", "f", Some(1))], ts(0))
            .unwrap()[0]
        else {
            panic!()
        };
        let id = id.clone();
        store.claim_next_inbox(ts(0)).unwrap().unwrap();
        assert_eq!(store.recover_running_and_prune_inbox(7, ts(1)).unwrap(), (1, 0));
        assert_eq!(store.claim_next_inbox(ts(1)).unwrap().map(|r| r.id), Some(id.clone()));
        store
            .settle_inbox_and_ledger(
                &id,
                &[],
                &InboxSettlement::Complete { status: "ok" },
                ts(2),
                None,
                ts(2),
            )
            .unwrap();
        assert_eq!(store.recover_running_and_prune_inbox(7, ts(3)).unwrap(), (0, 0));
        assert_eq!(store.recover_running_and_prune_inbox(7, ts(8 * 86_400)).unwrap(), (0, 1));
        assert_eq!(store.inbox_counts_ro().unwrap().done, 0);
    }

    #[test]
    fn enqueue_keeps_the_download_query() {
        let store = RelayStore::in_memory().unwrap();
        let mut queued = item("m-token", "scb6000_0001", Some(9));
        queued.url = "http://a/api/v1/collab/archives/scb6000_0001.s9.cba?e=1&t=secret-token".into();
        let EnqueueOutcome::Queued { id, .. } = &store.enqueue_inbox_blocking(&[queued.clone()], ts(0)).unwrap()[0] else {
            panic!()
        };
        let row = &store.list_inbox_ro(Some(InboxState::Pending), 10).unwrap()[0];
        assert_eq!(row.id, *id);
        assert_eq!(row.url, queued.url);
    }

    #[tokio::test]
    async fn settle_at_writes_inbox_and_ledger_in_single_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = dir.path().join("relay.sqlite");
        let store = RelayStore::new(&sqlite);
        let id = {
            let outcomes = store
                .enqueue_inbox_blocking(&[item("m-atomic", "scb6000_0001", Some(11))], ts(0))
                .unwrap();
            let EnqueueOutcome::Queued { id, .. } = &outcomes[0] else { panic!() };
            store.claim_next_inbox(ts(0)).unwrap().unwrap();
            id.clone()
        };
        let row = list_at(sqlite.clone(), Some(InboxState::Running), 10)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        settle_at(
            sqlite.clone(),
            row,
            LandOutcome::Landed { status: VerifyStatus::Ok, detail: Some("hash=ok".into()), sesno_seen: Some(11) },
            12,
            ts(1),
        )
        .await;
        let snapshot = store.read_activity_ro(dir.path(), 10);
        assert_eq!(snapshot.landed.len(), 1);
        assert_eq!(snapshot.landed[0].outcome, "landed");
        let rows = store.list_inbox_ro(Some(InboxState::Done), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
    }

    #[test]
    fn swap_keeps_backups_and_restores_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scb6000_0001");
        std::fs::write(&path, b"old").unwrap();
        let incoming = incoming_path(&path);
        std::fs::write(&incoming, b"new").unwrap();
        let backup = swap_in_place(&path, &incoming, 2, ts(0)).unwrap().unwrap();
        assert!(!super::super::landing::is_active(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read(&backup).unwrap(), b"old");
        assert!(!incoming.exists());

        for (step, content) in [b"v3".as_slice(), b"v4".as_slice()].into_iter().enumerate() {
            std::thread::sleep(Duration::from_millis(1100));
            std::fs::write(&incoming, content).unwrap();
            swap_in_place(&path, &incoming, 2, ts(10 + step as i64)).unwrap();
        }
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".bak."))
            .count();
        assert_eq!(backups, 2);
        assert_eq!(std::fs::read(&path).unwrap(), b"v4");
        let before = std::fs::read(&path).unwrap();
        assert_eq!(swap_in_place(&path, &incoming, 2, ts(20)).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert!(!super::super::landing::is_active(&path));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn readonly_copies_swap_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aps250100_0001");
        std::fs::write(&path, b"v1").unwrap();
        set_readonly(&path, true);
        assert!(is_readonly(&path));
        assert!(std::fs::write(&path, b"x").is_err());
        let incoming = incoming_path(&path);
        std::fs::write(&incoming, b"v2").unwrap();
        let backup = swap_in_place(&path, &incoming, 1, ts(0)).unwrap().unwrap();
        set_readonly(&path, true);
        assert!(is_readonly(&backup));
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(&incoming, b"v3").unwrap();
        swap_in_place(&path, &incoming, 1, ts(5)).unwrap();
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().contains(".bak."))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"v3");
        set_readonly(&path, false);
        assert!(!is_readonly(&path));
    }

    #[test]
    fn local_ahead_decision_tells_stale_replay_from_foreign_edit() {
        use LocalAheadDecision::*;
        assert_eq!(decide_local_ahead(16, 16, Some(16)), Land);
        assert_eq!(decide_local_ahead(16, 17, Some(16)), Land);
        assert_eq!(decide_local_ahead(17, 16, Some(17)), SkipStale);
        assert_eq!(decide_local_ahead(17, 16, None), SkipStale);
        assert_eq!(decide_local_ahead(18, 17, Some(17)), RevertForeignEdit);
        assert_eq!(decide_local_ahead(18, 16, Some(17)), SkipStale);
    }

    #[test]
    fn reject_reason_flags_group_mismatch_and_keeps_string_timestamp() {
        let config = Arc::new(RelayConfig::for_test("scb-main", "site-a"));
        let secret = config.shared_secret_opt().unwrap();
        let context = RelayContext::for_test(Arc::clone(&config), RelayPaths::under("relay-test"), Vec::new());
        let mut msg = SyncE3dFileMsg::new(
            vec!["scb6001_0001".into()],
            vec!["h".into()],
            config.archives_url(),
            "site-b".into(),
            config.group_id.clone(),
        );
        assert!(DateTime::parse_from_rfc3339(&msg.timestamp).is_ok());
        msg.sig = protocol::sign(&msg, secret);
        assert_eq!(reject_reason(&context, &serde_json::to_vec(&msg).unwrap()), None);
        msg.group_id = "SCB-MAIN".into();
        msg.sig = protocol::sign(&msg, secret);
        assert_eq!(reject_reason(&context, &serde_json::to_vec(&msg).unwrap()), None);
        msg.group_id = "other-group".into();
        msg.sig = protocol::sign(&msg, secret);
        assert!(reject_reason(&context, &serde_json::to_vec(&msg).unwrap()).unwrap().contains("group_mismatch"));
    }

    #[tokio::test]
    async fn land_inbox_item_skips_unindexed_target_outside_project_roots() {
        let dir = tempfile::tempdir().unwrap();
        let root_dir = dir.path().join("SCB");
        std::fs::create_dir_all(&root_dir).unwrap();
        let escape_dir = dir.path().join("escaped_dir");
        let escape_target = escape_dir.join("evil_0001");
        let config = Arc::new(RelayConfig::for_test("scb-main", "site-a"));
        let context = RelayContext::for_test(config, RelayPaths::under(dir.path().join("relay")), vec![("SCB".into(), root_dir)]);
        let row = InboxRow {
            started_at: None,
            finished_at: None,
            settled_at: None,
            settle_attempts: 0,
            group_id: None,
            receiver: None,
            project_code: None,
            id: "id-1".into(),
            msg_id: "manifest:site-b:t".into(),
            location: "site-b".into(),
            file_name: "scb6001_0001".into(),
            dbnum: Some(6001),
            url: "http://127.0.0.1:9/x.cba".into(),
            declared_hash: Some("h".into()),
            declared_sesno: Some(1),
            msg_timestamp: Some("2026-11-30T00:00:00Z".into()),
            target_path: Some(escape_target.to_string_lossy().into_owned()),
            state: InboxState::Pending,
            attempts: 0,
            next_retry_at: "2026-11-30T00:00:00Z".into(),
            last_error: None,
            last_status: None,
            created_at: "2026-11-30T00:00:00Z".into(),
            updated_at: "2026-11-30T00:00:00Z".into(),
        };
        let outcome = land_inbox_item(&context, &row, 2).await;
        assert!(matches!(outcome, LandOutcome::Skipped { ref reason } if reason.contains("unsafe_target_path")));
        assert!(!escape_dir.exists());
    }

    #[tokio::test]
    async fn download_failure_does_not_leak_url_token_into_store_or_errors() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path().join("relay"));
        paths.ensure_dirs().unwrap();
        let root_dir = dir.path().join("SCB");
        std::fs::create_dir_all(&root_dir).unwrap();
        let store = RelayStore::new(&paths.sqlite);
        store.ensure_schema_blocking().unwrap();
        let target = root_dir.join("scb7001_0001");
        let item = InboxItem {
            msg_id: "m-sentinel".into(),
            location: "site-b".into(),
            file_name: "scb7001_0001".into(),
            dbnum: None,
            url: "http://127.0.0.1:1/scb7001_0001.cba?e=9999999999&t=SENTINEL_TOKEN".into(),
            declared_hash: None,
            declared_sesno: None,
            msg_timestamp: None,
            target_path: Some(target.display().to_string()),
        };
        let outcomes = enqueue_at(paths.sqlite.clone(), vec![item], ts(0)).await;
        let EnqueueOutcome::Queued { id, .. } = &outcomes[0] else { panic!("{outcomes:?}") };
        let row = list_at(paths.sqlite.clone(), None, 10).await.unwrap().into_iter().find(|r| &r.id == id).unwrap();
        let config = Arc::new(RelayConfig::for_test("scb-main", "site-a"));
        let context = RelayContext::for_test(config, paths.clone(), vec![("SCB".into(), root_dir)]);
        let outcome = land_inbox_item(&context, &row, 2).await;
        let LandOutcome::Retry { error, .. } = &outcome else { panic!("{outcome:?}") };
        assert!(!error.contains("SENTINEL_TOKEN") && !error.contains("t="), "{error}");
        settle_at(paths.sqlite.clone(), row, outcome, 12, ts(1)).await;
        let rows = list_at(paths.sqlite.clone(), None, 10).await.unwrap();
        let settled = rows.iter().find(|r| &r.id == id).unwrap();
        let last_err = settled.last_error.as_deref().unwrap_or("");
        assert!(!last_err.contains("SENTINEL_TOKEN") && !last_err.contains("t="), "{last_err}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clone_progress_records_at_least_three_monotonic_percentages() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("scb6000_0001.s113.cba");
        let source = dir.path().join("scb6000_0001");
        let data = {
            let mut x = 0x047_5c3_u64;
            let mut out = Vec::with_capacity(512 * 1024);
            while out.len() < 512 * 1024 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                out.extend_from_slice(&x.to_le_bytes());
            }
            out.truncate(512 * 1024);
            out
        };
        std::fs::write(&source, &data).unwrap();
        super::super::cba::execute_compress(super::super::cba::CompressOptions::new(&source, &archive_path, dir.path()))
            .await
            .unwrap();
        let bytes = Arc::new(std::fs::read(&archive_path).unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let body_arc = Arc::clone(&bytes);
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let data = Arc::clone(&body_arc);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 { return; }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let head = req.starts_with("HEAD ");
                    let range = req.lines().find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("range").then(|| v.trim().to_string())
                    });
                    let total = data.len();
                    let (status, start, end) = match range.and_then(|r| r.strip_prefix("bytes=").map(str::to_string)) {
                        Some(spec) => {
                            let (s, e) = spec.split_once('-').unwrap();
                            let s: usize = s.parse().unwrap_or(0);
                            let e: usize = if e.is_empty() { total - 1 } else { e.parse::<usize>().unwrap_or(total - 1).min(total - 1) };
                            ("206 Partial Content", s, e)
                        }
                        None => ("200 OK", 0, total - 1),
                    };
                    let slice = &data[start..=end];
                    let mut resp = format!(
                        "HTTP/1.1 {status}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n",
                        slice.len()
                    );
                    if status.starts_with("206") {
                        resp.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
                    }
                    resp.push_str("\r\n");
                    let _ = stream.write_all(resp.as_bytes()).await;
                    if !head { let _ = stream.write_all(slice).await; }
                });
            }
        });
        let url = format!("http://127.0.0.1:{port}/scb6000_0001.s113.cba");
        let tracker = ActivityTracker::default();
        let row = InboxRow {
            started_at: None,
            finished_at: None,
            settled_at: None,
            settle_attempts: 0,
            group_id: None,
            receiver: None,
            project_code: None,
            id: "sc3-progress".into(),
            msg_id: "m-sc3".into(),
            location: "yi-scb".into(),
            file_name: "scb6000_0001".into(),
            dbnum: Some(6000),
            url: url.clone(),
            declared_hash: None,
            declared_sesno: Some(113),
            msg_timestamp: None,
            target_path: None,
            state: InboxState::Running,
            attempts: 0,
            next_retry_at: String::new(),
            last_error: None,
            last_status: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let _guard = tracker.begin(&row);
        tracker.set_stage(&row.id, super::super::activity::Stage::Download);
        let pcts = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        let pcts_cb = Arc::clone(&pcts);
        let tracker_cb = tracker.clone();
        let out_path = dir.path().join("cloned_scb6000_0001");
        let mut opts = super::super::cba::CloneOptions::new_remote(&url, &out_path).unwrap();
        opts.seed_output = false;
        opts.seed_files.clear();
        opts.progress = super::super::cba::CloneProgress::with_callback(Arc::new(move |done, total| {
            tracker_cb.set_bytes(&row.id, done, total);
            if let Some(cur) = tracker_cb.current()
                && let Some(tot) = cur.bytes_total
                && tot > 0
            {
                pcts_cb.lock().unwrap().push((cur.bytes_done * 100) / tot);
            }
        }));
        assert!(super::super::cba::execute_clone(opts).await.unwrap());
        assert_eq!(std::fs::read(&out_path).unwrap(), data);
        let vals = pcts.lock().unwrap().clone();
        let mut prev = 0u64;
        let mut distinct = BTreeSet::new();
        for p in &vals {
            assert!(*p >= prev && *p <= 100, "{vals:?}");
            prev = *p;
            distinct.insert(*p);
        }
        assert!(distinct.len() >= 3, "{distinct:?}");
        assert_eq!(*vals.last().unwrap(), 100);
        server.abort();
    }

    #[test]
    fn plan_reconcile_picks_behind_and_missing_files_only() {
        let m = manifest();
        let own: BTreeSet<u32> = [7000].into_iter().collect();
        let mut watermarks = BTreeMap::new();
        watermarks.insert(6000u32, 33u32);
        let mut indexed = BTreeMap::new();
        indexed.insert("scb6000_0001".to_string(), PathBuf::from("project/SCB/scb000/scb6000_0001"));
        let roots = vec![("SCB".to_string(), PathBuf::from("project/SCB"))];
        let local = BTreeMap::new();
        let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].file_name, "scb6001_0001");
        assert_eq!(items[0].declared_sesno, Some(7));

        watermarks.insert(6000, 30);
        let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
        assert_eq!(items.iter().find(|i| i.file_name == "scb6000_0001").unwrap().target_path, None);
    }

    #[test]
    fn plan_reconcile_repairs_damaged_or_missing_copies_at_or_above_watermark() {
        let m = manifest();
        let own: BTreeSet<u32> = [7000].into_iter().collect();
        let mut watermarks = BTreeMap::new();
        watermarks.insert(6000u32, 33u32);
        let mut indexed = BTreeMap::new();
        indexed.insert("scb6000_0001".to_string(), PathBuf::from("project/SCB/scb000/scb6000_0001"));
        let roots = vec![("SCB".to_string(), PathBuf::from("project/SCB"))];
        let pick = |local: &BTreeMap<String, LocalCopy>| {
            plan_reconcile(&m, &own, &watermarks, &indexed, &roots, local)
                .into_iter()
                .filter(|i| i.file_name == "scb6000_0001")
                .collect::<Vec<_>>()
        };
        let mut local = BTreeMap::new();
        local.insert("scb6000_0001".to_string(), LocalCopy { present: true, hash: Some("H33".into()) });
        assert!(pick(&local).is_empty());
        local.insert("scb6000_0001".to_string(), LocalCopy { present: true, hash: Some("deadbeef".into()) });
        assert_eq!(pick(&local).len(), 1);
        local.insert("scb6000_0001".to_string(), LocalCopy { present: false, hash: None });
        assert_eq!(pick(&local).len(), 1);
    }

    #[test]
    fn peers_view_computes_lag_and_warnings() {
        let m = manifest();
        let peers = vec![StoredPeer {
            location: "site-a".into(),
            manifest: serde_json::to_string(&m).unwrap(),
            outcome: "ok".into(),
            detail: None,
            received_at: "2026-11-06T10:00:30Z".into(),
        }];
        let mut mine = BTreeMap::new();
        mine.insert(7000u32, 9u32);
        mine.insert(7001, 3);
        let now = DateTime::parse_from_rfc3339("2026-11-06T10:01:30Z").unwrap().with_timezone(&Utc);
        let snap = peers_snapshot_from("scb-main", "site-b", &[7000, 7001, 6001], &mine, &peers, 300, true, now);
        let view = serde_json::to_value(&snap).unwrap();
        assert_eq!(view["relay_active"], true);
        assert_eq!(view["items"][0]["lag"][0]["status"], "behind");
        assert_eq!(view["items"][0]["lag"][1]["status"], "never_received");
        assert_eq!(view["warnings"][0]["kind"], "dbnums_overlap");
    }

    #[tokio::test]
    async fn rejected_manifests_are_diagnostics_not_new_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path().join("relay"));
        paths.ensure_dirs().unwrap();
        RelayStore::new(&paths.sqlite).ensure_schema_blocking().unwrap();
        let mut config = RelayConfig::for_test("scb-main", "site-b");
        config.location_dbs = vec![6001];
        config.shared_secret.clear();
        config.require_signature = false;
        let context = RelayContext::for_test(Arc::new(config), paths.clone(), Vec::new());
        let mut m = manifest();
        m.group_id = "other".into();
        m.owned.clear();
        let wire = serde_json::to_vec(&m).unwrap();
        handle_incoming_manifest(&context, "Sync/E3d/other/manifest/site-a", &wire).await;
        let peers = load_peers_at(paths.sqlite.clone()).await;
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].outcome, "rejected");
        assert_eq!(pull_all(&context).await, (0, 0));
        assert!(context.conflicts.as_warnings().is_empty(), "拒收清单改变了实时冲突");
        let view = peers_snapshot_from(
            "scb-main", "site-b", &[6001], &BTreeMap::new(), &peers, 300, true, Utc::now(),
        );
        assert!(view.warnings.is_empty(), "重新读取拒收清单产生了冲突");
    }

    #[tokio::test]
    async fn rejection_cannot_clear_a_live_overlap_or_invent_a_host_flip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path().join("relay"));
        paths.ensure_dirs().unwrap();
        RelayStore::new(&paths.sqlite).ensure_schema_blocking().unwrap();
        let mut config = RelayConfig::for_test("scb-main", "site-b");
        config.location_dbs = vec![6001];
        config.shared_secret.clear();
        config.require_signature = false;
        let context = RelayContext::for_test(Arc::new(config), paths.clone(), Vec::new());
        let mut m = manifest();
        m.owned.clear();
        let topic = "Sync/E3d/scb-main/manifest/site-a";
        handle_incoming_manifest(&context, topic, &serde_json::to_vec(&m).unwrap()).await;
        assert_eq!(context.conflicts.as_warnings().len(), 1);
        let host = m.file_server_host.clone();
        m.group_id = "other".into();
        m.location_dbs.clear();
        m.file_server_host = context.config.archives_url();
        handle_incoming_manifest(&context, topic, &serde_json::to_vec(&m).unwrap()).await;
        let warnings = context.conflicts.as_warnings();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, "dbnums_overlap");
        assert_eq!(pull_all(&context).await, (0, 0));
        m.group_id = "scb-main".into();
        m.file_server_host = host;
        handle_incoming_manifest(&context, topic, &serde_json::to_vec(&m).unwrap()).await;
        assert!(context.conflicts.as_warnings().is_empty());
    }

    #[test]
    fn snapshot_rechecks_group_before_deriving_warnings() {
        let m = manifest();
        let peer = StoredPeer {
            location: m.location.clone(),
            manifest: serde_json::to_string(&m).unwrap(),
            outcome: "ok".into(),
            detail: None,
            received_at: m.generated_at.clone(),
        };
        let view = peers_snapshot_from(
            "new-group", &m.location, &[6001], &BTreeMap::new(), &[peer], 300, true, Utc::now(),
        );
        assert!(view.warnings.is_empty(), "其他组不能声明本组重名或自有库冲突");
        assert_eq!(serde_json::to_value(view).unwrap()["items"][0]["outcome"], "rejected");
    }

    #[tokio::test]
    async fn changed_location_does_not_keep_a_stale_duplicate_warning() {
        let dir = tempfile::tempdir().unwrap();
        let relay_paths = RelayPaths::under(dir.path().join("relay"));
        relay_paths.ensure_dirs().unwrap();
        RelayStore::new(&relay_paths.sqlite).ensure_schema_blocking().unwrap();
        let mut config = RelayConfig::for_test("stkgrp", "stkb");
        config.shared_secret.clear();
        config.require_signature = false;
        config.location_dbs = vec![6003];
        config.advertise_base = "http://10.8.8.8:9".into();
        let our_host = config.archives_url();
        let context = RelayContext::for_test(Arc::new(config), relay_paths.clone(), Vec::new());
        let conflicts = &context.conflicts;
        let peer_host = "http://10.9.9.9:9/api/v1/collab/archives";
        let topic = |location: &str| format!("Sync/E3d/stkgrp/manifest/{location}");
        let wire = |location: &str, host: &str, dbs: &[u32]| {
            serde_json::to_vec(&Manifest {
                version: MANIFEST_VERSION,
                group_id: "stkgrp".into(),
                location: location.into(),
                project_code: "SCB".into(),
                location_dbs: dbs.to_vec(),
                file_server_host: host.into(),
                relay_version: "0".into(),
                generated_at: "2026-11-24T00:00:00Z".into(),
                owned: Vec::new(),
                held: Vec::new(),
                sig: String::new(),
            })
            .unwrap()
        };
        let warns = |kind: &str, loc: &str| {
            conflicts.as_warnings().iter().any(|w| w.kind == kind && w.location == loc)
        };
        handle_incoming_manifest(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002, 6003])).await;
        assert!(warns("dbnums_overlap", "stkp"));
        handle_incoming_manifest(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002])).await;
        assert!(!warns("dbnums_overlap", "stkp"));
        handle_incoming_manifest(&context, &topic("STKB"), &wire("STKB", peer_host, &[6002])).await;
        assert!(warns("duplicate_location", "STKB"));
        handle_incoming_manifest(&context, &topic("stkb"), &wire("stkb", &our_host, &[6003])).await;
        assert!(warns("duplicate_location", "STKB"), "本站回声不能证明对端已更名");
        handle_incoming_manifest(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002])).await;
        assert!(conflicts.as_warnings().is_empty());
    }

    #[test]
    fn plan_reconcile_rejects_rooted_drive_unc_and_dot_rel_paths() {
        let mut m = manifest();
        let own: BTreeSet<u32> = [7000].into_iter().collect();
        let watermarks = BTreeMap::new();
        let indexed = BTreeMap::new();
        let roots = vec![("SCB".to_string(), PathBuf::from(r"D:\project\SCB"))];
        let local = BTreeMap::new();
        for bad in [
            r"C:\Windows\evil.db", "C:/Windows/evil.db", r"\evil\db", "/etc/passwd",
            r"\\server\share\db", "sub/../escape", ".", "", "   ", "sub/file:stream",
        ] {
            m.owned[1].rel_path = bad.into();
            let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
            assert!(items.iter().all(|i| i.file_name != "scb6001_0001"));
        }
        m.owned[1].rel_path = "sub/scb6001_0001".into();
        let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
        assert!(PathBuf::from(items.iter().find(|i| i.file_name == "scb6001_0001").unwrap().target_path.as_deref().unwrap()).starts_with(r"D:\project\SCB"));
    }
}
