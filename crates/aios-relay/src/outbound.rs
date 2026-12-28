//! 中继出站域：本地变更扫描判定（e3d-io）、CBA 压缩归档、MQTT 广播与对账清单发布。

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use chrono::{DateTime, Utc};
use tokio::sync::Notify;

use super::clock::Clock;
use super::config::{MqttIdentity, RelayConfig, RelayPaths};
use super::db_index::{self, DbFileRecord, ProbeCacheHandle};
use super::health::{ConnReporter, WatchReporter};
use super::protocol::{self, HeldEntry, MANIFEST_VERSION, Manifest, OwnedEntry, SyncE3dFileMsg};
use super::store::{
    ChangeEntry, DiffStatus, DiffTally, Direction, LedgerRow, MAX_CHANGES_PER_ROW, RelayStore,
    VerifyStatus, Watermark,
};
use super::transport::{MqttBus, MqttPublishPort};
use super::verify;

pub const CBA_VERSIONS_KEEP: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct PublishSourceFile {
    pub path: PathBuf,
    pub sesno: Option<u32>,
    pub sesno_from: Option<u32>,
    pub sesno_seen: Option<u32>,
    pub diff: Option<DiffTally>,
    pub diff_status: Option<DiffStatus>,
    pub changes: Vec<ChangeEntry>,
    pub verify_detail: Option<String>,
    pub dbnum: Option<u32>,
}

pub(crate) struct PreparedArchive {
    pub hash: String,
    pub versioned_name: String,
}

pub(crate) enum PrepareArchiveError {
    ConcurrentModification(String),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for PrepareArchiveError {
    fn from(error: anyhow::Error) -> Self { Self::Other(error) }
}

pub fn cba_file_name(file_name: &str, sesno: Option<u32>) -> String {
    match sesno {
        Some(sesno) if sesno > 0 => format!("{file_name}.s{sesno}.cba"),
        _ => format!("{file_name}.cba"),
    }
}

// 同一会话可有多次头部修复。公开路径要一直保留上一份完整 CBA，直到新归档通过校验。
struct PendingArchive {
    output: PathBuf,
    chunks: PathBuf,
}

impl Drop for PendingArchive {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.output);
        let _ = std::fs::remove_file(&self.chunks);
    }
}

async fn compress_and_cache_archive(
    source: &Path,
    file_name: &str,
    sesno: Option<u32>,
    dbnum: Option<u32>,
    paths: &RelayPaths,
) -> Result<PreparedArchive, PrepareArchiveError> {
    use super::cba::{CompressOptions, execute_compress};

    let fingerprint_before = db_index::file_fingerprint(source)
        .with_context(|| format!("{file_name}: 读源文件指纹失败"))?;
    tokio::fs::create_dir_all(&paths.archives).await.context("创建归档目录")?;
    tokio::fs::create_dir_all(&paths.temp).await.context("创建归档临时目录")?;
    let versioned_name = cba_file_name(file_name, sesno);
    let versioned_path = paths.archives.join(&versioned_name);
    let staging = paths.temp.join(format!("{}.cba", uuid::Uuid::new_v4()));
    let opts = CompressOptions::new(source, &staging, &paths.temp);
    let pending = PendingArchive { output: staging, chunks: opts.temp_file.clone() };
    let hash = execute_compress(opts).await?.to_string();

    let fingerprint_after = db_index::file_fingerprint(source).unwrap_or_default();
    if fingerprint_after != fingerprint_before {
        return Err(PrepareArchiveError::ConcurrentModification(format!(
            "{file_name}: 压缩期间文件被改写（指纹 {fingerprint_before} → {fingerprint_after}）"
        )));
    }
    if let Some(declared) = sesno {
        let probe = source.to_path_buf();
        let actual = tokio::task::spawn_blocking(move || verify::latest_sesno_of(&probe))
            .await
            .ok()
            .flatten();
        if actual != Some(declared) {
            return Err(PrepareArchiveError::ConcurrentModification(format!(
                "{file_name}: 判定时 sesno={declared}，压缩后读到 sesno={actual:?}"
            )));
        }
    }
    std::fs::rename(&pending.output, &versioned_path)
        .with_context(|| format!("发布归档 {versioned_name} 失败"))?;
    let legacy_name = format!("{file_name}.cba");
    if versioned_name != legacy_name {
        let legacy_path = paths.archives.join(&legacy_name);
        let versioned_for_copy = versioned_path.clone();
        let result = tokio::task::spawn_blocking(move || mirror_legacy_cba(&versioned_for_copy, &legacy_path)).await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                log::warn!("relay: 同步旧路径 {legacy_name} 失败（新接收端不受影响）: {error}")
            }
            Err(error) => log::warn!("relay: 同步旧路径任务异常: {error}"),
        }
        let dir = paths.archives.clone();
        let name = file_name.to_string();
        let keep = versioned_name.clone();
        let _ = tokio::task::spawn_blocking(move || prune_cba_versions(&dir, &name, &keep, CBA_VERSIONS_KEEP)).await;
    }
    if let (Some(sesno), Some(dbnum)) = (sesno, dbnum) {
        let sqlite_path = paths.sqlite.clone();
        let name_owned = file_name.to_string();
        let fp_owned = fingerprint_before.clone();
        let hash_owned = hash.clone();
        let cba_owned = versioned_name.clone();
        let result = tokio::task::spawn_blocking(move || {
            RelayStore::new(&sqlite_path).put_source_cache(
                dbnum,
                &name_owned,
                sesno,
                &fp_owned,
                &hash_owned,
                &cba_owned,
            )
        })
        .await;
        if let Ok(Err(error)) = result {
            log::debug!("relay-outbound 写 hash 缓存失败 dbnum={dbnum}: {error}");
        }
    }
    Ok(PreparedArchive { hash, versioned_name })
}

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

pub(crate) fn prune_cba_versions(dir: &Path, file_name: &str, just_written: &str, keep: usize) {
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

pub(crate) struct MqttFilePublisher {
    port: Box<dyn MqttPublishPort>,
    config: Arc<RelayConfig>,
    paths: RelayPaths,
    clock: Arc<dyn Clock>,
}

impl MqttFilePublisher {
    pub fn start_with_reporter(
        bus: &dyn MqttBus,
        config: Arc<RelayConfig>,
        paths: RelayPaths,
        reporter: Option<ConnReporter>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let identity = MqttIdentity::from_config(&config);
        let port = bus.open_publisher(&identity, false, reporter);
        Self { port, config, paths, clock }
    }

    pub async fn publish_json<T: serde::Serialize>(
        &self,
        topic: &str,
        payload: &mut T,
        set_sig: impl FnOnce(&mut T, String),
        retain: bool,
    ) -> anyhow::Result<Vec<u8>> {
        if let Some(secret) = self.config.shared_secret_opt() {
            let sig = protocol::sign(payload, secret);
            set_sig(payload, sig);
        }
        let bytes = serde_json::to_vec(payload)?;
        self.port.publish(topic.to_string(), retain, bytes.clone()).await?;
        Ok(bytes)
    }

    pub async fn publish_source_files(&self, files: &[PublishSourceFile]) -> anyhow::Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let archives_url = self.config.archives_url();
        let now = self.clock.now_utc();
        let now_secs = now.timestamp().max(0) as u64;
        let mut file_names = Vec::new();
        let mut file_hashes = Vec::new();
        let mut file_sesnos = Vec::new();
        let mut file_urls = Vec::new();
        let mut published: Vec<&PublishSourceFile> = Vec::new();
        for file in files {
            let Some(file_name) = file.path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let prepared = match compress_and_cache_archive(
                &file.path,
                file_name,
                file.sesno,
                file.dbnum,
                &self.paths,
            )
            .await
            {
                Ok(prepared) => prepared,
                Err(PrepareArchiveError::ConcurrentModification(reason)) => {
                    anyhow::bail!("{reason}，本轮不广播，下一轮重判");
                }
                Err(PrepareArchiveError::Other(err)) => return Err(err),
            };
            file_names.push(file_name.to_string());
            file_hashes.push(prepared.hash);
            file_sesnos.push(file.sesno.unwrap_or(0));
            file_urls.push(protocol::tokenized_url(
                &archives_url,
                &prepared.versioned_name,
                self.config.shared_secret_opt(),
                now_secs,
            ));
            published.push(file);
        }
        if file_names.is_empty() {
            return Ok(());
        }
        let mut payload = SyncE3dFileMsg::new_at(
            file_names,
            file_hashes,
            archives_url,
            self.config.location.clone(),
            self.config.group_id.clone(),
            now.to_rfc3339(),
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

#[derive(Debug, Default)]
struct ManifestCoordinatorInner {
    push_notify: Notify,
    held_changed: AtomicBool,
    publish_snapshot: Mutex<Option<PublishSnapshot>>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ManifestCoordinator {
    inner: Arc<ManifestCoordinatorInner>,
}

impl ManifestCoordinator {
    pub fn request_push(&self) { self.inner.push_notify.notify_one(); }

    pub async fn wait_push_request(&self) { self.inner.push_notify.notified().await; }

    pub fn note_held_changed(&self) { self.inner.held_changed.store(true, Ordering::Relaxed); }

    pub(crate) fn take_held_changed(&self) -> bool {
        self.inner.held_changed.swap(false, Ordering::Relaxed)
    }

    pub fn publish_snapshot(&self) -> PublishSnapshot {
        self.inner
            .publish_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .unwrap_or_default()
    }

    fn store_publish_snapshot(&self, state: &PublishState) {
        *self
            .inner
            .publish_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(PublishSnapshot {
            last_published_at: state.last_published_at,
            last_error: state.last_error.clone(),
            owned_count: state.owned_count,
        });
    }

    pub fn reset(&self) {
        self.inner.held_changed.store(false, Ordering::Relaxed);
        *self
            .inner
            .publish_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

#[derive(Debug, Default)]
pub(crate) struct PublishState {
    pub last_published_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct PublishSnapshot {
    pub last_published_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

impl PublishState {
    pub fn due(&self, interval_secs: u64, force: bool, now: DateTime<Utc>) -> bool {
        // 强制发布失败时，下一次成功扫描仍需重试，不能等到下一个定时周期。
        if force || self.last_error.is_some() {
            return true;
        }
        match self.last_published_at {
            None => true,
            Some(at) => (now - at) >= chrono::Duration::seconds(interval_secs.max(10) as i64),
        }
    }
}

async fn maybe_publish_manifest(
    coordinator: &ManifestCoordinator,
    publisher: &MqttFilePublisher,
    config: &RelayConfig,
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
    state: &mut PublishState,
    force: bool,
    now: DateTime<Utc>,
) {
    let held_changed = coordinator.take_held_changed();
    if !state.due(config.manifest_interval_secs, force || held_changed, now) {
        return;
    }
    match build_manifest(config, paths, roots, now).await {
        Ok(mut manifest) => {
            let topic = manifest.topic();
            match publisher
                .publish_json(&topic, &mut manifest, |item, sig| item.sig = sig, true)
                .await
            {
                Ok(_) => {
                    state.last_published_at = Some(now);
                    state.last_error = None;
                    state.owned_count = manifest.owned.len();
                    log::info!(
                        "relay-manifest 已发布 {topic}: owned={} held={}",
                        manifest.owned.len(),
                        manifest.held.len()
                    );
                }
                Err(error) => {
                    state.last_error = Some(format!("publish: {error:#}"));
                    log::warn!("relay-manifest 发布失败: {error:#}");
                }
            }
        }
        Err(error) => {
            state.last_error = Some(format!("build: {error:#}"));
            log::warn!("relay-manifest 组装失败: {error:#}");
        }
    }
    coordinator.store_publish_snapshot(state);
}

pub(crate) async fn build_manifest(
    config: &RelayConfig,
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
    now: DateTime<Utc>,
) -> anyhow::Result<Manifest> {
    let own_dbs: BTreeSet<u32> = config.location_dbs.iter().copied().collect();
    let records = db_index::load_all_db_files_ro(paths.sqlite.clone())
        .await
        .unwrap_or_default();
    let now_secs = now.timestamp().max(0) as u64;
    let store = RelayStore::new(&paths.sqlite);
    let store_for_wm = store.clone();
    let watermarks = tokio::task::spawn_blocking(move || store_for_wm.load_watermarks()).await??;
    let source_caches = tokio::task::spawn_blocking(move || store.load_all_source_caches())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();

    let mut owned = Vec::new();
    for record in records.into_iter().filter(|r| own_dbs.contains(&r.dbnum)) {
        let path = PathBuf::from(&record.file_path);
        let Some(confirmed) = watermarks.get(&record.dbnum).map(|w| w.sesno) else {
            log::debug!("relay-manifest 跳过 {}: 还没有水位（轮询尚未基线）", record.file_name);
            continue;
        };
        let Ok(fingerprint) = db_index::file_fingerprint(&path) else {
            continue;
        };
        let cached = source_caches.get(&record.dbnum).filter(|c| {
            c.sesno == confirmed
                && c.cba_name == cba_file_name(&record.file_name, Some(confirmed))
                && paths.archives.join(&c.cba_name).is_file()
        });
        let archive = if cached.is_some_and(|c| c.fingerprint == fingerprint) {
            cached
        } else {
            // 源文件可能正在进入下一会话。去抖期间只允许沿用已确认的旧归档，
            // 同会话头部变化则必须重新压缩，让对端能按清单哈希修复外库。
            let probe = path.clone();
            let actual = tokio::task::spawn_blocking(move || verify::latest_sesno_of(&probe)).await?;
            match actual {
                Some(n) if n == confirmed => None,
                Some(n) if n > confirmed && cached.is_some() => cached,
                _ => continue,
            }
        };
        let (hash, cba_name) = if let Some(c) = archive {
            (c.hash.clone(), c.cba_name.clone())
        } else {
            match compress_and_cache_archive(&path, &record.file_name, Some(confirmed), Some(record.dbnum), paths).await {
                Ok(prepared) => (prepared.hash, prepared.versioned_name),
                Err(PrepareArchiveError::ConcurrentModification(reason)) => {
                    log::warn!("relay-manifest {reason}，本轮不登记这个库");
                    continue;
                }
                Err(PrepareArchiveError::Other(err)) => return Err(err),
            }
        };
        let (project, rel_path) = relative_to_roots(&path, roots);
        owned.push(OwnedEntry {
            dbnum: record.dbnum,
            file_name: record.file_name.clone(),
            project,
            rel_path,
            sesno: confirmed,
            hash,
            url: protocol::tokenized_url(&config.archives_url(), &cba_name, config.shared_secret_opt(), now_secs),
        });
    }
    owned.sort_by_key(|e| e.dbnum);

    let held = watermarks
        .values()
        .map(|w| HeldEntry { dbnum: w.dbnum, file_name: w.file_name.clone(), sesno: w.sesno })
        .collect();

    Ok(Manifest {
        version: MANIFEST_VERSION,
        group_id: config.group_id.clone(),
        location: config.location.clone(),
        project_code: config.project_code.clone(),
        location_dbs: own_dbs.into_iter().collect(),
        file_server_host: config.archives_url(),
        relay_version: env!("CARGO_PKG_VERSION").to_string(),
        generated_at: now.to_rfc3339(),
        owned,
        held,
        sig: String::new(),
    })
}

pub(crate) fn relative_to_roots(path: &Path, roots: &[(String, PathBuf)]) -> (String, String) {
    for (project, root) in roots {
        let root_abs = std::path::absolute(root).unwrap_or_else(|_| root.clone());
        let path_abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if let Ok(rel) = path_abs.strip_prefix(&root_abs) {
            return (project.clone(), rel.to_string_lossy().replace('\\', "/"));
        }
        if let Ok(rel) = path.strip_prefix(root) {
            return (project.clone(), rel.to_string_lossy().replace('\\', "/"));
        }
    }
    (
        String::new(),
        path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
    )
}

pub(crate) struct RelaySyncOptions {
    pub config: Arc<RelayConfig>,
    pub paths: RelayPaths,
    pub project_roots: Vec<(String, PathBuf)>,
    pub files: Arc<db_index::LocalFileIndex>,
    pub manifest: ManifestCoordinator,
    pub probe_cache: ProbeCacheHandle,
    pub clock: Arc<dyn Clock>,
    pub mqtt_bus: Arc<dyn MqttBus>,
    pub detect_interval_override: Option<Duration>,
    pub once: bool,
    pub publisher: Option<ConnReporter>,
    pub watch: Option<WatchReporter>,
    pub stop_rx: Option<tokio::sync::watch::Receiver<bool>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CycleReport {
    pub candidates: usize,
    pub baseline: usize,
    pub unchanged: usize,
    pub debounced: usize,
    pub broadcast: usize,
    pub empty_diff: usize,
    pub problems: usize,
}

impl CycleReport {
    fn needs_manifest(&self) -> bool {
        // 空差异同样会推进文件水位。对端没有元素广播可用，依靠清单获知新会话。
        self.broadcast > 0 || self.empty_diff > 0
    }

    fn is_quiet(&self) -> bool {
        self.baseline + self.debounced + self.broadcast + self.empty_diff + self.problems == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Baseline,
    Unchanged,
    Debounce,
    Inspect { watermark: u32 },
}

pub(crate) fn decide(latest_sesno: u32, fingerprint: &str, watermark: Option<&Watermark>) -> Step {
    let Some(watermark) = watermark else {
        return Step::Baseline;
    };
    if latest_sesno <= watermark.sesno {
        return Step::Unchanged;
    }
    if watermark.last_seen_fingerprint.as_deref() != Some(fingerprint) {
        return Step::Debounce;
    }
    Step::Inspect { watermark: watermark.sesno }
}

#[derive(Default)]
struct RelayState {
    last_problem: HashMap<u32, String>,
    index_bootstrapped: bool,
    warned_no_own_dbs: bool,
}

pub(crate) async fn run_relay_watch(options: RelaySyncOptions) -> anyhow::Result<()> {
    let RelaySyncOptions {
        config,
        paths,
        project_roots,
        files,
        manifest,
        probe_cache,
        clock,
        mqtt_bus,
        detect_interval_override,
        once,
        publisher: conn_reporter,
        watch: watch_reporter,
        mut stop_rx,
    } = options;
    let identity = MqttIdentity::from_config(&config);
    let publisher = MqttFilePublisher::start_with_reporter(
        mqtt_bus.as_ref(),
        Arc::clone(&config),
        paths.clone(),
        conn_reporter,
        Arc::clone(&clock),
    );
    let mut state = RelayState::default();
    let mut manifest_state = PublishState::default();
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
        let regular_wait = detect_interval_override.unwrap_or_else(|| Duration::from_secs(interval));
        let outcome = run_cycle(&config, &paths, &probe_cache, &project_roots, &files, &publisher, &mut state).await;
        // 新指纹仍须由下一轮独立扫描确认。只有待确认的轮次缩短等待。
        let sleep_dur = if outcome.as_ref().is_ok_and(|report| report.debounced != 0) {
            regular_wait.min(Duration::from_secs(2))
        } else {
            regular_wait
        };
        let watermark_changed = outcome.as_ref().is_ok_and(CycleReport::needs_manifest);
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
            maybe_publish_manifest(
                &manifest,
                &publisher,
                &config,
                &paths,
                &project_roots,
                &mut manifest_state,
                watermark_changed || push_requested,
                clock.now_utc(),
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
            _ = tokio::time::sleep(sleep_dur) => {}
            _ = manifest.wait_push_request() => {
                log::info!("relay-sync 收到 relay/push，提前进入下一轮并重发清单");
                push_requested = true;
            }
            _ = stop_wait => {
                return Ok(());
            }
        }
    }
}

async fn run_cycle(
    config: &RelayConfig,
    paths: &RelayPaths,
    probe_cache: &ProbeCacheHandle,
    project_roots: &[(String, PathBuf)],
    files: &db_index::LocalFileIndex,
    publisher: &MqttFilePublisher,
    state: &mut RelayState,
) -> anyhow::Result<CycleReport> {
    let force = !state.index_bootstrapped && !paths.sqlite.exists();
    let scan = db_index::rebuild_file_index(paths, probe_cache, project_roots, force, &config.location_dbs).await?;
    state.index_bootstrapped = true;
    log::debug!("relay-sync db_index: scanned={} skipped={} db_files={}", scan.scanned, scan.skipped, scan.db_files);

    let sqlite = paths.sqlite.clone();
    let store = RelayStore::new(&sqlite);
    let store_records = store.clone();
    let records = tokio::task::spawn_blocking(move || store_records.all_db_files()).await?;
    files.merge_records(&records);
    let watermarks = tokio::task::spawn_blocking(move || store.load_watermarks()).await??;
    let own_dbs = &config.location_dbs;
    let mut report = CycleReport::default();
    if own_dbs.is_empty() {
        if !state.warned_no_own_dbs {
            state.warned_no_own_dbs = true;
            log::warn!("relay-sync location_dbs 为空：本站不广播任何库，只接收。要让本站成为某些库的源站请在 relay.toml 里填 location_dbs");
        }
        return Ok(report);
    }

    for record in records {
        if !own_dbs.contains(&record.dbnum) {
            continue;
        }
        report.candidates += 1;
        process_record(&record, watermarks.get(&record.dbnum), paths, publisher, state, &mut report).await;
    }
    Ok(report)
}

async fn process_record(
    record: &DbFileRecord,
    watermark: Option<&Watermark>,
    paths: &RelayPaths,
    publisher: &MqttFilePublisher,
    state: &mut RelayState,
    report: &mut CycleReport,
) {
    let location = publisher.config.location.as_str();
    let dbnum = record.dbnum;
    let file_name = record.file_name.as_str();
    let fingerprint = record.fingerprint.as_str();
    let latest = record.latest_sesno;

    let watermark_sesno = match decide(latest, fingerprint, watermark) {
        Step::Baseline => {
            set_watermark(&paths.sqlite, dbnum, file_name, latest, Some(fingerprint)).await;
            log::info!("relay-sync 基线 dbnum={dbnum} {file_name}: sesno={latest}（首次见到，只记水位不广播）");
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
            log::info!("relay-sync 去抖 dbnum={dbnum} {file_name}: sesno {previous} -> {latest}，指纹刚变，等下一轮");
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
    let mut row = LedgerRow::new(msg_id, Direction::Outbound, location, file_name, VerifyStatus::Skipped);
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
            log::info!("relay-sync dbnum={dbnum} {file_name}: 扫描时 sesno={latest}，打开时已是 {seen}（扫描后 E3D 又提交了），下一轮再判");
            report.debounced += 1;
        }
        Inspected::Ready(inspection) if inspection.diff_status == DiffStatus::Empty => {
            set_watermark(&paths.sqlite, dbnum, file_name, inspection.seen, Some(fingerprint)).await;
            row.sesno_seen = Some(inspection.seen);
            row.diff = inspection.tally;
            row.diff_status = Some(DiffStatus::Empty);
            row.verify_detail = Some(join_notes(
                format!("empty_diff: 水位 {watermark_sesno} -> {} 只推水位，未广播", inspection.seen),
                inspection.detail,
            ));
            log::info!("relay-sync dbnum={dbnum} {file_name}: sesno {watermark_sesno} -> {} 无元素变更，只推水位", inspection.seen);
            report.empty_diff += 1;
            state.last_problem.remove(&dbnum);
            RelayStore::new(&paths.sqlite).record_ledger(vec![row]).await;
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
            match publisher.publish_source_files(std::slice::from_ref(&file)).await {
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
                    row.verify_status = VerifyStatus::PublishFailed;
                    row.sesno_seen = Some(inspection.seen);
                    row.diff = file.diff;
                    row.diff_status = Some(inspection.diff_status);
                    row.changes = file.changes;
                    row.verify_detail = Some(join_notes(format!("publish_failed: {error:#}"), file.verify_detail));
                    report.problems += 1;
                    record_problem(&paths.sqlite, state, dbnum, format!("publish_failed:{latest}"), row).await;
                }
            }
        }
    }
}

async fn record_problem(sqlite_path: &Path, state: &mut RelayState, dbnum: u32, signature: String, row: LedgerRow) {
    let detail = row.verify_detail.clone().unwrap_or_default();
    if state.last_problem.get(&dbnum) == Some(&signature) {
        log::debug!("relay-sync dbnum={dbnum} {}: {} 仍未恢复（{detail}）", row.file_name, row.verify_status.as_str());
        return;
    }
    log::warn!("relay-sync dbnum={dbnum} {}: {} {detail}", row.file_name, row.verify_status.as_str());
    state.last_problem.insert(dbnum, signature);
    RelayStore::new(sqlite_path).record_ledger(vec![row]).await;
}

async fn set_watermark(sqlite_path: &Path, dbnum: u32, file_name: &str, sesno: u32, fingerprint: Option<&str>) {
    let sqlite_path = sqlite_path.to_path_buf();
    let file_name = file_name.to_string();
    let fingerprint = fingerprint.map(str::to_string);
    let result = tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).set_watermark(dbnum, &file_name, sesno, fingerprint.as_deref())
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
        RelayStore::new(&sqlite_path).touch_watermark_fingerprint(dbnum, &fingerprint)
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

#[derive(Debug)]
pub(crate) enum Inspected {
    OpenFailed(String),
    ChangedSinceScan { seen: u32 },
    Ready(Inspection),
}

#[derive(Debug)]
pub(crate) struct Inspection {
    pub seen: u32,
    pub diff_status: DiffStatus,
    pub tally: Option<DiffTally>,
    pub changes: Vec<ChangeEntry>,
    pub detail: Option<String>,
}

pub(crate) fn inspect_blocking(path: &Path, watermark: u32, latest_sesno: u32) -> Inspected {
    use e3d_io::session::{ChangeKind, SessionSelector};

    let mut engine = match e3d_io::ReadOnlyEngine::open(path) {
        Ok(engine) => engine,
        Err(error) => {
            return Inspected::OpenFailed(super::text::truncate_detail(format!(
                "e3d-io open: {error} ({})",
                path.display()
            )));
        }
    };
    let seen = engine.session().sesno;
    if seen != latest_sesno {
        return Inspected::ChangedSinceScan { seen };
    }

    let diff = match engine.diff_sessions(SessionSelector::AtOrBefore(watermark), SessionSelector::Latest) {
        Ok(diff) => diff,
        Err(error) => {
            return Inspected::Ready(Inspection {
                seen,
                diff_status: DiffStatus::Unavailable,
                tally: None,
                changes: Vec::new(),
                detail: Some(super::text::truncate_detail(format!("diff_unavailable: {error}"))),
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
        notes.push(format!("diff_from_resolved={} (watermark={watermark} 已不在会话链上)", diff.from.sesno));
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
                    ChangeKind::Modified { relocated_only: true } => "relocated",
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

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(page: &mut [u8], offset: usize, value: u32) {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn write_synthetic_e3d_db(path: &Path, dbnum: u32, sesno: u32) {
        const WORDS_PER_PAGE: u32 = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE as usize * 4;
        let primary = (dbnum & 0x1FFF) | (1 << 13) | ((dbnum & 0x3E000) << 13);
        let mut pages = vec![vec![0_u8; PAGE_BYTES]; 4];
        put_u32(&mut pages[0], 0x08, dbnum);
        put_u32(&mut pages[0], 0x28, 1);
        put_u32(&mut pages[0], 0x2C, 1);
        put_u32(&mut pages[0], 0x30, 1);
        put_u32(&mut pages[0], 0x34, WORDS_PER_PAGE);
        put_u32(&mut pages[0], 0x38, primary);

        put_u32(&mut pages[1], 0x00, 3);
        put_u32(&mut pages[1], 0x04, u32::MAX);
        put_u32(&mut pages[1], 0x0C, sesno);
        put_u32(&mut pages[1], 0x1C, 2);
        put_u32(&mut pages[1], 0x20, 1);

        put_u32(&mut pages[2], 0x00, 5);
        for (index, value) in [13_387_743_u32, 0, 2, 2, 0, 53].into_iter().enumerate() {
            put_u32(&mut pages[2], (index + 1) * 4, value);
        }
        for (index, value) in [primary, 0, 3, (20_u32 << 12) | 1].into_iter().enumerate() {
            put_u32(&mut pages[2], (7 + index) * 4, value);
        }

        put_u32(&mut pages[3], 0x00, 7);
        for (index, value) in [11, primary, 0, 818_429, 0, 0, 0, 0, 0, 0, 0].into_iter().enumerate() {
            put_u32(&mut pages[3], 40 + index * 4, value);
        }

        let mut bytes = Vec::with_capacity(pages.len() * PAGE_BYTES);
        for page in pages {
            bytes.extend_from_slice(&page);
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn watermark(sesno: u32, fingerprint: Option<&str>) -> Watermark {
        Watermark {
            dbnum: 7001,
            file_name: "acp7001_0001".into(),
            sesno,
            last_seen_fingerprint: fingerprint.map(str::to_string),
        }
    }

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
        );
    }

    #[test]
    fn confirmed_empty_diff_pushes_manifest_and_failed_push_retries() {
        let now = Utc::now();
        let mut state = PublishState { last_published_at: Some(now), ..Default::default() };
        let mut report = CycleReport { debounced: 1, unchanged: 2, ..Default::default() };
        assert!(!state.due(300, report.needs_manifest(), now));
        report.empty_diff = 1;
        assert_eq!(report.broadcast, 0);
        assert!(state.due(300, report.needs_manifest(), now));
        state.last_error = Some("build failed".into());
        assert!(state.due(300, false, now));
        state.last_error = None;
        assert!(!state.due(300, false, now));
        report.empty_diff = 0;
        report.broadcast = 1;
        assert!(report.needs_manifest());
    }

    #[test]
    fn held_change_forces_exactly_one_publish() {
        let coordinator = ManifestCoordinator::default();
        let now = Utc::now();
        let mut state = PublishState::default();
        state.last_published_at = Some(now);
        assert!(!state.due(300, coordinator.take_held_changed(), now));
        coordinator.note_held_changed();
        coordinator.note_held_changed();
        assert!(state.due(300, coordinator.take_held_changed(), now));
        assert!(!coordinator.take_held_changed());
    }

    #[test]
    fn publish_state_due_logic() {
        let t0 = DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap();
        let mut state = PublishState::default();
        assert!(state.due(300, false, t0));
        state.last_published_at = Some(t0);
        assert!(!state.due(300, false, t0 + chrono::Duration::seconds(299)));
        assert!(state.due(300, false, t0 + chrono::Duration::seconds(300)));
        assert!(state.due(300, true, t0));
    }

    #[test]
    fn relative_to_roots_and_wire_format() {
        let roots = vec![("SCB".to_string(), PathBuf::from("project/SCB"))];
        let (project, rel) = relative_to_roots(Path::new("project/SCB/scb000/scb6000_0001"), &roots);
        assert_eq!((project.as_str(), rel.as_str()), ("SCB", "scb000/scb6000_0001"));
        let (project, rel) = relative_to_roots(Path::new("elsewhere/x_0001"), &roots);
        assert_eq!((project.as_str(), rel.as_str()), ("", "x_0001"));
    }

    #[test]
    fn decide_follows_plan_order() {
        assert_eq!(decide(270, "1:1", None), Step::Baseline);
        assert_eq!(decide(270, "2:2", Some(&watermark(270, Some("1:1")))), Step::Unchanged);
        assert_eq!(decide(269, "1:1", Some(&watermark(270, Some("1:1")))), Step::Unchanged);
        assert_eq!(decide(271, "2:2", Some(&watermark(270, Some("1:1")))), Step::Debounce);
        assert_eq!(decide(271, "2:2", Some(&watermark(270, None))), Step::Debounce);
        assert_eq!(decide(271, "2:2", Some(&watermark(270, Some("2:2")))), Step::Inspect { watermark: 270 });
    }

    #[test]
    fn inspect_non_e3d_file_is_open_failed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not_a_db_0001");
        std::fs::write(&file, b"definitely not an e3d database").unwrap();
        match inspect_blocking(&file, 1, 2) {
            Inspected::OpenFailed(detail) => assert!(detail.starts_with("e3d-io open:"), "{detail}"),
            other => panic!("expected OpenFailed, got {other:?}"),
        }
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
    }

    #[tokio::test]
    async fn build_manifest_with_backup_keep_zero_still_keeps_two_cba_versions() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path().join("relay"));
        paths.ensure_dirs().unwrap();
        let project_root = dir.path().join("SCB");
        let db_dir = project_root.join("scb000");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join("scb6000_0001");
        write_synthetic_e3d_db(&db_path, 6000, 7);
        assert_eq!(verify::latest_sesno_of(&db_path), Some(7));

        let cache = ProbeCacheHandle::default();
        let store = RelayStore::new(&paths.sqlite);
        store.ensure_schema_blocking().unwrap();
        let roots = vec![("SCB".to_string(), project_root)];
        let scan = db_index::prescan_roots(&store, &cache, &roots, false, &[]);
        assert_eq!(scan.db_files, 1);
        store.set_watermark(6000, "scb6000_0001", 7, None).unwrap();

        std::fs::write(paths.archives.join("scb6000_0001.s5.cba"), b"old-5").unwrap();
        std::fs::write(paths.archives.join("scb6000_0001.s6.cba"), b"old-6").unwrap();

        let mut config = RelayConfig::for_test("scb-main", "site-a");
        config.location_dbs = vec![6000];
        config.backup_keep = 0;

        let manifest = build_manifest(&config, &paths, &roots, Utc::now()).await.unwrap();
        assert_eq!(manifest.owned.len(), 1);
        assert_eq!(manifest.owned[0].sesno, 7);

        let mut remaining: Vec<String> = std::fs::read_dir(&paths.archives)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec!["scb6000_0001.cba", "scb6000_0001.s6.cba", "scb6000_0001.s7.cba"],
            "backup_keep = 0 不应抹掉 CBA_VERSIONS_KEEP = 2 留下的最近两版归档"
        );
    }

    #[tokio::test]
    async fn manifest_refreshes_same_session_bytes_without_advancing_watermark() {
        let dir = tempfile::tempdir().unwrap();
        let paths = RelayPaths::under(dir.path().join("relay"));
        paths.ensure_dirs().unwrap();
        let root = dir.path().join("SCB");
        let db_dir = root.join("scb000");
        std::fs::create_dir_all(&db_dir).unwrap();
        let name = "scb6000_0001";
        let db = db_dir.join(name);
        write_synthetic_e3d_db(&db, 6000, 7);
        let store = RelayStore::new(&paths.sqlite);
        store.ensure_schema_blocking().unwrap();
        let roots = vec![("SCB".to_owned(), root)];
        assert_eq!(db_index::prescan_roots(&store, &ProbeCacheHandle::default(), &roots, false, &[]).db_files, 1);
        store.set_watermark(6000, name, 7, None).unwrap();
        let mut config = RelayConfig::for_test("scb-main", "site-a");
        config.location_dbs = vec![6000];

        let before = build_manifest(&config, &paths, &roots, Utc::now()).await.unwrap();
        assert_eq!(before.owned[0].hash, verify::blake2b512_file_hex(&db).unwrap());
        // Design 登录会改写文件头，即使没有 SAVEWORK，文件长度和会话号也都不变。
        let mut bytes = std::fs::read(&db).unwrap();
        bytes[383] ^= 1;
        std::fs::write(&db, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&db).unwrap();
        file.set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)).unwrap();
        drop(file);
        assert_eq!(verify::latest_sesno_of(&db), Some(7));
        let after = build_manifest(&config, &paths, &roots, Utc::now()).await.unwrap();
        assert_eq!(after.owned[0].sesno, 7);
        assert_eq!(after.owned[0].hash, verify::blake2b512_file_hex(&db).unwrap());
        assert_ne!(before.owned[0].hash, after.owned[0].hash);
        assert_eq!(store.load_watermarks().unwrap()[&6000].sesno, 7);

        // 新会话尚未越过去抖门槛时，旧版本仍然可以下载。失败的重压不能覆盖它。
        let published = paths.archives.join(cba_file_name(name, Some(7)));
        let old = std::fs::read(&published).unwrap();
        write_synthetic_e3d_db(&db, 6000, 8);
        let pending = build_manifest(&config, &paths, &roots, Utc::now()).await.unwrap();
        assert_eq!(pending.owned[0].hash, after.owned[0].hash);
        assert_eq!(pending.owned[0].sesno, 7);
        let err = compress_and_cache_archive(&db, name, Some(7), Some(6000), &paths).await;
        assert!(matches!(err, Err(PrepareArchiveError::ConcurrentModification(_))));
        assert_eq!(std::fs::read(&published).unwrap(), old);
        assert_eq!(store.load_all_source_caches().unwrap()[&6000].hash, after.owned[0].hash);
        assert_eq!(std::fs::read_dir(&paths.temp).unwrap().count(), 0);
        std::fs::remove_file(published).unwrap();
        let skipped = build_manifest(&config, &paths, &roots, Utc::now()).await.unwrap();
        assert!(skipped.owned.is_empty());
    }
}
