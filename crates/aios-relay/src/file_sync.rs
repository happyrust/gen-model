//! MQTT 只承载源 db 文件分发，不参与增量提交。
//! 发布端：中继轮询（`watch`）判定有变更 → 本模块压缩 CBA → `Sync/E3d/<group_id>` 广播 → 台账 `outbound`。
//! 落盘（P0-2）：clone 到 `<文件>.incoming`（以现有文件为 seed，只下差异块）→ hash / e3d-io / sesno

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use super::activity::ActivityTracker;
use super::clock::Clock;
use super::config::{MqttIdentity, RelayConfig, RelayPaths, same_ident};
use super::inbox::{self, InboxItem, InboxRow};
use super::protocol::{self, SyncE3dFileMsg};
use super::runtime::{RelayContext, SharedContext};
use super::store::{ChangeEntry, DiffStatus, DiffTally, Direction, LedgerRow, RelayStore, VerifyStatus};
use super::transport::new_mqtt_inst_for;
use super::verify;

/// 发布端每个库保留的版本化 CBA 个数（`<name>.s<sesno>.cba`）。
pub const CBA_VERSIONS_KEEP: usize = 2;

/// 一次广播里的一个源文件，以及随它进台账的信息。
/// e3d-io 读到的 sesno 与会话 diff。
#[derive(Debug, Clone)]
pub struct PublishSourceFile {
    pub path: std::path::PathBuf,
    /// 该文件此刻的 latest sesno；写进 `SyncE3dFileMsg.file_sesnos`（None → 0 = 未声明）。
    pub sesno: Option<u32>,
    /// 广播前水位（台账 `sesno_from`）。
    pub sesno_from: Option<u32>,
    /// e3d-io 实际读到的 latest sesno（台账 `sesno_seen`）。
    pub sesno_seen: Option<u32>,
    /// e3d-io 会话 diff 计数；None 且 `diff_status` 为 None 时台账记 `diff_status = skipped`。
    pub diff: Option<DiffTally>,
    pub diff_status: Option<DiffStatus>,
    /// 变更清单（RefNo 级），进 `e3d_sync_changes`。
    pub changes: Vec<ChangeEntry>,
    /// 台账 `verify_detail`：中继轮询用它记 diff 判不了的原因、清单截断（`changes_truncated:<总数>`）等。
    pub verify_detail: Option<String>,
    /// 库号；有它才会把这一版记进对账清单的源文件缓存（`relay_source_cache`）。
    pub dbnum: Option<u32>,
}

// 发布端

/// 版本化 CBA 文件名：`<name>.s<sesno>.cba`；没有 sesno 时退回旧的 `<name>.cba`。
pub fn cba_file_name(file_name: &str, sesno: Option<u32>) -> String {
    match sesno {
        Some(sesno) if sesno > 0 => format!("{file_name}.s{sesno}.cba"),
        _ => format!("{file_name}.cba"),
    }
}

/// 压缩一个源文件到 `archives_dir`：写版本化文件，再（尽力）同步一份到旧路径 `<name>.cba` 给老接收端，
pub async fn compress_to_archives(
    source: &Path,
    file_name: &str,
    sesno: Option<u32>,
    archives_dir: &Path,
    temp_dir: &Path,
    keep_versions: usize,
) -> anyhow::Result<(String, String)> {
    use super::cba::{CompressOptions, execute_compress};

    tokio::fs::create_dir_all(archives_dir).await?;
    tokio::fs::create_dir_all(temp_dir).await?;
    let versioned_name = cba_file_name(file_name, sesno);
    let versioned_path = archives_dir.join(&versioned_name);
    let hash = execute_compress(CompressOptions::new(source, &versioned_path, temp_dir)).await?.to_string();

    let legacy_name = format!("{file_name}.cba");
    if versioned_name != legacy_name {
        let legacy_path = archives_dir.join(&legacy_name);
        let versioned_for_copy = versioned_path.clone();
        let result = tokio::task::spawn_blocking(move || {
            mirror_legacy_cba(&versioned_for_copy, &legacy_path)
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                log::warn!("relay: 同步旧路径 {legacy_name} 失败（新接收端不受影响）: {error}")
            }
            Err(error) => log::warn!("relay: 同步旧路径任务异常: {error}"),
        }
        let dir = archives_dir.to_path_buf();
        let name = file_name.to_string();
        let keep = versioned_name.clone();
        let _ = tokio::task::spawn_blocking(move || {
            prune_cba_versions(&dir, &name, &keep, keep_versions)
        })
        .await;
    }
    Ok((hash, versioned_name))
}

/// 旧路径 `<name>.cba`：先 copy 到 `.tmp` 再 rename（对正在下载的老接收端尽量原子），rename 被占用
fn mirror_legacy_cba(versioned: &Path, legacy: &Path) -> std::io::Result<()> {
    let tmp = legacy.with_extension("cba.tmp");
    std::fs::copy(versioned, &tmp)?;
    match std::fs::rename(&tmp, legacy) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            std::fs::copy(versioned, legacy).map(|_| ())
        }
    }
}

/// 只保留 `<name>.s<sesno>.cba` 里 sesno 最大的 `keep` 个（`just_written` 一定保留）。
pub fn prune_cba_versions(dir: &Path, file_name: &str, just_written: &str, keep: usize) {
    let prefix = format!("{file_name}.s");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut versions: Vec<(u32, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let sesno = name.strip_prefix(&prefix)?.strip_suffix(".cba")?.parse::<u32>().ok()?;
            Some((sesno, entry.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in versions.into_iter().skip(keep.max(1)) {
        if path.file_name().is_some_and(|n| n == just_written) {
            continue;
        }
        if let Err(error) = std::fs::remove_file(&path) {
            log::debug!("relay: 删旧 CBA {} 失败: {error}", path.display());
        }
    }
}

pub struct MqttFilePublisher {
    client: rumqttc::AsyncClient,
    event_loop: tokio::task::JoinHandle<()>,
    /// 激活时的配置：签名、`group_id`、`location`、`archives_url` 都从这里取。
    config: Arc<RelayConfig>,
    paths: RelayPaths,
    clock: Arc<dyn Clock>,
}

impl MqttFilePublisher {
    /// 按激活时的配置建发布端连接（client id `collab:<group_id>:<location>:pub`，clean session = false）。
    pub fn start_with_reporter(
        config: Arc<RelayConfig>,
        paths: RelayPaths,
        reporter: Option<super::health::ConnReporter>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let identity = MqttIdentity::from_config(&config);
        let mut mqtt = new_mqtt_inst_for(&identity, "pub", false);
        let client = mqtt.client.clone();
        let event_loop = tokio::spawn(async move {
            loop {
                match mqtt.el.poll().await {
                    Ok(rumqttc::Event::Incoming(rumqttc::Packet::ConnAck(_))) => {
                        if let Some(reporter) = &reporter {
                            reporter.connack();
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        if let Some(reporter) = &reporter {
                            reporter.error(&format!("{error}"));
                        }
                        log::error!("MQTT 文件发布连接异常: {error}");
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        });
        Self { client, event_loop, config, paths, clock }
    }

    /// 发布一条已经组好的消息（对账清单等也走这里）：有 secret 就签名。返回发出去的字节（算 msg_id 用）。
    pub async fn publish_json<T: serde::Serialize>(
        &self,
        topic: &str,
        payload: &mut T,
        set_sig: impl FnOnce(&mut T, String),
        retain: bool,
    ) -> anyhow::Result<Vec<u8>> {
        use rumqttc::QoS;
        if let Some(secret) = self.config.shared_secret_opt() {
            let sig = protocol::sign(payload, secret);
            set_sig(payload, sig);
        }
        // 显式序列化一次：发布的字节与算 msg_id / 签名的字节必须是同一份，订阅端才能对得上。
        let bytes = serde_json::to_vec(payload)?;
        self.client.publish(topic, QoS::ExactlyOnce, retain, bytes.clone()).await?;
        Ok(bytes)
    }

    /// 压缩并发布本轮已成功提交（或中继轮询判定有变更）的源 db 文件。
    pub async fn publish_source_files(&self, files: &[PublishSourceFile]) -> anyhow::Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let archives_dir = self.paths.archives.as_path();
        let temp_dir = self.paths.temp.as_path();
        let archives_url = self.config.archives_url();
        let now_secs = self.clock.now_utc().timestamp().max(0) as u64;
        let mut file_names = Vec::new();
        let mut file_hashes = Vec::new();
        let mut file_sesnos = Vec::new();
        let mut file_urls = Vec::new();
        let mut published: Vec<&PublishSourceFile> = Vec::new();
        for file in files {
            let Some(file_name) = file.path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let fingerprint_before =
                super::db_index::file_fingerprint(&file.path).unwrap_or_default();
            let (hash, versioned_name) = compress_to_archives(
                &file.path,
                file_name,
                file.sesno,
                archives_dir,
                temp_dir,
                CBA_VERSIONS_KEEP,
            )
            .await?;
            // 判定（读会话链）与压缩之间 E3D 可能刚好 SAVEWORK 了：CBA 里就会是 N+1 的内容却标着 N，对端落下来
            // sesno_mismatch（relay-sim-regions R1 复现）。压完再核一次指纹与实际 sesno，变了就当发布失败——
            let fingerprint_after =
                super::db_index::file_fingerprint(&file.path).unwrap_or_default();
            if fingerprint_after != fingerprint_before {
                anyhow::bail!(
                    "{file_name}: 压缩期间文件被改写（指纹 {fingerprint_before} → {fingerprint_after}），本轮不广播，下一轮重判"
                );
            }
            if let Some(declared) = file.sesno {
                let probe = file.path.clone();
                let actual = tokio::task::spawn_blocking(move || verify::latest_sesno_of(&probe))
                    .await.ok().flatten();
                if let Some(actual) = actual
                    && actual != declared
                {
                    anyhow::bail!(
                        "{file_name}: 判定时 sesno={declared}，压缩后文件已是 sesno={actual}，本轮不广播，下一轮重判"
                    );
                }
            }
            // 对账清单按「已确认的版本」登记自有库，这里就是确认的时刻：记下这一版的 hash / CBA
            if let (Some(sesno), Some(dbnum)) = (file.sesno, file.dbnum)
                && let Ok(fingerprint) = super::db_index::file_fingerprint(&file.path)
            {
                super::manifest::store_cache_at(
                    self.paths.sqlite.clone(),
                    dbnum,
                    file_name,
                    sesno,
                    &fingerprint,
                    &hash,
                    &versioned_name,
                )
                .await;
            }
            file_names.push(file_name.to_string());
            file_hashes.push(hash);
            file_sesnos.push(file.sesno.unwrap_or(0));
            file_urls.push(protocol::tokenized_url(
                &archives_url,
                &versioned_name,
                self.config.shared_secret_opt(),
                now_secs,
            ));
            published.push(file);
        }
        if file_names.is_empty() {
            return Ok(());
        }
        let mut payload = SyncE3dFileMsg::new(
            file_names,
            file_hashes,
            archives_url,
            self.config.location.clone(),
            self.config.group_id.clone(),
        );
        payload.file_sesnos = file_sesnos;
        payload.file_urls = file_urls;
        let topic = protocol::sync_topic(&self.config.group_id);
        let bytes = self
            .publish_json(&topic, &mut payload, |msg, sig| msg.sig = sig, true)
            .await?;
        let msg_id = verify::msg_id_from_bytes(&bytes);
        let msg_timestamp = payload.timestamp.clone();
        let rows = published
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let mut row = LedgerRow::new(
                    msg_id.clone(),
                    Direction::Outbound,
                    payload.location.clone(),
                    payload.file_names[index].clone(),
                    VerifyStatus::Ok,
                );
                row.file_hash = Some(payload.file_hashes[index].clone());
                row.sesno_from = file.sesno_from;
                row.sesno_to = file.sesno;
                row.sesno_seen = file.sesno_seen;
                row.diff = file.diff;
                row.diff_status = Some(file.diff_status.unwrap_or(DiffStatus::Skipped));
                row.verify_detail = file.verify_detail.clone();
                row.msg_timestamp = Some(msg_timestamp.clone());
                row.changes = file.changes.clone();
                row
            })
            .collect();
        RelayStore::new(&self.paths.sqlite).record_ledger(rows).await;
        Ok(())
    }
}

impl Drop for MqttFilePublisher {
    fn drop(&mut self) {
        self.event_loop.abort();
    }
}

// 订阅端：入队

/// 一条 `Sync/E3d/<group_id>` 消息到达：逐文件判「未知本地文件 / 自有库」（直接落 `skipped` 台账，不入队），
pub async fn enqueue_sync_message(context: &RelayContext, msg: &SyncE3dFileMsg, msg_id: &str) -> usize {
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
            skipped_rows.push(skip(format!("own_location_db: dbnum={dbnum} 在本站 location_dbs 内，不接受远端覆盖")));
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
    let outcomes = inbox::enqueue_at(context.paths.sqlite.clone(), items).await;
    let queued = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, inbox::EnqueueOutcome::Queued { .. }))
        .count();
    let refreshed = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, inbox::EnqueueOutcome::Refreshed { .. }))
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

// 订阅端：落盘（收件箱 worker 调）

/// 一次落盘尝试的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandOutcome {
    /// 已上位（`status` 为 `ok`，或旧发送端没声明 sesno 时的 `skipped`）。
    Landed { status: VerifyStatus, detail: Option<String>, sesno_seen: Option<u32>, },
    /// 不该落 / 不必落（本地已更新、配置变了成自有库、索引里没有了）：行标 done，台账记 skipped。
    Skipped { reason: String },
    /// 可重试的失败（下载 / 校验 / 文件被占用）。
    Retry { status: VerifyStatus, error: String, sesno_seen: Option<u32>, },
}

/// 收件箱一行 → 下载到 `.incoming` → 校验 → 备份旧文件 → rename 上位 → 台账 + 水位。
pub async fn land_inbox_item(context: &RelayContext, row: &InboxRow, backup_keep: usize) -> LandOutcome {
    let indexed = context.files.path_of(&row.file_name);
    // 索引里没有 → 用对账清单推出来的落盘路径（首次全量）；两者都没有才是真的不认识
    let (path, is_new_file) = match (indexed, row.target_path.as_deref()) {
        (Some(path), _) => (path, false),
        (None, Some(target)) if !target.trim().is_empty() => (PathBuf::from(target), true),
        (None, _) => {
            return LandOutcome::Skipped { reason: "unknown_local_file: 本站文件索引里没有这个 db 文件".to_string(), };
        }
    };
    if is_new_file {
        let has_parent_dir = path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
        let inside_root = context
            .project_roots
            .iter()
            .any(|(_, root)| !root.as_os_str().is_empty() && path.starts_with(root) && path != *root);
        if has_parent_dir || !inside_root {
            return LandOutcome::Skipped { reason: "unsafe_target_path: 落盘路径不在工程根内".to_string(), };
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
        return LandOutcome::Skipped { reason: format!("own_location_db: dbnum={dbnum} 在本站 location_dbs 内，不接受远端覆盖"), };
    }

    // 本地已经更新（retained 旧消息重放、manifest 迟到）→ 不往回退。同 sesno 但 hash 不同
    //（MERGE / 修复）照落。本地比**水位**还高 = 有人在本站改了这份别家的库 → 用源站版本覆盖并登记（R8）。
    let mut foreign_edit_note: Option<String> = None;
    if let Some(declared) = row.declared_sesno
        && path.exists()
    {
        let probe_path = path.clone();
        let local = tokio::task::spawn_blocking(move || verify::latest_sesno_of(&probe_path))
            .await.ok().flatten();
        if let Some(local) = local {
            if local > declared {
                let sqlite_for_wm = context.paths.sqlite.clone();
                let watermark = match dbnum {
                    Some(dbnum) => tokio::task::spawn_blocking(move || {
                        RelayStore::new(&sqlite_for_wm).get_watermark(dbnum)
                    })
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
                let actual =
                    tokio::task::spawn_blocking(move || verify::blake2b512_file_hex(&hash_path))
                        .await.ok().and_then(Result::ok);
                if actual.is_some_and(|actual| actual.eq_ignore_ascii_case(expected.trim())) {
                    // 已经是这一份了：只补水位、补只读，不再下载
                    if let Some(dbnum) = dbnum {
                        context
                            .store
                            .upsert_watermark(dbnum, row.file_name.clone(), local)
                            .await;
                        context.manifest.note_held_changed();
                    }
                    if context.config.readonly_copies {
                        set_readonly(&path, true);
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
    if let Err(error) = clone_to_incoming(&row.url, &path, &incoming, &row.id, &context.activity).await {
        let _ = tokio::fs::remove_file(&incoming).await;
        let detail = super::text::redact_url_queries(&format!("{error:#}"));
        return LandOutcome::Retry {
            status: VerifyStatus::CloneFailed,
            error: super::text::redact_url_queries(&format!("clone_failed: {detail} (url={safe_url})")),
            sesno_seen: None,
        };
    }
    log::info!("MQTT clone {} -> {} cost={:.3}s", row.file_name, incoming.display(), started.elapsed().as_secs_f64());

    // 校验在 .incoming 上做：hash（消息 file_hashes[i]）→ e3d-io 打开 → sesno（消息 file_sesnos[i]）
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

    // 上位：旧文件 → .bak.s<旧 sesno>，.incoming → 原名
    context.activity.set_stage(&row.id, super::activity::Stage::Swap);
    let swap_path = path.clone();
    let swap_incoming = incoming.clone();
    let swapped =
        tokio::task::spawn_blocking(move || swap_in_place(&swap_path, &swap_incoming, backup_keep))
            .await;
    match swapped {
        Ok(Ok(backup)) => {
            if let Some(backup) = backup {
                log::info!("MQTT 收包 {} 旧版本已备份到 {}", row.file_name, backup.display());
            }
        }
        Ok(Err(error)) => {
            let _ = tokio::fs::remove_file(&incoming).await;
            return LandOutcome::Retry {
                status: VerifyStatus::CloneFailed,
                error: format!("swap_failed: {error}（文件可能正被 E3D 打开，稍后重试）"),
                sesno_seen: verdict.sesno_seen,
            };
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&incoming).await;
            return LandOutcome::Retry {
                status: VerifyStatus::CloneFailed,
                error: format!("swap task panicked: {error}"),
                sesno_seen: verdict.sesno_seen,
            };
        }
    }

    // 首次全量落下来的新文件：登记进文件名索引，后续同步消息就能直接找到它
    if is_new_file {
        context.files.insert(&row.file_name, &path, row.dbnum);
        log::info!("MQTT 收包 {} 是本站新文件，已登记到索引: {}", row.file_name, path.display());
    }

    // 别家的库在本站只是副本：设只读属性，E3D / e3d-write 在本站就打不开写（relay_readonly_copies，缺省开）
    if context.config.readonly_copies {
        set_readonly(&path, true);
    }

    // 盘上是一个能打开的库且没有硬性不一致 → 把水位推到实际 sesno，防止本站中继轮询把刚收到的文件再广播出去。
    if let (Some(dbnum), Some(sesno_seen)) = (dbnum, verdict.sesno_seen) {
        context
            .store
            .upsert_watermark(dbnum, row.file_name.clone(), sesno_seen)
            .await;
        context.manifest.note_held_changed();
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
    LandOutcome::Landed { status: verdict.verify_status, detail, sesno_seen: verdict.sesno_seen, }
}

/// `<path>.incoming`（db 文件本身没有扩展名，直接追加）。
pub fn incoming_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".incoming");
    path.with_file_name(name)
}

/// 下载到 `incoming`：以现有文件为 seed（只拉差异块），`verify_output` 对着 CBA 自带的源 checksum 核一遍。
async fn clone_to_incoming(
    url: &str,
    seed: &Path,
    incoming: &Path,
    inbox_id: &str,
    activity: &ActivityTracker,
) -> anyhow::Result<()> {
    use super::cba::{CloneOptions, CloneProgress, InputArchive, execute_clone};

    let mut opts = CloneOptions::new_remote(url, incoming)?;
    opts.seed_output = false;
    opts.force_create = true;
    opts.verify_output = true;
    if seed.is_file() {
        opts.seed_files.push(seed.to_path_buf());
    }
    if let InputArchive::Remote(input) = &mut opts.input_archive {
        // 收件箱自己有退避重试，这里的内部重试收短，别让一次尝试卡 30 s
        input.retries = 1;
        input.retry_delay = Duration::from_secs(2);
        input.receive_timeout = Some(Duration::from_secs(300));
    }
    let inbox_id = inbox_id.to_string();
    let tracker = activity.clone();
    opts.progress = CloneProgress::with_callback(Arc::new(move |done, total| {
        tracker.set_bytes(&inbox_id, done, total);
    }));
    execute_clone(opts).await.map(|_| ())
}

/// 同步 IO：旧文件改名备份（保留最近 `keep` 个），`incoming` rename 到原名。返回备份路径。
/// 第一步失败（文件被占用）直接报错、什么都没动；第二步失败把备份改回去。
pub fn swap_in_place(path: &Path, incoming: &Path, keep: usize) -> std::io::Result<Option<PathBuf>> {
    let _window = super::landing::WindowGuard::open(path);
    let backup = if path.exists() {
        let old_sesno = verify::latest_sesno_of(path);
        let backup = backup_path(path, old_sesno);
        std::fs::rename(path, &backup)?;
        Some(backup)
    } else {
        None
    };
    if let Err(error) = std::fs::rename(incoming, path) {
        if let Some(backup) = &backup {
            let _ = std::fs::rename(backup, path);
        }
        return Err(error);
    }
    prune_backups(path, keep);
    Ok(backup)
}

/// `<path>.bak.s<sesno>`；没有 sesno 或同名已存在时改用 `.bak.<unix 秒>`。
fn backup_path(path: &Path, sesno: Option<u32>) -> PathBuf {
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let candidate = match sesno {
        Some(sesno) => path.with_file_name(format!("{base}.bak.s{sesno}")),
        None => path.with_file_name(format!("{base}.bak.{}", chrono::Utc::now().timestamp())),
    };
    if candidate.exists() {
        path.with_file_name(format!("{base}.bak.{}", chrono::Utc::now().timestamp_millis()))
    } else {
        candidate
    }
}

/// 只保留 `<name>.bak.*` 里最新的 `keep` 个（按修改时间）。
pub fn prune_backups(path: &Path, keep: usize) {
    let Some(dir) = path.parent() else { return };
    let Some(base) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
        return;
    };
    let prefix = format!("{base}.bak.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut backups: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    backups.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, stale) in backups.into_iter().skip(keep) {
        // 备份是从只读副本改名来的，带着只读属性；Windows 上不先清掉 remove_file 会 PermissionDenied
        set_readonly(&stale, false);
        if let Err(error) = std::fs::remove_file(&stale) {
            log::debug!("relay: 删旧备份 {} 失败: {error}", stale.display());
        }
    }
}

/// 设 / 清文件的只读属性（Windows `FILE_ATTRIBUTE_READONLY`；其它平台是去掉写权限位）。失败只 debug。
pub fn set_readonly(path: &Path, readonly: bool) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let mut permissions = metadata.permissions();
    if permissions.readonly() == readonly {
        return;
    }
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(readonly);
    if let Err(error) = std::fs::set_permissions(path, permissions) {
        log::debug!("relay: 设置 {} 只读={readonly} 失败: {error}", path.display());
    }
}

/// 文件当前是否只读。
pub fn is_readonly(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.permissions().readonly())
        .unwrap_or(false)
}

/// 收包端「本地版本比消息声明的高」该怎么办（纯函数，便于单测；多地区仿真 R8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalAheadDecision {
    /// 照常落盘（本地不高于声明）。
    Land,
    /// 过期重放：跳过。
    SkipStale,
    /// 本地被改过：覆盖回源站版本。
    RevertForeignEdit,
}

pub fn decide_local_ahead(local: u32, declared: u32, watermark: Option<u32>) -> LocalAheadDecision {
    if local <= declared {
        return LocalAheadDecision::Land;
    }
    match watermark {
        Some(watermark) if local > watermark && declared >= watermark => {
            LocalAheadDecision::RevertForeignEdit
        }
        _ => LocalAheadDecision::SkipStale,
    }
}

// 订阅循环

pub(crate) async fn poll_sync_e3d_mqtt_events_with_stop(
    shared: SharedContext,
    initial_backoff_ms: u64,
    max_backoff_ms: u64,
    conn_reporter: Option<super::health::ConnReporter>,
    sub_reporter: Option<super::health::SubReporter>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    use rumqttc::{Event::Incoming, Packet, QoS};

    let mut backoff = initial_backoff_ms.max(100);
    let max_backoff = max_backoff_ms.max(backoff);
    loop {
        if *stop_rx.borrow() {
            return;
        }
        // clean session：见 mqtt_msg::new_mqtt_inst_for。订阅端不靠 broker 记会话，
        let identity = shared.current().identity();
        let mut mqtt = new_mqtt_inst_for(&identity, "sub", true);
        let sync_topic = protocol::sync_topic(&identity.group_id);
        let manifest_filter = protocol::manifest_filter(&identity.group_id);
        let manifest_prefix = protocol::manifest_prefix(&identity.group_id);
        let topics = [(sync_topic.as_str(), QoS::ExactlyOnce), (manifest_filter.as_str(), QoS::AtLeastOnce),];
        for (topic, qos) in topics {
            if mqtt.client.subscribe(topic, qos).await.is_err()
                && let Some(reporter) = &conn_reporter
            {
                reporter.suback_rejected();
            }
        }
        loop {
            let ev = tokio::select! {
                ev = mqtt.el.poll() => ev,
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        return;
                    }
                    continue;
                }
            };
            match ev {
                Ok(Incoming(Packet::ConnAck(_))) => {
                    if let Some(reporter) = &conn_reporter {
                        reporter.connack();
                    }
                }
                Ok(Incoming(Packet::Publish(message))) => {
                    if let Some(reporter) = &sub_reporter {
                        reporter.message_received();
                    }
                    let context = shared.current();
                    if message.topic.starts_with(manifest_prefix.as_str()) {
                        super::manifest::handle_incoming(&context, &message.topic, &message.payload).await;
                    } else {
                        handle_sync_publish(&context, &message.payload).await;
                    }
                    backoff = initial_backoff_ms.max(100);
                }
                Ok(Incoming(Packet::SubAck(ack))) => {
                    // broker 在连接建立后仍可能拒绝订阅（权限变更等），不止 `subscribe()`
                    if ack
                        .return_codes
                        .iter()
                        .any(|code| matches!(code, rumqttc::SubscribeReasonCode::Failure))
                        && let Some(reporter) = &conn_reporter
                    {
                        reporter.suback_rejected();
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(reporter) = &conn_reporter {
                        reporter.error(&format!("{error}"));
                    }
                    log::error!("MQTT 文件订阅连接异常: {error}");
                    break;
                }
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(backoff)) => {}
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    return;
                }
            }
        }
        backoff = backoff.saturating_mul(2).min(max_backoff);
    }
}

/// 一条 `Sync/E3d/<group_id>`：解析 → 验签 → 组标识 → 回声过滤 → 入收件箱。
pub async fn handle_sync_publish(context: &RelayContext, payload: &[u8]) {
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
        } else if !ours_host.is_empty() {
            // 本站自己的回声说明这个 location 目前只有我们在用，重名警告消退。
            context.conflicts.clear_duplicate_location(&sync_message.location);
        }
        return;
    }
    enqueue_sync_message(context, &sync_message, &msg_id).await;
}

/// 按本站配置决定一条消息是否拒收。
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cba_names_and_pruning() {
        assert_eq!(cba_file_name("scb6000_0001", Some(33)), "scb6000_0001.s33.cba");
        assert_eq!(cba_file_name("scb6000_0001", None), "scb6000_0001.cba");
        assert_eq!(cba_file_name("scb6000_0001", Some(0)), "scb6000_0001.cba");
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "scb6000_0001.s31.cba",
            "scb6000_0001.s32.cba",
            "scb6000_0001.s33.cba",
            "scb6000_0001.cba",
            "scb6001_0001.s9.cba",
        ] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        prune_cba_versions(dir.path(), "scb6000_0001", "scb6000_0001.s33.cba", 2);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(
            left,
            vec!["scb6000_0001.cba", "scb6000_0001.s32.cba", "scb6000_0001.s33.cba", "scb6001_0001.s9.cba"],
            "只删同一库里最旧的版本；旧路径与别的库不动"
        );
    }

    #[test]
    fn swap_keeps_backups_and_restores_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scb6000_0001");
        std::fs::write(&path, b"old").unwrap();
        let incoming = incoming_path(&path);
        assert_eq!(incoming.file_name().unwrap().to_string_lossy(), "scb6000_0001.incoming");
        std::fs::write(&incoming, b"new").unwrap();
        let backup = swap_in_place(&path, &incoming, 2).unwrap().expect("有旧文件就有备份");
        assert!(!super::super::landing::is_active(&path), "上位结束后落盘窗口要关掉");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read(&backup).unwrap(), b"old");
        assert!(!incoming.exists());
        // 非 E3D 文件读不出 sesno → 时间戳命名
        assert!(backup.file_name().unwrap().to_string_lossy().starts_with("scb6000_0001.bak."));

        // 再落两次，备份只留 2 个
        for content in [b"v3".as_slice(), b"v4".as_slice()] {
            std::thread::sleep(std::time::Duration::from_millis(1100)); // 时间戳命名以秒计
            std::fs::write(&incoming, content).unwrap();
            swap_in_place(&path, &incoming, 2).unwrap();
        }
        let backups = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak.")
            })
            .count();
        assert_eq!(backups, 2);
        assert_eq!(std::fs::read(&path).unwrap(), b"v4");
        let before = std::fs::read(&path).unwrap();
        let err = swap_in_place(&path, &incoming, 2).unwrap_err();
        assert!(err.kind() == std::io::ErrorKind::NotFound, "{err}");
        assert!(!super::super::landing::is_active(&path), "失败路径也要关掉落盘窗口");
        assert_eq!(std::fs::read(&path).unwrap(), before, "失败后原文件要还在原位");
        let fresh = dir.path().join("scb6002_0001");
        let fresh_incoming = incoming_path(&fresh);
        std::fs::write(&fresh_incoming, b"first").unwrap();
        assert_eq!(swap_in_place(&fresh, &fresh_incoming, 2).unwrap(), None);
        assert_eq!(std::fs::read(&fresh).unwrap(), b"first");
    }

    #[test]
    fn readonly_copies_swap_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("aps250100_0001");
        std::fs::write(&path, b"v1").unwrap();
        set_readonly(&path, true);
        assert!(is_readonly(&path));
        assert!(std::fs::write(&path, b"x").is_err(), "只读副本不能被覆写");
        let incoming = incoming_path(&path);
        std::fs::write(&incoming, b"v2").unwrap();
        let backup = swap_in_place(&path, &incoming, 1).unwrap().unwrap();
        set_readonly(&path, true);
        assert_eq!(std::fs::read(&path).unwrap(), b"v2");
        assert!(is_readonly(&backup), "备份带着只读属性过去了");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(&incoming, b"v3").unwrap();
        swap_in_place(&path, &incoming, 1).unwrap();
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak.")
            })
            .collect();
        assert_eq!(backups.len(), 1, "只读的旧备份也被裁掉了");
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
        let secret = config.shared_secret_opt().expect("测试配置带密钥");
        let context = RelayContext::for_test(Arc::clone(&config), RelayPaths::under("relay-test"), Vec::new());
        let mut msg = SyncE3dFileMsg::new(
            vec!["scb6001_0001".into()],
            vec!["h".into()],
            config.archives_url(),
            "site-b".into(),
            config.group_id.clone(),
        );
        assert!(chrono::DateTime::parse_from_rfc3339(&msg.timestamp).is_ok(), "{}", msg.timestamp);
        let mut sig = protocol::sign(&msg, secret);
        msg.sig = sig;
        assert_eq!(reject_reason(&context, &serde_json::to_vec(&msg).unwrap()), None);
        msg.group_id = "SCB-MAIN".into();
        sig = protocol::sign(&msg, secret);
        msg.sig = sig;
        assert_eq!(reject_reason(&context, &serde_json::to_vec(&msg).unwrap()), None, "组标识不分大小写");
        msg.group_id = "other-group".into();
        sig = protocol::sign(&msg, secret);
        msg.sig = sig;
        let reason = reject_reason(&context, &serde_json::to_vec(&msg).unwrap()).unwrap();
        assert!(reason.contains("group_mismatch"), "{reason}");
        msg.group_id.clear();
        sig = protocol::sign(&msg, secret);
        msg.sig = sig;
        let reason = reject_reason(&context, &serde_json::to_vec(&msg).unwrap()).unwrap();
        assert!(reason.contains("group_mismatch"), "{reason}");
    }

    #[tokio::test]
    async fn land_inbox_item_skips_unindexed_target_outside_project_roots() {
        use super::super::inbox::{InboxRow, InboxState};
        let dir = tempfile::tempdir().unwrap();
        let root_dir = dir.path().join("SCB");
        std::fs::create_dir_all(&root_dir).unwrap();
        let escape_dir = dir.path().join("escaped_dir");
        let escape_target = escape_dir.join("evil_0001");
        let config = Arc::new(RelayConfig::for_test("scb-main", "site-a"));
        let context = RelayContext::for_test(
            config,
            RelayPaths::under(dir.path().join("relay")),
            vec![("SCB".into(), root_dir)],
        );
        let row = InboxRow {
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
        assert!(
            matches!(outcome, LandOutcome::Skipped { ref reason } if reason.contains("unsafe_target_path")),
            "expected Skipped(unsafe_target_path), got {outcome:?}"
        );
        assert!(!escape_dir.exists(), "不应当在工程根外建目录");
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
        let token_url = "http://127.0.0.1:1/scb7001_0001.cba?e=9999999999&t=SENTINEL_TOKEN";
        let item = InboxItem {
            msg_id: "m-sentinel".into(),
            location: "site-b".into(),
            file_name: "scb7001_0001".into(),
            dbnum: None,
            url: token_url.to_string(),
            declared_hash: None,
            declared_sesno: None,
            msg_timestamp: None,
            target_path: Some(target.display().to_string()),
        };
        let outcomes = inbox::enqueue_at(paths.sqlite.clone(), vec![item]).await;
        let inbox::EnqueueOutcome::Queued { id, .. } = &outcomes[0] else { panic!("{outcomes:?}") };
        let row = inbox::list_at(paths.sqlite.clone(), None, 10)
            .await
            .unwrap()
            .into_iter()
            .find(|r| &r.id == id)
            .unwrap();
        let config = Arc::new(RelayConfig::for_test("scb-main", "site-a"));
        let context = RelayContext::for_test(config, paths.clone(), vec![("SCB".into(), root_dir)]);
        let outcome = land_inbox_item(&context, &row, 2).await;
        let LandOutcome::Retry { error, .. } = &outcome else { panic!("{outcome:?}") };
        assert!(!error.contains("SENTINEL_TOKEN") && !error.contains("t="), "{error}");
        inbox::settle_at(paths.sqlite.clone(), row, outcome, 12, chrono::Utc::now()).await;
        let rows = inbox::list_at(paths.sqlite.clone(), None, 10).await.unwrap();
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
        super::super::cba::execute_compress(super::super::cba::CompressOptions::new(
            &source,
            &archive_path,
            dir.path(),
        ))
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
                    if n == 0 {
                        return;
                    }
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
                    if !head {
                        let _ = stream.write_all(slice).await;
                    }
                });
            }
        });
        let url = format!("http://127.0.0.1:{port}/scb6000_0001.s113.cba");
        let tracker = ActivityTracker::default();
        let row = InboxRow {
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
            state: super::super::inbox::InboxState::Running,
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
        let mut distinct = std::collections::BTreeSet::new();
        for p in &vals {
            assert!(*p >= prev && *p <= 100, "{vals:?}");
            prev = *p;
            distinct.insert(*p);
        }
        assert!(distinct.len() >= 3, "{distinct:?}");
        assert_eq!(*vals.last().unwrap(), 100);
        server.abort();
    }
}
