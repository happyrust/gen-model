//! 对账清单（relay-hardening P1-1，2026-11-06）。
//!
//! 此前补课只靠 broker 的 retained 消息（单 topic 只留全网最后一条）和「下一次变更再广播」：
//! 站点离线期间多个库的变更只能收到最后一条，新站点首次全量靠人工拷工程，漏收没有任何自愈路径。
//! 现在每站把「我有哪些自有库、各到哪个 sesno、CBA 在哪、我手里各库的水位」以 retained 消息发到
//! `Sync/E3d/<group_id>/manifest/<location>`（QoS 2）：
//!
//! - **发布**（[`maybe_publish`]，由中继轮询每轮末尾调）：激活后首轮、每次广播成功后、收包推进了本站水位后的
//!   下一轮（[`note_held_changed`]），以及每 `relay_manifest_interval`（缺省 300 s）一次；
//!   `POST /api/remote-sync/relay/push` 用 [`request_push`] 提前唤醒。`owned` 只含自有库（`location_dbs`），发之前保证每个自有库都有当前 sesno 的版本化 CBA
//!   （没有就现压一份），源文件 hash 按 `mtime:size` 指纹缓存在 `relay_source_cache`；`held` 是本站全部水位。
//! - **接收**（[`handle_incoming`]）：验签 → 存 `relay_peers` → [`reconcile`]：对方自有库、本站水位落后
//!   （或根本没有这个文件）→ 入收件箱（去重 / 刷新由收件箱负责；`dead` 行会因新的 msg_id 重新排队）。
//!   本站没有这个文件时按清单里的 `project` + `rel_path` 推出落盘路径——**新站点首次全量**就是这么来的。
//! - **对端视图**（[`peers_view`]）：`GET /api/remote-sync/peers` 把每个对端的身份、最近清单时刻、对我每个
//!   自有库的滞后（我最近广播的 sesno − 对方水位）与冲突（`duplicate_location` / `dbnums_overlap`）算出来，
//!   不需要站点间 HTTP 互访。
//!
//! 线格式独立于 `SyncE3dFileMsg`；`sig` 规则同 [`super::signing`]。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::config::{self, RelayConfig};
use super::context::RelayContext;
use super::db_index::{self, DbIndexStore};
use super::file_sync::MqttFilePublisher;
use super::inbox::{self, InboxItem};
use super::ledger;
use super::paths::RelayPaths;
use super::signing::{self, SignatureVerdict};
use super::topics;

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
    pub fn topic(&self) -> String {
        topics::manifest_topic(&self.group_id, &self.location)
    }
}

fn host_key(value: &str) -> &str {
    value.trim().trim_end_matches('/')
}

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

/// `Sync/E3d/<group>/manifest/<location>`。对不上这个形状就当没有主题里的身份。
fn manifest_topic_parts(topic: &str) -> Option<(&str, &str)> {
    let rest = topic.strip_prefix("Sync/E3d/")?;
    let (group, location) = rest.split_once("/manifest/")?;
    if group.is_empty() || location.is_empty() || location.contains('/') {
        return None;
    }
    Some((group, location))
}

// ---------------------------------------------------------------------------
// 发布
// ---------------------------------------------------------------------------

static PUSH_REQUEST: OnceLock<Notify> = OnceLock::new();

fn push_notify() -> &'static Notify {
    PUSH_REQUEST.get_or_init(Notify::new)
}

/// `POST relay/push`：让中继轮询立刻醒来并重发清单。
pub fn request_push() {
    push_notify().notify_one();
}

/// 中继轮询在 sleep 时同时等它；被唤醒就视为「本轮要发清单」。
pub async fn wait_push_request() {
    push_notify().notified().await;
}

static HELD_CHANGED: AtomicBool = AtomicBool::new(false);

/// 收包推进了本站水位（清单的 `held` 变了）：下一轮就重发清单。对端的「对端」面板按 `held` 算本站滞后，
/// 只等周期发布的话，本站追上之后对端还要看着 `behind` / `never_received` 最多一个 `relay_manifest_interval`。
pub fn note_held_changed() {
    HELD_CHANGED.store(true, Ordering::Relaxed);
}

fn take_held_changed() -> bool {
    HELD_CHANGED.swap(false, Ordering::Relaxed)
}

/// 轮询侧的发布节拍。
#[derive(Debug, Default)]
pub struct PublishState {
    last_published: Option<Instant>,
    pub last_published_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

/// 给 `GET /status` 看的最近一次发布。轮询任务里的 `PublishState` 出不去，这里留一份副本。
#[derive(Clone, Debug, Default)]
pub struct PublishSnapshot {
    pub last_published_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

static PUBLISH_SNAPSHOT: std::sync::Mutex<Option<PublishSnapshot>> = std::sync::Mutex::new(None);

pub fn publish_snapshot() -> PublishSnapshot {
    PUBLISH_SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
        .unwrap_or_default()
}

fn store_publish_snapshot(state: &PublishState) {
    *PUBLISH_SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(PublishSnapshot {
        last_published_at: state.last_published_at,
        last_error: state.last_error.clone(),
        owned_count: state.owned_count,
    });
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
/// 自有库、工程根、档案地址都用这一次激活的配置，不再重读别的 toml。
pub async fn maybe_publish(
    publisher: &MqttFilePublisher,
    config: &RelayConfig,
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
    state: &mut PublishState,
    force: bool,
) {
    let held_changed = take_held_changed();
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
    store_publish_snapshot(state);
}

/// 组装本站清单：自有库逐个登记**已确认的版本**（= 本站水位，即轮询已判定并广播过 / 基线记下的 sesno），
/// 保证那一版有版本化 CBA、算（或取缓存）源文件 hash；水位整表带上。
///
/// 为什么登记水位而不是索引里的 latest sesno（relay-sim 2026-11-07 改）：索引在每轮开头刷新、清单在同一轮末尾
/// 发，而轮询对「sesno 前进了但指纹刚变」的文件要再等一轮去抖才广播——拿索引值发清单，就会在去抖期间把
/// 一个可能还在被 E3D 写的文件压成 CBA 推给对端，还绕开了台账（对端落了 sesno N，本站 outbound 却没有 N 的
/// 行）。清单只描述本站已经正式广播过的东西，增量走 `Sync/E3d` 消息、清单只做补课与对账，两条路径口径一致。
/// 文件已前进但还没广播（水位 < latest）时：缓存里有水位那一版的 hash / CBA 就照登记，没有（CBA 被清掉）就本轮
/// 跳过这一项——下一轮广播成功后清单会跟上。
pub async fn build(
    config: &RelayConfig,
    paths: &RelayPaths,
    roots: &[(String, PathBuf)],
) -> anyhow::Result<Manifest> {
    let own_dbs: BTreeSet<u32> = config.location_dbs.iter().copied().collect();
    let records = if paths.sqlite.is_file() {
        DbIndexStore::open(&paths.sqlite)?.all_db_files()
    } else {
        Vec::new()
    };
    let now_secs = Utc::now().timestamp().max(0) as u64;
    let archives_dir = paths.archives.clone();
    let temp_dir = paths.temp.clone();
    let watermarks = tokio::task::spawn_blocking(ledger::load_watermarks_blocking).await??;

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
        let cached = load_cache(record.dbnum).await;
        let (hash, cba_name) = match cached {
            // 缓存里就是已确认那一版（广播 / 上次基线时记的）且 CBA 还在：直接用，不管文件此后有没有前进——
            // 版本 N 的内容在它被广播那一刻就定了，清单描述的就是那份 CBA
            Some(c) if c.sesno == confirmed && archives_dir.join(&c.cba_name).exists() => (c.hash, c.cba_name),
            _ => {
                // 没有已确认版本的 CBA（基线之后还没广播过、或 CBA 被清掉）：只有文件**现在**确实就是已确认的版本才现压一份。
                // 判断用 e3d-io 读文件本身，不用 db_index 轮次开头扫到的 latest_sesno——同一轮里 E3D 可能已经提交了新会话
                //（relay-sim-regions R1 复现：把 N+1 的内容压成 N 的 CBA，对端落下来 sesno_mismatch: declared=N seen=N+1 hash=ok）
                let probe = path.clone();
                let actual = tokio::task::spawn_blocking(move || ledger::latest_sesno_of(&probe)).await.ok().flatten();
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
                // 压缩期间文件变了（E3D 正好 SAVEWORK）→ 这份 CBA 不可信，不登记也不缓存，下一轮再来
                let after = db_index::file_fingerprint(&path).unwrap_or_default();
                if after != fingerprint {
                    log::warn!(
                        "relay-manifest {}: 压缩期间文件被改写（指纹 {fingerprint} → {after}），本轮不登记这个库",
                        record.file_name
                    );
                    continue;
                }
                store_cache(record.dbnum, &record.file_name, confirmed, &fingerprint, &hash, &written).await;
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
            url: signing::tokenized_url(
                &config.archives_url(),
                &cba_name,
                config.shared_secret_opt(),
                now_secs,
            ),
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

#[derive(Debug, Clone)]
struct SourceCache {
    sesno: u32,
    hash: String,
    cba_name: String,
}

async fn load_cache(dbnum: u32) -> Option<SourceCache> {
    tokio::task::spawn_blocking(move || -> rusqlite::Result<Option<SourceCache>> {
        let conn = ledger::open_shared()?;
        conn.query_row(
            "SELECT sesno, hash, cba_name FROM relay_source_cache WHERE dbnum = ?1",
            params![dbnum],
            |row| {
                Ok(SourceCache {
                    sesno: row.get::<_, i64>(0)? as u32,
                    hash: row.get(1)?,
                    cba_name: row.get(2)?,
                })
            },
        )
        .optional()
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
}

/// 记「dbnum 的 sesno 这一版 = 这个 hash、这个 CBA」；广播成功（`file_sync::publish_source_files`）与清单现压都写它，
/// 清单组装按它登记已确认的版本。
pub(crate) async fn store_cache(dbnum: u32, file_name: &str, sesno: u32, fingerprint: &str, hash: &str, cba_name: &str) {
    let (file_name, fingerprint, hash, cba_name) =
        (file_name.to_string(), fingerprint.to_string(), hash.to_string(), cba_name.to_string());
    let result = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
        let conn = ledger::open_shared()?;
        conn.execute(
            "INSERT INTO relay_source_cache (dbnum, file_name, sesno, fingerprint, hash, cba_name, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(dbnum) DO UPDATE SET file_name = excluded.file_name, sesno = excluded.sesno,
               fingerprint = excluded.fingerprint, hash = excluded.hash, cba_name = excluded.cba_name,
               updated_at = excluded.updated_at",
            params![dbnum, file_name, sesno, fingerprint, hash, cba_name, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })
    .await;
    if let Ok(Err(error)) = result {
        log::debug!("relay-manifest 写 hash 缓存失败 dbnum={dbnum}: {error}");
    }
}

// ---------------------------------------------------------------------------
// 接收 + 对账
// ---------------------------------------------------------------------------

/// 收到一条清单：验签 → 组 / 回声 → 存 `relay_peers` → 对账入收件箱。
/// 组不对：`outcome = rejected`，`detail` 含 `group_mismatch`，不对账。
/// 本站 location 的回声丢掉；`file_server_host` 不是本站的则记 `duplicate_location`。
/// 本站自己的回声（地址对得上）则清掉重名警告。换走 location 之后，旧主题上留下的
/// retained 清单地址仍是本站，不当成对端，避免 `peer_host_flip` 把警告再粘回去。
pub async fn handle_incoming(context: &RelayContext, topic: &str, payload: &[u8]) {
    let manifest: Manifest = match serde_json::from_slice(payload) {
        Ok(parsed) => parsed,
        Err(error) => {
            log::warn!("relay-manifest {topic} 无法解析，已跳过（{} 字节）: {error}", payload.len());
            return;
        }
    };
    let (topic_group, topic_location) = manifest_topic_parts(topic).unwrap_or(("", ""));
    if !topic_location.is_empty() && !config::same_ident(topic_location, &manifest.location) {
        log::warn!(
            "relay-manifest 主题 {topic} 与清单 location={} 不一致，按清单内容记录",
            manifest.location
        );
    }
    let group_bad = (!topic_group.is_empty() && !config::same_ident(topic_group, &context.config.group_id))
        || !config::same_ident(&manifest.group_id, &context.config.group_id);
    if group_bad {
        log::warn!(
            "relay-manifest 忽略异组清单 group={} location={}（本站 group={}）",
            manifest.group_id,
            manifest.location,
            context.config.group_id
        );
        return;
    }
    let own_echo = config::same_ident(&manifest.location, &context.config.location);
    let our_host = context.config.archives_url();
    let self_host = same_host(&manifest.file_server_host, &our_host);
    let sig_rejected = match signing::verify_bytes(payload, context.config.shared_secret_opt()) {
        SignatureVerdict::Valid | SignatureVerdict::NotRequired => None,
        SignatureVerdict::Missing if !context.config.require_signature => None,
        SignatureVerdict::Missing => Some("rejected: 清单未签名而本站要求签名".to_string()),
        SignatureVerdict::Mismatch => Some("rejected: 清单签名校验不通过".to_string()),
    };
    // broker 按主题留最后一条 retained。本站改回不重名的 location 后，旧主题上仍是我们自己
    // 发出的清单；若再当成对端，会改写 relay_peers，并因地址翻转重新记 duplicate_location。
    if self_host && !own_echo && sig_rejected.is_none() {
        if forget_stored_self(&manifest.location, &our_host).await {
            super::conflicts::clear_dbnums_overlap(&manifest.location);
        }
        super::conflicts::clear_duplicate_location(&manifest.location);
        log::debug!("relay-manifest 忽略本站留在旧 location={} 上的清单", manifest.location);
        return;
    }
    if own_echo && hosts_differ(&manifest.file_server_host, &our_host) {
        super::conflicts::record_duplicate_location(
            &manifest.location,
            &our_host,
            &manifest.file_server_host,
            "manifest_on_own_topic",
        );
    } else if own_echo && self_host && sig_rejected.is_none() {
        super::conflicts::clear_duplicate_location(&manifest.location);
    }
    if own_echo {
        return;
    }
    let rejected = sig_rejected;
    if !own_echo {
        let overlap: Vec<u32> = manifest
            .location_dbs
            .iter()
            .copied()
            .filter(|db| context.config.location_dbs.contains(db))
            .collect();
        if overlap.is_empty() {
            super::conflicts::clear_dbnums_overlap(&manifest.location);
        } else {
            super::conflicts::record_dbnums_overlap(&manifest.location, &overlap);
        }
    }
    store_peer(&manifest, payload, rejected.as_deref()).await;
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

/// 删掉「这个 location 的清单地址就是本站」的那一行。真实对端（地址不同）留着。
async fn forget_stored_self(location: &str, our_host: &str) -> bool {
    let location = location.to_string();
    let our_host = our_host.to_string();
    tokio::task::spawn_blocking(move || -> rusqlite::Result<bool> {
        let conn = ledger::open_shared()?;
        let rows: Vec<(String, String)> = {
            let mut stmt = conn.prepare("SELECT location, manifest FROM relay_peers")?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let Some(stored) = rows.into_iter().find_map(|(stored, body)| {
            if !config::same_ident(&stored, &location) {
                return None;
            }
            let Ok(previous) = serde_json::from_str::<Manifest>(&body) else {
                return None;
            };
            same_host(&previous.file_server_host, &our_host).then_some(stored)
        }) else {
            return Ok(false);
        };
        conn.execute("DELETE FROM relay_peers WHERE location = ?1", params![stored])?;
        Ok(true)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false)
}

async fn store_peer(manifest: &Manifest, payload: &[u8], rejected: Option<&str>) {
    let location = manifest.location.clone();
    let text = String::from_utf8_lossy(payload).to_string();
    let outcome = if rejected.is_some() { "rejected" } else { "ok" };
    let detail = rejected.map(str::to_string);
    let incoming_host = manifest.file_server_host.clone();
    let result = tokio::task::spawn_blocking(move || -> rusqlite::Result<()> {
        let conn = ledger::open_shared()?;
        let existing: Vec<(String, String)> = {
            let mut stmt = conn.prepare("SELECT location, manifest FROM relay_peers")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut stored_location = location.clone();
        if let Some((stored, body)) = existing
            .into_iter()
            .find(|(stored, _)| config::same_ident(stored, &location))
        {
            stored_location = stored;
            if let Ok(previous) = serde_json::from_str::<Manifest>(&body)
                && hosts_differ(&previous.file_server_host, &incoming_host)
            {
                super::conflicts::record_duplicate_location(
                    &location,
                    &previous.file_server_host,
                    &incoming_host,
                    "peer_host_flip",
                );
            }
        }
        conn.execute(
            "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(location) DO UPDATE SET manifest = excluded.manifest, outcome = excluded.outcome,
               detail = excluded.detail, received_at = excluded.received_at",
            params![stored_location, text, outcome, detail, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    })
    .await;
    if let Ok(Err(error)) = result {
        log::warn!("relay-manifest 记对端清单失败: {error}");
    }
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
///
/// - 本站自有库（`own_dbs`）不收；
/// - 本站有水位且 `>=` 对方 sesno 的，再看 `local`（按 file_name）：文件**不在盘上** → 仍补（水位在、文件丢了：
///   被人删 / 盘换了）；水位**恰等于**对方 sesno 且本地 hash 与清单 hash 不同 → 仍补（同 sesno 内容被改坏 / 被旧
///   备份盖掉 / 源站同 sesno 改写）；其余（本地更新、或同版同 hash）不收。`local` 里没有该文件的记录时按旧规则只比水位；
/// - 文件在本站索引里 → 按索引路径落；不在 → 用 `project` / `rel_path` 在本站同名工程根下推出路径；
///   本站没这个工程 → 跳过。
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
                if entry.rel_path.is_empty() || entry.rel_path.contains("..") {
                    continue;
                }
                Some(root.join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR)).to_string_lossy().to_string())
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
    let watermarks: BTreeMap<u32, u32> = match tokio::task::spawn_blocking(ledger::load_watermarks_blocking).await {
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
        tokio::task::spawn_blocking(move || local_copies_blocking(&probes))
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
    inbox::enqueue(items)
        .await
        .iter()
        .filter(|o| matches!(o, inbox::EnqueueOutcome::Queued { .. } | inbox::EnqueueOutcome::Refreshed { .. }))
        .count()
}

/// 对方自有库里、本站副本已经对齐（水位够、文件在、无需修复）的，补上只读属性。
///
/// 收包落盘时会设只读，但各站从同一份工程起步时（部署包自带工程副本），第一次对账走的是「已经是这一份」的捷径、
/// 不落盘，副本就一直可写，直到源站下一次改这个库；旧版本建起来的站点也是这样。`local` 只含水位够的条目。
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
            log::info!(
                "relay-manifest 对账：{} 是 {} 的库、本站副本已对齐，设为只读",
                entry.file_name,
                manifest.location
            );
        }
    }
}

/// 盘上副本现状：存在性 + hash（`ledger::cached_copy_hash_blocking`，按指纹缓存）。算不出 hash 的只记存在性。
fn local_copies_blocking(probes: &[(String, PathBuf)]) -> BTreeMap<String, LocalCopy> {
    let mut map = BTreeMap::new();
    for (file_name, path) in probes {
        let copy = if path.is_file() {
            match ledger::cached_copy_hash_blocking(path, file_name) {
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
pub async fn pull_all(context: &RelayContext) -> (usize, usize) {
    let peers = load_peers().await;
    let mut queued = 0;
    let mut considered = 0;
    for peer in peers.into_iter().filter(|peer| peer.outcome == "ok") {
        let Ok(manifest) = serde_json::from_str::<Manifest>(&peer.manifest) else {
            continue;
        };
        if !config::same_ident(&manifest.group_id, &context.config.group_id) {
            continue;
        }
        if !config::same_ident(&manifest.group_id, &context.config.group_id) {
            continue;
        }
        considered += 1;
        queued += reconcile(context, &manifest).await;
    }
    (considered, queued)
}

#[derive(Debug, Clone)]
pub struct StoredPeer {
    pub location: String,
    pub manifest: String,
    pub outcome: String,
    pub detail: Option<String>,
    pub received_at: String,
}

pub async fn load_peers() -> Vec<StoredPeer> {
    tokio::task::spawn_blocking(|| -> rusqlite::Result<Vec<StoredPeer>> {
        let conn = ledger::open_shared()?;
        let mut stmt = conn.prepare("SELECT location, manifest, outcome, detail, received_at FROM relay_peers ORDER BY location")?;
        let rows = stmt.query_map([], |row| {
            Ok(StoredPeer {
                location: row.get(0)?,
                manifest: row.get(1)?,
                outcome: row.get(2)?,
                detail: row.get(3)?,
                received_at: row.get(4)?,
            })
        })?;
        rows.collect()
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

/// 退出协同时清空 `relay_peers` 与内存冲突簿；台账与收件箱历史记录不动。
pub async fn clear_peers() -> usize {
    super::conflicts::clear();
    if !super::paths::active().is_some_and(|p| p.sqlite.is_file()) {
        return 0;
    }
    tokio::task::spawn_blocking(|| -> rusqlite::Result<usize> {
        let conn = ledger::open_shared()?;
        conn.execute("DELETE FROM relay_peers", [])
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(0)
}

/// 切换协同组或重新激活时删掉 `relay_peers` 中不属于 `own_group` 的旧组记录；台账与收件箱不动。
pub async fn purge_foreign_group_peers(own_group: &str) -> usize {
    let own_group = own_group.trim().to_string();
    if own_group.is_empty() {
        return clear_peers().await;
    }
    if !super::paths::active().is_some_and(|p| p.sqlite.is_file()) {
        return 0;
    }
    tokio::task::spawn_blocking(move || -> rusqlite::Result<usize> {
        let conn = ledger::open_shared()?;
        let rows: Vec<(String, String)> = {
            let mut stmt = conn.prepare("SELECT location, manifest FROM relay_peers")?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut removed = 0usize;
        for (location, body) in rows {
            let matches_group = serde_json::from_str::<Manifest>(&body)
                .ok()
                .is_some_and(|m| config::same_ident(&m.group_id, &own_group));
            if !matches_group {
                removed += conn.execute(
                    "DELETE FROM relay_peers WHERE location = ?1",
                    params![location],
                )?;
                super::conflicts::clear_dbnums_overlap(&location);
                super::conflicts::clear_duplicate_location(&location);
            }
        }
        Ok(removed)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(0)
}

/// `GET /api/remote-sync/peers` 的响应体（纯函数部分 [`peers_view_from`]）。
pub async fn peers_view(own_group: &str, own_location: &str, own_dbs: &[u32]) -> Value {
    if own_group.trim().is_empty() {
        return peers_view_from(own_group, own_location, own_dbs, &BTreeMap::new(), &[], Utc::now());
    }
    let peers = load_peers().await;
    let last_broadcast: BTreeMap<u32, u32> = match tokio::task::spawn_blocking(ledger::load_watermarks_blocking).await {
        Ok(Ok(map)) => map.into_iter().map(|(dbnum, w)| (dbnum, w.sesno)).collect(),
        _ => BTreeMap::new(),
    };
    let mut view = peers_view_from(own_group, own_location, own_dbs, &last_broadcast, &peers, Utc::now());
    merge_conflict_warnings(&mut view, super::conflicts::as_warnings());
    view
}

/// 把冲突簿里的（同 location 两实例、MQTT 互踢）并进 `warnings[]`，按 kind + location 去重。
/// 单独成函数、不进 [`peers_view_from`]：后者是纯函数，单测不该受进程级登记簿影响。
pub fn merge_conflict_warnings(view: &mut Value, conflicts: Vec<Value>) {
    let Some(warnings) = view.get_mut("warnings").and_then(Value::as_array_mut) else { return };
    for conflict in conflicts {
        let dup = warnings.iter().any(|w| w["kind"] == conflict["kind"] && w["location"] == conflict["location"]);
        if !dup {
            warnings.push(conflict);
        }
    }
}

/// 把存着的对端清单算成监控台能直接显示的视图。`own_watermarks` 是本站水位（自有库上 = 最近广播到的 sesno）。
pub fn peers_view_from(
    own_group: &str,
    own_location: &str,
    own_dbs: &[u32],
    own_watermarks: &BTreeMap<u32, u32>,
    peers: &[StoredPeer],
    now: DateTime<Utc>,
) -> Value {
    let own_set: BTreeSet<u32> = own_dbs.iter().copied().collect();
    let mut items = Vec::new();
    let mut warnings: Vec<Value> = Vec::new();
    if own_group.trim().is_empty() {
        return json!({
            "success": true,
            "own": {"location": own_location, "location_dbs": own_dbs},
            "items": items,
            "total": 0,
            "warnings": warnings,
            "generated_at": now.to_rfc3339(),
            "mode": "standalone-real"
        });
    }
    for peer in peers {
        let received = DateTime::parse_from_rfc3339(&peer.received_at).ok().map(|t| t.with_timezone(&Utc));
        let age_secs = received.map(|t| (now - t).num_seconds().max(0));
        let manifest: Option<Manifest> = serde_json::from_str(&peer.manifest).ok();
        let Some(manifest) = manifest else {
            items.push(json!({
                "location": peer.location, "outcome": peer.outcome, "detail": peer.detail,
                "received_at": peer.received_at, "age_secs": age_secs, "parse_error": true
            }));
            continue;
        };
        // 异组旧记录不计入本组对端数、收敛、预检与冲突警告（#448）。
        if !config::same_ident(&manifest.group_id, own_group) {
            continue;
        }
        let held: BTreeMap<u32, u32> = manifest.held.iter().map(|h| (h.dbnum, h.sesno)).collect();
        // 我的每个自有库：对方落后几个会话（对方没水位 = 从没收过）
        let lag: Vec<Value> = own_dbs
            .iter()
            .map(|dbnum| {
                let mine = own_watermarks.get(dbnum).copied();
                let theirs = held.get(dbnum).copied();
                let lag = match (mine, theirs) {
                    (Some(m), Some(t)) => Some(m as i64 - t as i64),
                    _ => None,
                };
                json!({
                    "dbnum": dbnum, "mine": mine, "theirs": theirs, "lag": lag,
                    "status": match (mine, theirs) {
                        (Some(_), None) => "never_received",
                        (Some(m), Some(t)) if t < m => "behind",
                        (Some(m), Some(t)) if t > m => "ahead",
                        (Some(_), Some(_)) => "synced",
                        (None, _) => "no_local_watermark",
                    }
                })
            })
            .collect();
        let overlap: Vec<u32> = manifest.location_dbs.iter().copied().filter(|d| own_set.contains(d)).collect();
        if config::same_ident(&manifest.location, own_location) {
            warnings.push(json!({"kind": "duplicate_location", "location": manifest.location}));
        }
        if !overlap.is_empty() {
            warnings.push(json!({"kind": "dbnums_overlap", "location": manifest.location, "dbnums": overlap}));
        }
        let (outcome, detail) = (peer.outcome.clone(), peer.detail.clone());
        items.push(json!({
            "location": manifest.location,
            "group_id": manifest.group_id,
            "project_code": manifest.project_code,
            "location_dbs": manifest.location_dbs,
            "file_server_host": manifest.file_server_host,
            "relay_version": manifest.relay_version,
            "generated_at": manifest.generated_at,
            "received_at": peer.received_at,
            "age_secs": age_secs,
            "outcome": outcome,
            "detail": detail,
            "owned": manifest.owned.iter().map(|o| json!({"dbnum": o.dbnum, "file_name": o.file_name, "sesno": o.sesno})).collect::<Vec<_>>(),
            "held_count": manifest.held.len(),
            "lag": lag,
            "behind_count": lag.iter().filter(|l| l["status"] == "behind" || l["status"] == "never_received").count(),
        }));
    }
    json!({
        "success": true,
        "own": {"location": own_location, "location_dbs": own_dbs},
        "items": items,
        "total": items.len(),
        "warnings": warnings,
        "generated_at": now.to_rfc3339(),
        "mode": "standalone-real"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_change_forces_exactly_one_publish() {
        let mut state = PublishState::default();
        state.last_published = Some(Instant::now());
        assert!(!state.due(300, take_held_changed()), "刚发过、水位没变：不发");
        note_held_changed();
        note_held_changed();
        assert!(state.due(300, take_held_changed()), "收包推进了水位：下一轮就发");
        assert!(!take_held_changed(), "标记只消费一次");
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

        // rel_path 带 .. 的不落
        let mut evil = m.clone();
        evil.owned[1].rel_path = "../../etc/passwd".into();
        assert!(plan_reconcile(&evil, &own, &watermarks, &indexed, &roots, &local).iter().all(|i| i.file_name != "scb6001_0001"));
    }

    /// relay-sim S5：水位够了但副本不对（同 sesno 内容改坏 / 文件被删）也要补；同版同 hash、或本地更新的不碰。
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

        // 同 sesno、同 hash（大小写不敏感）→ 不补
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
        // 文件不在盘上 → 补，哪怕本地水位更高
        local.insert("scb6000_0001".to_string(), LocalCopy { present: false, hash: None });
        assert_eq!(pick(&local).len(), 1);
        let mut ahead = watermarks.clone();
        ahead.insert(6000, 40);
        assert_eq!(plan_reconcile(&m, &own, &ahead, &indexed, &roots, &local).iter().filter(|i| i.file_name == "scb6000_0001").count(), 1);
        // 本地更新（水位 40 > 33）且文件在 → 不回退，哪怕 hash 不同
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
        let view = peers_view_from("scb-main", "site-b", &[7000, 7001, 6001], &mine, &peers, now);
        let item = &view["items"][0];
        assert_eq!(item["age_secs"], 60);
        assert_eq!(item["lag"][0]["lag"], 4);
        assert_eq!(item["lag"][0]["status"], "behind");
        assert_eq!(item["lag"][1]["status"], "never_received");
        assert_eq!(item["behind_count"], 2);
        // 6001 同时在对方 location_dbs 里 → dbnums_overlap
        assert_eq!(view["warnings"][0]["kind"], "dbnums_overlap");
        assert_eq!(view["warnings"][0]["dbnums"], json!([6001]));

        let dup = peers_view_from("scb-main", "SITE-A", &[], &mine, &peers, now);
        assert_eq!(dup["warnings"][0]["kind"], "duplicate_location");
        assert_eq!(view["items"][0]["group_id"], "scb-main");
        assert_eq!(view["items"][0]["relay_version"], "0.1");
        assert_eq!(view["items"][0]["outcome"], "ok");

        let mut foreign = m.clone();
        foreign.group_id = "other-group".into();
        foreign.location = "site-c".into();
        foreign.location_dbs = vec![6001];
        let foreign_peers = vec![StoredPeer {
            location: "site-c".into(),
            manifest: serde_json::to_string(&foreign).unwrap(),
            outcome: "ok".into(),
            detail: None,
            received_at: "2026-11-05T00:00:00Z".into(),
        }];
        let filtered = peers_view_from("scb-main", "site-b", &[6001], &mine, &foreign_peers, now);
        assert_eq!(filtered["total"], 0, "异组旧对端不能计入总数：{filtered}");
        assert!(filtered["items"].as_array().unwrap().is_empty());
        assert!(filtered["warnings"].as_array().unwrap().is_empty(), "异组旧对端不能报库号重叠：{filtered}");

        let unconfigured = peers_view_from("", "site-b", &[6001], &mine, &peers, now);
        assert_eq!(unconfigured["total"], 0, "未配置协同组时不应返回旧对端");
        assert!(unconfigured["items"].as_array().unwrap().is_empty());

        let same_group_bad_sig = vec![StoredPeer {
            location: "site-a".into(),
            manifest: serde_json::to_string(&m).unwrap(),
            outcome: "rejected".into(),
            detail: Some("rejected: 清单签名校验不通过".into()),
            received_at: "2026-11-06T10:00:30Z".into(),
        }];
        let bad_sig_view = peers_view_from("scb-main", "site-b", &[], &mine, &same_group_bad_sig, now);
        assert_eq!(bad_sig_view["total"], 1);
        assert_eq!(bad_sig_view["items"][0]["outcome"], "rejected");
        assert!(
            bad_sig_view["items"][0]["detail"]
                .as_str()
                .unwrap_or("")
                .contains("签名"),
            "{}",
            bad_sig_view["items"][0]["detail"]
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

    fn warns(kind: &str, location: &str) -> bool {
        crate::relay::conflicts::as_warnings()
            .iter()
            .any(|warning| warning["kind"] == kind && warning["location"] == location)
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

    /// location / 自有库改回去之后，旧冲突必须消退；本站留在旧主题上的清单不能再记一次。
    #[tokio::test]
    async fn changed_location_does_not_keep_a_stale_duplicate_warning() {
        let _guard = crate::relay::paths::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let relay_paths = crate::relay::paths::RelayPaths::under(dir.path().join("relay"));
        relay_paths.ensure_dirs().unwrap();
        let previous = crate::relay::paths::active();
        crate::relay::paths::set_active(relay_paths.clone());
        crate::relay::ledger::ensure_schema_blocking().unwrap();

        let mut config = RelayConfig::for_test("stkgrp", "stkb");
        config.shared_secret.clear();
        config.require_signature = false;
        config.location_dbs = vec![6003];
        config.advertise_base = "http://10.8.8.8:9".into();
        let our_host = config.archives_url();
        let context = RelayContext {
            config: std::sync::Arc::new(config),
            paths: relay_paths.clone(),
            project_roots: Vec::new(),
            files: std::sync::Arc::new(crate::relay::db_index::LocalFileIndex::default()),
        };
        let peer_host = "http://10.9.9.9:9/api/v1/collab/archives";
        let topic = |location: &str| format!("Sync/E3d/stkgrp/manifest/{location}");

        handle_incoming(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002, 6003])).await;
        assert!(warns("dbnums_overlap", "stkp"), "库号重叠应当记上");
        handle_incoming(&context, &topic("stkp"), &wire("stkp", peer_host, &[6002])).await;
        assert!(!warns("dbnums_overlap", "stkp"), "对端改回不重叠的库号后警告应消退");

        handle_incoming(&context, &topic("stkb"), &wire("stkb", peer_host, &[6002])).await;
        assert!(warns("duplicate_location", "stkb"), "本站主题上来了别人的地址");
        handle_incoming(&context, &topic("stkb"), &wire("stkb", &our_host, &[6003])).await;
        assert!(!warns("duplicate_location", "stkb"), "本站回声应当把重名警告清掉");

        handle_incoming(&context, &topic("stkp"), &wire("stkp", peer_host, &[6003, 6002])).await;
        assert!(warns("dbnums_overlap", "stkp"));
        handle_incoming(&context, &topic("stkp"), &wire("stkp", &our_host, &[6003, 6002])).await;
        assert!(warns("dbnums_overlap", "stkp"), "真实对端的重叠不能被本站旧清单清掉");
        let peers = load_peers().await;
        let stored = peers.iter().find(|peer| peer.location == "stkp").expect("对端清单还在");
        assert!(stored.manifest.contains(peer_host), "不能用本站旧清单覆盖真实对端");
        assert!(!warns("duplicate_location", "stkp"), "本站旧清单不能记成地址翻转");

        let stale = wire("stkold", &our_host, &[6003]);
        {
            let conn = rusqlite::Connection::open(&relay_paths.sqlite).unwrap();
            conn.execute(
                "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, 'ok', NULL, 't')",
                rusqlite::params!["stkold", String::from_utf8(stale.clone()).unwrap()],
            )
            .unwrap();
        }
        crate::relay::conflicts::record_duplicate_location("stkold", &our_host, peer_host, "peer_host_flip");
        crate::relay::conflicts::record_dbnums_overlap("stkold", &[6003]);
        handle_incoming(&context, &topic("stkold"), &stale).await;
        assert!(!warns("duplicate_location", "stkold"));
        assert!(!warns("dbnums_overlap", "stkold"));
        assert!(
            load_peers().await.iter().all(|peer| peer.location != "stkold"),
            "本站自己的旧清单行应当删掉"
        );
        assert!(warns("dbnums_overlap", "stkp"), "清旧行时不能波及仍在重叠的对端");

        match previous {
            Some(paths) => crate::relay::paths::set_active(paths),
            None => crate::relay::paths::clear_active(),
        }
    }

    #[tokio::test]
    async fn handle_incoming_and_purge_ignore_foreign_group_but_keep_same_group_bad_sig() {
        let _guard = crate::relay::paths::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let relay_paths = crate::relay::paths::RelayPaths::under(dir.path().join("relay"));
        relay_paths.ensure_dirs().unwrap();
        let previous = crate::relay::paths::active();
        crate::relay::paths::set_active(relay_paths.clone());
        crate::relay::ledger::ensure_schema_blocking().unwrap();
        crate::relay::conflicts::clear();

        let mut config = RelayConfig::for_test("ams-1516", "site-c");
        config.shared_secret = "new-group-secret-0123456789abcdef".into();
        config.require_signature = true;
        config.location_dbs = vec![1112];
        config.advertise_base = "http://10.8.8.12:9".into();
        let context = RelayContext {
            config: std::sync::Arc::new(config),
            paths: relay_paths.clone(),
            project_roots: Vec::new(),
            files: std::sync::Arc::new(crate::relay::db_index::LocalFileIndex::default()),
        };

        // 1. 收到旧组 1516 且库号重叠的清单：不得写入 relay_peers，也不得记 dbnums_overlap。
        let foreign_manifest = Manifest {
            version: MANIFEST_VERSION,
            group_id: "1516".into(),
            location: "site-a".into(),
            project_code: "SCB".into(),
            location_dbs: vec![1112],
            file_server_host: "http://10.8.8.10:9/api/v1/collab/archives".into(),
            relay_version: "0.1".into(),
            generated_at: "2026-11-29T12:54:30Z".into(),
            owned: Vec::new(),
            held: Vec::new(),
            sig: String::new(),
        };
        let foreign_bytes = serde_json::to_vec(&foreign_manifest).unwrap();
        handle_incoming(&context, "Sync/E3d/1516/manifest/site-a", &foreign_bytes).await;
        assert!(load_peers().await.is_empty(), "异组清单不得写入 relay_peers");
        assert!(!warns("dbnums_overlap", "site-a"), "异组清单不得写入库号重叠冲突");

        // 2. 收到同组 ams-1516 但共享密钥不一致的清单：必须落库为 rejected 以便 peers.signature 报 fail。
        let mut same_bad_sig = foreign_manifest.clone();
        same_bad_sig.group_id = "ams-1516".into();
        same_bad_sig.location = "site-b".into();
        same_bad_sig.location_dbs = vec![];
        same_bad_sig.sig = "deadbeef".into();
        let bad_sig_bytes = serde_json::to_vec(&same_bad_sig).unwrap();
        handle_incoming(&context, "Sync/E3d/ams-1516/manifest/site-b", &bad_sig_bytes).await;
        let peers = load_peers().await;
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].location, "site-b");
        assert_eq!(peers[0].outcome, "rejected");

        // 3. 模拟库里原本残留了旧组行：purge_foreign_group_peers 只清旧组，保留当前组；clear_peers 全部清空。
        {
            let conn = rusqlite::Connection::open(&relay_paths.sqlite).unwrap();
            conn.execute(
                "INSERT INTO relay_peers (location, manifest, outcome, detail, received_at) VALUES (?1, ?2, 'ok', NULL, '2026-11-29T12:54:30Z')",
                rusqlite::params!["site-a", String::from_utf8(foreign_bytes).unwrap()],
            )
            .unwrap();
        }
        assert_eq!(load_peers().await.len(), 2);
        let removed = purge_foreign_group_peers("ams-1516").await;
        assert_eq!(removed, 1);
        let after_purge = load_peers().await;
        assert_eq!(after_purge.len(), 1);
        assert_eq!(after_purge[0].location, "site-b");

        assert_eq!(clear_peers().await, 1);
        assert!(load_peers().await.is_empty());

        crate::relay::conflicts::clear();
        match previous {
            Some(paths) => crate::relay::paths::set_active(paths),
            None => crate::relay::paths::clear_active(),
        }
    }
}
