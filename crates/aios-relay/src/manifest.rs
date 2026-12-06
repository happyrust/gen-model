//! 对账清单（relay-hardening P1-1，2026-11-06）。
//! 此前补课只靠 broker 的 retained 消息（单 topic 只留全网最后一条）和「下一次变更再广播」：
//!   本站没有这个文件时按清单里的 `project` + `rel_path` 推出落盘路径——**新站点首次全量**就是这么来的。
//!   自有库的滞后（我最近广播的 sesno − 对方水位）与冲突（`duplicate_location` / `dbnums_overlap`）算出来，

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use super::config::{self, RelayConfig, RelayPaths};
use super::conflicts::{ConflictRegistry, ConflictWarning};
use super::db_index::{self};
use super::file_sync::MqttFilePublisher;
use super::inbox::{self, InboxItem};
use super::protocol::{self, SignatureVerdict};
use super::runtime::RelayContext;
use super::store::{RelayStore, StoredPeer};
use super::verify;

/// 清单线格式版本：加了 `group_id`，`pws_version` 改成 `relay_version`。
pub const MANIFEST_VERSION: u32 = 2;

/// 清单里一个自有库。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedEntry {
    pub dbnum: u32,
    pub file_name: String,
    /// 所属工程名（`included_projects` 里的那个）与相对该工程根的路径，接收端据此为没有的文件推落盘位置。
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub rel_path: String,
    pub sesno: u32,
    pub hash: String,
    pub url: String,
}

/// 清单里一条水位（本站手里的每个库到哪个 sesno，含别人的库）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeldEntry {
    pub dbnum: u32,
    pub file_name: String,
    pub sesno: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub group_id: String,
    pub location: String,
    pub project_code: String,
    pub location_dbs: Vec<u32>,
    /// 线格式字段名沿用。填的是 [`RelayConfig::archives_url`]。
    pub file_server_host: String,
    #[serde(rename = "relay_version", default)]
    pub relay_version: String,
    /// RFC 3339。
    pub generated_at: String,
    pub owned: Vec<OwnedEntry>,
    pub held: Vec<HeldEntry>,
    #[serde(default)]
    pub sig: String,
}

impl Manifest {
    pub fn topic(&self) -> String { protocol::manifest_topic(&self.group_id, &self.location) }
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

// 实例级发布调度与状态协调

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
    pub fn request_push(&self) {
        self.inner.push_notify.notify_one();
    }

    pub async fn wait_push_request(&self) {
        self.inner.push_notify.notified().await;
    }

    pub fn note_held_changed(&self) {
        self.inner.held_changed.store(true, Ordering::Relaxed);
    }

    fn take_held_changed(&self) -> bool {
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

/// 轮询侧的发布节拍。
#[derive(Debug, Default)]
pub struct PublishState {
    last_published: Option<Instant>,
    pub last_published_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

/// 给 `GET /status` 看的最近一次发布。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PublishSnapshot {
    pub last_published_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

impl PublishState {
    pub fn due(&self, interval_secs: u64, force: bool) -> bool {
        if force {
            return true;
        }
        match self.last_published {
            None => true,
            Some(at) => at.elapsed() >= Duration::from_secs(interval_secs.max(10)),
        }
    }
}

/// 轮询每轮末尾调：到点 / 刚广播过 / 被 `request_push` 唤醒 / 收包推进了水位才真发。
pub(crate) async fn maybe_publish(
    coordinator: &ManifestCoordinator,
    publisher: &MqttFilePublisher,
    config: &RelayConfig,
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
    state: &mut PublishState,
    force: bool,
) {
    let held_changed = coordinator.take_held_changed();
    if !state.due(config.manifest_interval_secs, force || held_changed) {
        return;
    }
    match build(config, paths, roots).await {
        Ok(mut manifest) => {
            let topic = manifest.topic();
            match publisher
                .publish_json(&topic, &mut manifest, |item, sig| item.sig = sig, true)
                .await
            {
                Ok(_) => {
                    state.last_published = Some(Instant::now());
                    state.last_published_at = Some(Utc::now());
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

/// 组装本站清单：自有库逐个登记**已确认的版本**（= 本站水位，即轮询已判定并广播过 / 基线记下的 sesno），
pub async fn build(
    config: &RelayConfig,
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
) -> anyhow::Result<Manifest> {
    let own_dbs: BTreeSet<u32> = config.location_dbs.iter().copied().collect();
    let records = db_index::load_all_db_files_ro(paths.sqlite.clone())
        .await
        .unwrap_or_default();
    let now_secs = Utc::now().timestamp().max(0) as u64;
    let archives_dir = paths.archives.clone();
    let temp_dir = paths.temp.clone();
    let store = RelayStore::new(&paths.sqlite);
    let store_for_wm = store.clone();
    let watermarks = tokio::task::spawn_blocking(move || store_for_wm.load_watermarks()).await??;
    let store_for_cache = store.clone();
    let source_caches = tokio::task::spawn_blocking(move || store_for_cache.load_all_source_caches())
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
        let fingerprint = match db_index::file_fingerprint(&path) {
            Ok(fp) => fp,
            Err(error) => {
                log::debug!("relay-manifest 跳过 {}: {error}", record.file_name);
                continue;
            }
        };
        let cached = source_caches.get(&record.dbnum);
        let (hash, cba_name) = match cached {
            Some(c) if c.sesno == confirmed && archives_dir.join(&c.cba_name).exists() => {
                (c.hash.clone(), c.cba_name.clone())
            }
            _ => {
                let probe = path.clone();
                let actual = tokio::task::spawn_blocking(move || verify::latest_sesno_of(&probe)).await.ok().flatten();
                if actual != Some(confirmed) {
                    log::debug!(
                        "relay-manifest 跳过 {}: 文件当前 sesno={:?} ≠ 水位 {confirmed}，且没有水位那一版的 CBA，等广播后再登记",
                        record.file_name,
                        actual
                    );
                    continue;
                }
                let (hash, written) = super::file_sync::compress_to_archives(
                    &path,
                    &record.file_name,
                    Some(confirmed),
                    &archives_dir,
                    &temp_dir,
                    config.backup_keep,
                )
                .await?;
                let after = db_index::file_fingerprint(&path).unwrap_or_default();
                if after != fingerprint {
                    log::warn!("relay-manifest {}: 压缩期间文件被改写（指纹 {fingerprint} → {after}），本轮不登记这个库", record.file_name);
                    continue;
                }
                store_cache_at(
                    paths.sqlite.clone(),
                    record.dbnum,
                    &record.file_name,
                    confirmed,
                    &fingerprint,
                    &hash,
                    &written,
                )
                .await;
                (hash, written)
            }
        };
        let (project, rel_path) = relative_to_roots(&path, &roots);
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
        generated_at: Utc::now().to_rfc3339(),
        owned,
        held,
        sig: String::new(),
    })
}

/// `(工程名, 相对工程根的路径)`；不在任何工程根下时工程名为空、rel_path 只剩文件名。
pub fn relative_to_roots(path: &Path, roots: &[(String, PathBuf)]) -> (String, String) {
    for (project, root) in roots {
        let root_abs = std::path::absolute(root).unwrap_or_else(|_| root.clone());
        let path_abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        if let Ok(rel) = path_abs.strip_prefix(&root_abs) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            return (project.clone(), rel);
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

pub(crate) async fn store_cache_at(
    sqlite_path: PathBuf,
    dbnum: u32,
    file_name: &str,
    sesno: u32,
    fingerprint: &str,
    hash: &str,
    cba_name: &str,
) {
    let (file_name, fingerprint, hash, cba_name) =
        (file_name.to_string(), fingerprint.to_string(), hash.to_string(), cba_name.to_string());
    let result = tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite_path).put_source_cache(dbnum, &file_name, sesno, &fingerprint, &hash, &cba_name)
    })
    .await;
    if let Ok(Err(error)) = result {
        log::debug!("relay-manifest 写 hash 缓存失败 dbnum={dbnum}: {error}");
    }
}

// 接收 + 对账

/// 收到一条清单：验签 → 组 / 回声 → 存 `relay_peers` → 对账入收件箱。
pub(crate) async fn handle_incoming(context: &RelayContext, topic: &str, payload: &[u8]) {
    let manifest: Manifest = match serde_json::from_slice(payload) {
        Ok(parsed) => parsed,
        Err(error) => {
            log::warn!("relay-manifest {topic} 无法解析，已跳过（{} 字节）: {error}", payload.len());
            return;
        }
    };
    let (topic_group, topic_location) = protocol::parse_manifest_topic(topic).unwrap_or(("", ""));
    if !topic_location.is_empty() && !config::same_ident(topic_location, &manifest.location) {
        log::warn!("relay-manifest 主题 {topic} 与清单 location={} 不一致，按清单内容记录", manifest.location);
    }
    let group_bad = (!topic_group.is_empty() && !config::same_ident(topic_group, &context.config.group_id))
        || !config::same_ident(&manifest.group_id, &context.config.group_id);
    let own_echo = config::same_ident(&manifest.location, &context.config.location);
    let our_host = context.config.archives_url();
    let self_host = same_host(&manifest.file_server_host, &our_host);
    let sig_rejected = match protocol::verify_bytes(payload, context.config.shared_secret_opt()) {
        SignatureVerdict::Valid | SignatureVerdict::NotRequired => None,
        SignatureVerdict::Missing if !context.config.require_signature => None,
        SignatureVerdict::Missing => Some("rejected: 清单未签名而本站要求签名".to_string()),
        SignatureVerdict::Mismatch => Some("rejected: 清单签名校验不通过".to_string()),
    };
    // broker 按主题留最后一条 retained。本站改回不重名的 location 后，旧主题上仍是我们自己
    if self_host && !own_echo && sig_rejected.is_none() {
        if forget_stored_self_at(context.paths.sqlite.clone(), &manifest.location, &our_host).await {
            context.conflicts.clear_dbnums_overlap(&manifest.location);
        }
        context.conflicts.clear_duplicate_location(&manifest.location);
        log::debug!("relay-manifest 忽略本站留在旧 location={} 上的清单", manifest.location);
        return;
    }
    if own_echo && hosts_differ(&manifest.file_server_host, &our_host) {
        context.conflicts.record_duplicate_location(
            &manifest.location,
            &our_host,
            &manifest.file_server_host,
            "manifest_on_own_topic",
        );
    } else if own_echo && self_host && !group_bad && sig_rejected.is_none() {
        context.conflicts.clear_duplicate_location(&manifest.location);
    }
    if own_echo && !group_bad {
        return;
    }
    let rejected = match (group_bad, sig_rejected) {
        (false, reason) => reason,
        (true, None) => Some("rejected: group_mismatch".to_string()),
        (true, Some(reason)) if reason.contains("group_mismatch") => Some(reason),
        (true, Some(reason)) => Some(format!("{reason}; group_mismatch")),
    };
    if !own_echo {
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
    }
    store_peer_at(context.paths.sqlite.clone(), &context.conflicts, &manifest, payload, rejected.as_deref()).await;
    if let Some(reason) = rejected {
        log::warn!("relay-manifest 来自 {} 的清单被拒收: {reason}", manifest.location);
        return;
    }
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
            .upsert_peer(&location, &text, outcome, detail.as_deref(), Utc::now())
            .map_err(|e| e.to_string())?;
        if let Some(body) = prev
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

/// 校验并清理对端清单里的相对路径：只允许 `Normal` 分量，拒绝空串、根路径、盘符/UNC/ADS (`:`) 及 `.`/`..`。
pub(crate) fn sanitize_rel_path(rel_path: &str) -> Option<PathBuf> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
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

/// 本站手里一份副本的现状，给 [`plan_reconcile`] 判「水位够了但文件其实不对」用。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalCopy {
    /// 文件在盘上。
    pub present: bool,
    /// 文件的 Blake2b512（在盘上且算得出来时）。
    pub hash: Option<String>,
}

/// 对账判定（纯函数，便于单测）：对方自有库中，本站该补哪些。
/// - 文件在本站索引里 → 按索引路径落；不在 → 用 `project` / `rel_path` 在本站同名工程根下推出路径；
pub fn plan_reconcile(
    manifest: &Manifest,
    own_dbs: &BTreeSet<u32>,
    watermarks: &BTreeMap<u32, u32>,
    indexed: &BTreeMap<String, PathBuf>,
    roots: &[(String, PathBuf)],
    local: &BTreeMap<String, LocalCopy>,
) -> Vec<InboxItem> {
    let msg_id = format!("{}{}:{}", inbox::MANIFEST_MSG_PREFIX, manifest.location, manifest.generated_at);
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
                Some(copy) if *have == entry.sesno => copy
                    .hash
                    .as_deref()
                    .is_some_and(|hash| !hash.eq_ignore_ascii_case(entry.hash.trim())),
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
            msg_id: msg_id.clone(),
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

/// 按当前上下文对一份清单对账并入队；返回新入队 / 刷新的行数。
pub async fn reconcile(context: &RelayContext, manifest: &Manifest) -> usize {
    if !config::same_ident(&manifest.group_id, &context.config.group_id)
        || config::same_ident(&manifest.location, &context.config.location)
    {
        return 0;
    }
    let own_dbs: BTreeSet<u32> = context.config.location_dbs.iter().copied().collect();
    let sqlite = context.paths.sqlite.clone();
    let watermarks: BTreeMap<u32, u32> = match tokio::task::spawn_blocking(move || {
        RelayStore::new(&sqlite).load_watermarks()
    })
    .await
    {
        Ok(Ok(map)) => map.into_iter().map(|(dbnum, w)| (dbnum, w.sesno)).collect(),
        _ => BTreeMap::new(),
    };
    let indexed: BTreeMap<String, PathBuf> = context.files.snapshot();
    let roots = context.project_roots.as_slice();
    // 只对「水位看起来够了」的条目查副本现状（存在性 + 指纹缓存的 hash），别的条目反正都要补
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
    let items = plan_reconcile(manifest, &own_dbs, &watermarks, &indexed, &roots, &local);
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
    inbox::enqueue_at(context.paths.sqlite.clone(), items)
        .await
        .iter()
        .filter(|o| matches!(o, inbox::EnqueueOutcome::Queued { .. } | inbox::EnqueueOutcome::Refreshed { .. }))
        .count()
}

/// 对方自有库里、本站副本已经对齐（水位够、文件在、无需修复）的，补上只读属性。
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
            && !super::file_sync::is_readonly(path)
        {
            super::file_sync::set_readonly(path, true);
            log::info!("relay-manifest 对账：{} 是 {} 的库、本站副本已对齐，设为只读", entry.file_name, manifest.location);
        }
    }
}

/// 盘上副本现状：存在性 + hash（`ledger::cached_copy_hash_blocking_at`，按指纹缓存）。算不出 hash 的只记存在性。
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

/// `POST relay/pull`：把已收到的全部对端清单重新对账一遍（含 dead 行重新排队）。
pub(crate) async fn pull_all(context: &RelayContext) -> (usize, usize) {
    let peers = load_peers_at(context.paths.sqlite.clone()).await;
    let mut queued = 0;
    let mut considered = 0;
    for peer in peers.into_iter().filter(|peer| peer.outcome == "ok") {
        let Ok(manifest) = serde_json::from_str::<Manifest>(&peer.manifest) else {
            continue;
        };
        if !config::same_ident(&manifest.group_id, &context.config.group_id) {
            continue;
        }
        considered += 1;
        queued += reconcile(context, &manifest).await;
    }
    (considered, queued)
}

pub async fn load_peers_at(sqlite_path: PathBuf) -> Vec<StoredPeer> {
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

/// 把存着的对端清单算成强类型视图。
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
        let held: BTreeMap<u32, u32> = manifest.held.iter().map(|h| (h.dbnum, h.sesno)).collect();
        let lag: Vec<LagEntry> = own_dbs
            .iter()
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
        if config::same_ident(&manifest.location, own_location) {
            warnings.push(ConflictWarning {
                kind: "duplicate_location".into(),
                location: manifest.location.clone(),
                dbnums: Vec::new(),
            });
        }
        if !overlap.is_empty() {
            warnings.push(ConflictWarning {
                kind: "dbnums_overlap".into(),
                location: manifest.location.clone(),
                dbnums: overlap,
            });
        }
        let (outcome, detail) = if config::same_ident(&manifest.group_id, own_group) {
            (peer.outcome.clone(), peer.detail.clone())
        } else {
            let detail = match peer.detail.as_deref() {
                Some(text) if text.contains("group_mismatch") => text.to_string(),
                Some(text) => format!("{text}; group_mismatch"),
                None => "rejected: group_mismatch".to_string(),
            };
            ("rejected".to_string(), Some(detail))
        };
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

    #[test]
    fn held_change_forces_exactly_one_publish() {
        let coordinator = ManifestCoordinator::default();
        let mut state = PublishState::default();
        state.last_published = Some(Instant::now());
        assert!(!state.due(300, coordinator.take_held_changed()), "刚发过、水位没变：不发");
        coordinator.note_held_changed();
        coordinator.note_held_changed();
        assert!(state.due(300, coordinator.take_held_changed()), "收包推进了水位：下一轮就发");
        assert!(!coordinator.take_held_changed(), "标记只消费一次");
    }

    fn manifest() -> Manifest {
        Manifest {
            version: 2,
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
            held: vec![HeldEntry { dbnum: 6000, file_name: "scb6000_0001".into(), sesno: 33 }, HeldEntry { dbnum: 7000, file_name: "scb7000_0001".into(), sesno: 5 }],
            sig: String::new(),
        }
    }

    #[test]
    fn plan_reconcile_picks_behind_and_missing_files_only() {
        let m = manifest();
        let own: BTreeSet<u32> = [7000].into_iter().collect();
        let mut watermarks = BTreeMap::new();
        watermarks.insert(6000u32, 33u32); // 已同步
        let mut indexed = BTreeMap::new();
        indexed.insert("scb6000_0001".to_string(), PathBuf::from("project/SCB/scb000/scb6000_0001"));
        let roots = vec![("SCB".to_string(), PathBuf::from("project/SCB"))];
        let local = BTreeMap::new();
        let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
        // 6000 已同步不补；6001 本站没有 → 按 SCB 工程根推路径；6002 的工程 ZDJ 本站没有 → 跳过
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.file_name, "scb6001_0001");
        assert_eq!(item.declared_sesno, Some(7));
        assert_eq!(item.msg_id, "manifest:site-a:2026-11-06T10:00:00Z");
        let target = item.target_path.as_deref().unwrap();
        assert!(target.ends_with(&format!("scb000{}scb6001_0001", std::path::MAIN_SEPARATOR)), "{target}");
        assert!(target.starts_with("project"), "{target}");

        // 本站水位落后 → 补；本站自有库不收；索引里有的文件 target_path 为 None
        watermarks.insert(6000, 30);
        let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
        assert_eq!(items.iter().filter(|i| i.file_name == "scb6000_0001").count(), 1);
        assert_eq!(items.iter().find(|i| i.file_name == "scb6000_0001").unwrap().target_path, None);
        let own_6000: BTreeSet<u32> = [6000].into_iter().collect();
        assert!(plan_reconcile(&m, &own_6000, &watermarks, &indexed, &roots, &local).iter().all(|i| i.file_name != "scb6000_0001"));
        let mut evil = m.clone();
        evil.owned[1].rel_path = "../../etc/passwd".into();
        assert!(plan_reconcile(&evil, &own, &watermarks, &indexed, &roots, &local).iter().all(|i| i.file_name != "scb6001_0001"));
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
        // 同 sesno、hash 不同 → 补（索引里有 → target_path None，落到索引路径）
        local.insert("scb6000_0001".to_string(), LocalCopy { present: true, hash: Some("deadbeef".into()) });
        let items = pick(&local);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].declared_sesno, Some(33));
        assert_eq!(items[0].declared_hash.as_deref(), Some("h33"));
        assert_eq!(items[0].target_path, None);
        local.insert("scb6000_0001".to_string(), LocalCopy { present: false, hash: None });
        assert_eq!(pick(&local).len(), 1);
        let mut ahead = watermarks.clone();
        ahead.insert(6000, 40);
        assert_eq!(plan_reconcile(&m, &own, &ahead, &indexed, &roots, &local).iter().filter(|i| i.file_name == "scb6000_0001").count(), 1);
        local.insert("scb6000_0001".to_string(), LocalCopy { present: true, hash: Some("other".into()) });
        assert!(plan_reconcile(&m, &own, &ahead, &indexed, &roots, &local).iter().all(|i| i.file_name != "scb6000_0001"));
        // 算不出 hash（None）但文件在 → 按旧规则只比水位，不补
        local.insert("scb6000_0001".to_string(), LocalCopy { present: true, hash: None });
        assert!(pick(&local).is_empty());
    }

    #[test]
    fn relative_to_roots_and_wire_format() {
        let roots = vec![("SCB".to_string(), PathBuf::from("project/SCB"))];
        let (project, rel) = relative_to_roots(Path::new("project/SCB/scb000/scb6000_0001"), &roots);
        assert_eq!((project.as_str(), rel.as_str()), ("SCB", "scb000/scb6000_0001"));
        let (project, rel) = relative_to_roots(Path::new("elsewhere/x_0001"), &roots);
        assert_eq!((project.as_str(), rel.as_str()), ("", "x_0001"));
        let m = manifest();
        assert_eq!(m.topic(), "Sync/E3d/scb-main/manifest/site-a");
        let value = serde_json::to_value(&m).unwrap();
        assert_eq!(value["version"], 2);
        assert_eq!(value["group_id"], "scb-main");
        assert_eq!(value["relay_version"], "0.1");
        assert!(value.get("pws_version").is_none());
        let back: Manifest = serde_json::from_value(value).unwrap();
        assert_eq!(back, m);
        // 缺 sig / project / rel_path 也能读；线格式是 version 2 + group_id + relay_version
        let wire: Manifest = serde_json::from_str(
            r#"{"version":2,"group_id":"scb-main","location":"b","project_code":"p","location_dbs":[1],"file_server_host":"http://b","relay_version":"0","generated_at":"t","owned":[{"dbnum":1,"file_name":"f","sesno":2,"hash":"h","url":"u"}],"held":[]}"#,
        )
        .unwrap();
        assert_eq!(wire.version, 2);
        assert_eq!(wire.group_id, "scb-main");
        assert_eq!(wire.relay_version, "0");
        assert_eq!(wire.owned[0].project, "");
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
        mine.insert(7000u32, 9u32); // 我最近广播到 9，对方水位 5 → 落后 4
        mine.insert(7001, 3); // 对方没收过
        let now = DateTime::parse_from_rfc3339("2026-11-06T10:01:30Z").unwrap().with_timezone(&Utc);
        let snap = peers_snapshot_from("scb-main", "site-b", &[7000, 7001, 6001], &mine, &peers, 300, true, now);
        let view = serde_json::to_value(&snap).unwrap();
        assert!(view.get("success").is_none());
        assert!(view.get("mode").is_none());
        assert_eq!(view["relay_active"], true);
        let item = &view["items"][0];
        assert_eq!(item["age_secs"], 60);
        assert_eq!(item["stale"], false);
        assert_eq!(item["lag"][0]["lag"], 4);
        assert_eq!(item["lag"][0]["status"], "behind");
        assert_eq!(item["lag"][1]["status"], "never_received");
        assert_eq!(item["behind_count"], 2);
        // 6001 同时在对方 location_dbs 里 → dbnums_overlap
        assert_eq!(view["warnings"][0]["kind"], "dbnums_overlap");
        assert_eq!(view["warnings"][0]["dbnums"], serde_json::json!([6001]));
        let dup = peers_snapshot_from("scb-main", "SITE-A", &[], &mine, &peers, 300, false, now);
        assert_eq!(dup.warnings[0].kind, "duplicate_location");
        assert_eq!(view["items"][0]["group_id"], "scb-main");
        assert_eq!(view["items"][0]["relay_version"], "0.1");
        assert_eq!(view["items"][0]["outcome"], "ok");
        let mut foreign = m.clone();
        foreign.group_id = "other-group".into();
        foreign.location = "site-c".into();
        let peers = vec![StoredPeer {
            location: "site-c".into(),
            manifest: serde_json::to_string(&foreign).unwrap(),
            outcome: "ok".into(),
            detail: None,
            received_at: "2026-11-06T10:00:30Z".into(),
        }];
        let rejected = peers_snapshot_from("scb-main", "site-b", &[], &mine, &peers, 300, true, now);
        let rejected_json = serde_json::to_value(&rejected).unwrap();
        assert_eq!(rejected_json["items"][0]["outcome"], "rejected");
        assert!(
            rejected_json["items"][0]["detail"].as_str().unwrap_or("").contains("group_mismatch"),
            "{}",
            rejected_json["items"][0]["detail"]
        );
    }

    #[test]
    fn publish_state_due_logic() {
        let mut state = PublishState::default();
        assert!(state.due(300, false), "从未发过 → 到点");
        state.last_published = Some(Instant::now());
        assert!(!state.due(300, false));
        assert!(state.due(300, true), "force 不看节拍");
    }

    fn warns(conflicts: &ConflictRegistry, kind: &str, location: &str) -> bool {
        conflicts
            .as_warnings()
            .iter()
            .any(|warning| warning.kind == kind && warning.location == location)
    }

    fn wire(location: &str, host: &str, dbs: &[u32]) -> Vec<u8> {
        let manifest = Manifest {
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
        };
        serde_json::to_vec(&manifest).unwrap()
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
        handle_incoming(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002, 6003])).await;
        assert!(warns(conflicts, "dbnums_overlap", "stkp"), "库号重叠应当记上");
        handle_incoming(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002])).await;
        assert!(!warns(conflicts, "dbnums_overlap", "stkp"), "对端改回不重叠的库号后警告应消退");
        handle_incoming(&context, &topic("stkb"), &wire("stkb", peer_host, &[6002])).await;
        assert!(warns(conflicts, "duplicate_location", "stkb"), "本站主题上来了别人的地址");
        handle_incoming(&context, &topic("stkb"), &wire("stkb", &our_host, &[6003])).await;
        assert!(!warns(conflicts, "duplicate_location", "stkb"), "本站回声应当把重名警告清掉");
        handle_incoming(&context, &topic("stkp"), &wire("stkp", peer_host, &[6003, 6002])).await;
        assert!(warns(conflicts, "dbnums_overlap", "stkp"));
        handle_incoming(&context, &topic("stkp"), &wire("stkp", &our_host, &[6003, 6002])).await;
        assert!(warns(conflicts, "dbnums_overlap", "stkp"), "真实对端的重叠不能被本站旧清单清掉");
        let peers = load_peers_at(relay_paths.sqlite.clone()).await;
        let stored = peers.iter().find(|peer| peer.location == "stkp").expect("对端清单还在");
        assert!(stored.manifest.contains(peer_host), "不能用本站旧清单覆盖真实对端");
        assert!(!warns(conflicts, "duplicate_location", "stkp"), "本站旧清单不能记成地址翻转");
        let stale = wire("stkold", &our_host, &[6003]);
        {
            RelayStore::new(&relay_paths.sqlite)
                .upsert_peer("stkold", &String::from_utf8(stale.clone()).unwrap(), "ok", None, Utc::now())
                .unwrap();
        }
        conflicts.record_duplicate_location("stkold", &our_host, peer_host, "peer_host_flip");
        conflicts.record_dbnums_overlap("stkold", &[6003]);
        handle_incoming(&context, &topic("stkold"), &stale).await;
        assert!(!warns(conflicts, "duplicate_location", "stkold"));
        assert!(!warns(conflicts, "dbnums_overlap", "stkold"));
        assert!(
            load_peers_at(relay_paths.sqlite.clone()).await.iter().all(|peer| peer.location != "stkold"),
            "本站自己的旧清单行应当删掉"
        );
        assert!(warns(conflicts, "dbnums_overlap", "stkp"), "清旧行时不能波及仍在重叠的对端");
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
            r"C:\Windows\evil.db",
            "C:/Windows/evil.db",
            r"\evil\db",
            "/etc/passwd",
            r"\\server\share\db",
            "sub/../escape",
            ".",
            "",
            "   ",
            "sub/file:stream",
        ] {
            m.owned[1].rel_path = bad.into();
            let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
            assert!(
                items.iter().all(|i| i.file_name != "scb6001_0001"),
                "rel_path={bad:?} 不应当生成落盘条目，实际得到: {items:?}"
            );
        }
        m.owned[1].rel_path = "sub/scb6001_0001".into();
        let items = plan_reconcile(&m, &own, &watermarks, &indexed, &roots, &local);
        let ok_item = items.iter().find(|i| i.file_name == "scb6001_0001").unwrap();
        let target = PathBuf::from(ok_item.target_path.as_deref().unwrap());
        assert!(target.starts_with(r"D:\project\SCB"), "{}", target.display());
    }
}
