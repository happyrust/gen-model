//! 异地协同中继数据面与实例控制内核（Spec 046 / ADR-105）。
//! 路径、时钟、工程根均由调用方注入 [`Relay::new`]；外部 crate 仅通过 [`Relay`] 与值类型交互。

pub mod cba;
pub mod landing;

mod activity;
mod clock;
mod config;
mod conflicts;
mod db_index;
mod events;
pub use events::{Event, EventPage, EventQuery};
mod health;
mod management;
pub use management::{ManagementGuard, ManagementRequest};
mod inbound;
mod outbound;
mod protocol;
mod resume;
mod runtime;
mod store;
mod text;
mod transport;
mod verify;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, MutexGuard};
use tokio::task::JoinHandle;

use activity::ActivityTracker;
pub use activity::{ActivityDiff, InFlightActivity, LandedEntry, PublishedEntry, Stage, dbnum_from_file_name};
pub use clock::{Clock, ManualClock, SystemClock};
pub use config::{FieldError, Intent, LoadedConfig, RelayConfig, RelayPaths, detail_json, relay_dir_beside};
use config::{MqttIdentity, load_config};
use conflicts::ConflictRegistry;
pub use conflicts::ConflictWarning;
use db_index::ProbeCacheHandle;
use health::{ConnCellHandle, SubHandle, WatchHandle};
pub use health::{ConnSnapshot, ConnState, SubSnapshot, WatchSnapshot};
pub use inbound::{
    CorruptedPeerItem, InboxCounts, InboxRow, InboxState, LagEntry, OwnSummary, PeerItem,
    PeerLagStatus, PeerManifestItem, PeerOwnedSummary, PeersSnapshot,
};
use outbound::ManifestCoordinator;
pub use outbound::PublishSnapshot;
pub use protocol::{download_token, verify_download};
use resume::ResumeTracker;
pub use resume::{ResumeSnapshot, ResumeState};
use runtime::{RelayContext, SharedContext};
use store::RelayStore;
pub use transport::{
    ArchiveTransfer, BrokerProbeResult, HttpCbaTransfer, InMemoryBroker, LocalDirTransfer, MqttBus,
    RumqttcBus,
};

pub const DOCTOR_IDS: &[&str] = &[
    "config.file",
    "config.project_code",
    "config.location",
    "config.location_dbs",
    "project.roots",
    "project.index",
    "project.own_writable",
    "broker.connect",
    "broker.acl",
    "advertise.self",
    "advertise.loopback",
    "security.signature",
    "relay.active",
    "mqtt.publisher",
    "mqtt.subscriber",
    "inbox.dead",
    "peers.conflicts",
    "peers.signature",
    "peers.stale",
];

#[derive(Clone)]
pub struct RelayInit {
    pub paths: RelayPaths,
    pub backend_project_code: String,
    pub project_roots: Arc<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>,
    pub clock: Arc<dyn Clock>,
    pub mqtt_bus: Arc<dyn MqttBus>,
    pub archive_transfer: Arc<dyn ArchiveTransfer>,
    pub poll_interval: Duration,
    pub detect_interval_override: Option<Duration>,
    pub resume_retry_interval: Duration,
}

impl RelayInit {
    pub fn with_system_clock(
        paths: RelayPaths,
        backend_project_code: impl Into<String>,
        project_roots: Arc<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>,
    ) -> Self {
        Self::with_adapters(
            paths,
            backend_project_code,
            project_roots,
            Arc::new(SystemClock),
            Arc::new(RumqttcBus),
            Arc::new(HttpCbaTransfer),
        )
    }

    pub fn with_adapters(
        paths: RelayPaths,
        backend_project_code: impl Into<String>,
        project_roots: Arc<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>,
        clock: Arc<dyn Clock>,
        mqtt_bus: Arc<dyn MqttBus>,
        archive_transfer: Arc<dyn ArchiveTransfer>,
    ) -> Self {
        Self {
            paths,
            backend_project_code: backend_project_code.into(),
            project_roots,
            clock,
            mqtt_bus,
            archive_transfer,
            poll_interval: inbound::POLL_INTERVAL,
            detect_interval_override: None,
            resume_retry_interval: resume::RETRY_INTERVAL,
        }
    }
}

/// 异地协同中继实例，持有运行期与持久化状态（无进程级全局状态）。
#[derive(Clone)]
pub struct Relay {
    core: Arc<RelayCore>,
}

struct RelayCore {
    paths: RelayPaths,
    backend_project_code: String,
    project_roots: Arc<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>,
    clock: Arc<dyn Clock>,
    mqtt_bus: Arc<dyn MqttBus>,
    archive_transfer: Arc<dyn ArchiveTransfer>,
    poll_interval: Duration,
    detect_interval_override: Option<Duration>,
    resume_retry_interval: Duration,
    store: RelayStore,
    conflicts: ConflictRegistry,
    activity: ActivityTracker,
    manifest: ManifestCoordinator,
    probe_cache: ProbeCacheHandle,
    resume: Arc<ResumeTracker>,
    lifecycle_lock: Mutex<()>,
    management_lease: Mutex<Option<(String, Instant)>>,
    runtime: Mutex<Option<RelayRuntime>>,
}

struct RelayRuntime {
    identity: MqttIdentity,
    config: Arc<RelayConfig>,
    activated_at: DateTime<Utc>,
    shared: SharedContext,
    watch_handle: JoinHandle<()>,
    subscribe_handle: JoinHandle<()>,
    inbox_handle: JoinHandle<()>,
    worker_stop_tx: tokio::sync::watch::Sender<bool>,
    sub_stop_tx: tokio::sync::watch::Sender<bool>,
    publisher_health: ConnCellHandle,
    subscriber_health: ConnCellHandle,
    watch_health: WatchHandle,
    sub_health: SubHandle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayError {
    PreconditionRequired,
    StaleManagement,
    InvalidConfig(FieldError),
    InvalidBody(String),
    SecretRequired,
    InvalidParam { param: &'static str, message: String },
    NotConfigured,
    ProjectMismatch { expected: String },
    NotActive,
    StartFailed(String),
    InboxNotFound,
    TokenInvalid,
    Internal(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BrokerConfigView {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password_set: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayConfigView {
    pub group_id: String,
    pub project_code: String,
    pub location: String,
    pub location_dbs: Vec<u32>,
    pub broker: BrokerConfigView,
    pub shared_secret_set: bool,
    pub advertise_base: String,
    pub archives_url: String,
    pub manifest_interval_secs: u64,
    pub detect_interval_secs: u64,
    pub require_signature: bool,
    pub readonly_copies: bool,
    pub backup_keep: usize,
    pub inbox_max_attempts: u32,
    pub updated_at: Option<String>,
    pub generation: Option<uuid::Uuid>,
}

impl From<&RelayConfig> for RelayConfigView {
    fn from(config: &RelayConfig) -> Self {
        Self {
            group_id: config.group_id.clone(),
            project_code: config.project_code.clone(),
            location: config.location.clone(),
            location_dbs: config.location_dbs.clone(),
            broker: BrokerConfigView {
                host: config.broker_host.clone(),
                port: config.broker_port,
                username: config.broker_username.clone(),
                password_set: !config.broker_password.is_empty(),
            },
            shared_secret_set: config.shared_secret_opt().is_some(),
            advertise_base: config.advertise_base.clone(),
            archives_url: config.archives_url(),
            manifest_interval_secs: config.manifest_interval_secs,
            detect_interval_secs: config.detect_interval_secs,
            require_signature: config.require_signature,
            readonly_copies: config.readonly_copies,
            backup_keep: config.backup_keep,
            inbox_max_attempts: config.inbox_max_attempts,
            updated_at: config.updated_at.clone(),
            generation: config.generation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GetConfigSnapshot {
    pub configured: bool,
    pub config_path: String,
    pub backend_project_code: String,
    pub config: Option<RelayConfigView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutConfigInput {
    pub group_id: String,
    pub project_code: String,
    pub location: String,
    #[serde(default)]
    pub location_dbs: Vec<u32>,
    pub broker: BrokerInput,
    #[serde(default)]
    pub shared_secret: Option<String>,
    pub advertise_base: String,
    #[serde(default)]
    pub manifest_interval_secs: Option<u64>,
    #[serde(default)]
    pub detect_interval_secs: Option<u64>,
    #[serde(default)]
    pub require_signature: Option<bool>,
    #[serde(default)]
    pub readonly_copies: Option<bool>,
    #[serde(default)]
    pub backup_keep: Option<u32>,
    #[serde(default)]
    pub inbox_max_attempts: Option<u32>,
    #[serde(default)]
    pub check_only: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrokerInput {
    pub host: String,
    #[serde(default)]
    pub port: Option<u16>,
    pub username: String,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PutConfigOutcome {
    pub saved: bool,
    pub active: bool,
    pub pending_activation: bool,
    pub config: RelayConfigView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeleteConfigOutcome {
    pub removed: bool,
    pub was_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActivateOutcome {
    pub active: bool,
    pub activated_at: String,
    pub reused_subscriber: bool,
    pub status: StatusSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StopOutcome {
    pub active: bool,
    pub stopped_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WatchStatusView {
    pub running: bool,
    pub last_round_at: Option<String>,
    pub interval_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubscriptionStatusView {
    pub running: bool,
    pub last_message_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManifestStatusView {
    pub last_published_at: Option<String>,
    pub last_error: Option<String>,
    pub owned_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnStatusView {
    pub state: ConnState,
    pub state_changed_at: Option<String>,
    pub last_error: Option<String>,
    pub last_error_at: Option<String>,
}

impl ConnStatusView {
    fn from_snapshot(snapshot: &ConnSnapshot) -> Self {
        let disconnected = snapshot.state == ConnState::Disconnected;
        Self {
            state: snapshot.state,
            state_changed_at: snapshot.state_changed_at.map(|at| at.to_rfc3339()),
            last_error: if disconnected { snapshot.last_error.clone() } else { None },
            last_error_at: if disconnected {
                snapshot.last_error_at.map(|at| at.to_rfc3339())
            } else {
                None
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResumeStatusView {
    pub state: ResumeState,
    pub attempts: u32,
    pub reason: Option<String>,
    pub last_error: Option<String>,
    pub updated_at: Option<String>,
}

impl From<ResumeSnapshot> for ResumeStatusView {
    fn from(snap: ResumeSnapshot) -> Self {
        Self {
            state: snap.state,
            attempts: snap.attempts,
            reason: snap.reason,
            last_error: snap.last_error,
            updated_at: snap.updated_at.map(|at| at.to_rfc3339()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusSnapshot {
    pub config_generation: Option<uuid::Uuid>,
    pub running_generation: Option<uuid::Uuid>,
    pub pending_activation: bool,
    pub configured: bool,
    pub active: bool,
    pub intent: &'static str,
    pub intent_changed_at: Option<String>,
    pub group_id: Option<String>,
    pub location: Option<String>,
    pub project_code: Option<String>,
    pub location_dbs: Option<Vec<u32>>,
    pub activated_at: Option<String>,
    pub publisher: Option<ConnStatusView>,
    pub subscriber: Option<ConnStatusView>,
    pub watch: Option<WatchStatusView>,
    pub subscription: Option<SubscriptionStatusView>,
    pub manifest: Option<ManifestStatusView>,
    pub inbox: InboxCounts,
    pub resume: ResumeStatusView,
    pub conflicts: Vec<ConflictWarning>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct BrokerProbeInput {
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorCheck {
    pub id: &'static str,
    pub status: &'static str,
    pub message: String,
    pub fix: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorSummary {
    pub ok: u64,
    pub warn: u64,
    pub fail: u64,
    pub skip: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
    pub summary: DoctorSummary,
    pub latency_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InboxListSnapshot {
    pub items: Vec<InboxRow>,
    pub counts: InboxCounts,
    pub limit: u32,
}

#[derive(Debug, Clone)]
pub struct ActivitySnapshot {
    pub generated_at: String,
    pub location: Option<String>,
    pub queued: u64,
    pub in_flight: Option<InFlightActivity>,
    pub published: Vec<PublishedEntry>,
    pub landed: Vec<LandedEntry>,
}

struct RuntimeSnapshot {
    active: bool,
    config: Option<Arc<RelayConfig>>,
    activated_at: Option<DateTime<Utc>>,
    publisher: Option<ConnSnapshot>,
    subscriber: Option<ConnSnapshot>,
    watch: Option<WatchSnapshot>,
    subscription: Option<SubSnapshot>,
}

impl Relay {
    pub fn new(init: RelayInit) -> Self {
        let store = RelayStore::new(&init.paths.sqlite);
        let conflicts = ConflictRegistry::new(Arc::clone(&init.clock));
        let activity = ActivityTracker::new(Arc::clone(&init.clock));
        let resume = Arc::new(ResumeTracker::new(Arc::clone(&init.clock)));
        Self {
            core: Arc::new(RelayCore {
                paths: init.paths,
                backend_project_code: init.backend_project_code,
                project_roots: init.project_roots,
                clock: init.clock,
                mqtt_bus: init.mqtt_bus,
                archive_transfer: init.archive_transfer,
                poll_interval: init.poll_interval,
                detect_interval_override: init.detect_interval_override,
                resume_retry_interval: init.resume_retry_interval,
                store,
                conflicts,
                activity,
                manifest: ManifestCoordinator::default(),
                probe_cache: ProbeCacheHandle::default(),
                resume,
                lifecycle_lock: Mutex::new(()),
                management_lease: Mutex::new(None),
                runtime: Mutex::new(None),
            }),
        }
    }

    pub fn paths(&self) -> &RelayPaths { &self.core.paths }

    pub fn backend_project_code(&self) -> &str { &self.core.backend_project_code }

    pub fn clock(&self) -> &Arc<dyn Clock> { &self.core.clock }

    pub(crate) async fn lock_lifecycle(&self) -> MutexGuard<'_, ()> {
        self.core.lifecycle_lock.lock().await
    }

    #[cfg(test)]
    pub(crate) fn resume_snapshot(&self) -> ResumeSnapshot { self.core.resume.snapshot() }

    #[cfg(test)]
    pub(crate) async fn run_resume_once_for_test(&self) {
        resume::run(Arc::clone(&self.core.resume), self.clone(), self.core.resume_retry_interval).await;
    }

    pub fn spawn_resume(&self) -> JoinHandle<()> {
        let tracker = Arc::clone(&self.core.resume);
        let relay = self.clone();
        let interval = self.core.resume_retry_interval;
        tokio::spawn(resume::run(tracker, relay, interval))
    }

    pub async fn is_active(&self) -> bool { self.core.runtime.lock().await.is_some() }

    pub async fn get_config(&self) -> GetConfigSnapshot {
        let (configured, config, parse_error) = match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => (true, Some(RelayConfigView::from(&config)), None),
            LoadedConfig::Missing => (false, None, None),
            LoadedConfig::Invalid(error) => (false, None, Some(error)),
        };
        GetConfigSnapshot {
            configured,
            config_path: self.core.paths.config.display().to_string(),
            backend_project_code: self.core.backend_project_code.clone(),
            config,
            parse_error,
        }
    }

    pub async fn put_config(&self, input: PutConfigInput) -> Result<PutConfigOutcome, RelayError> {
        let _guard = self.lock_lifecycle().await;
        self.save_checked(input).await
    }

    async fn save_checked(&self, input: PutConfigInput) -> Result<PutConfigOutcome, RelayError> {
        let previous = match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => Some(config),
            LoadedConfig::Missing | LoadedConfig::Invalid(_) => None,
        };
        let password = take_secret(
            input.broker.password,
            previous.as_ref().map(|c| c.broker_password.as_str()),
        )?;
        let shared_secret = take_secret(
            input.shared_secret,
            previous.as_ref().map(|c| c.shared_secret.as_str()),
        )?;
        let member = previous.as_ref().filter(|c| {
            c.group_id == input.group_id
                && c.project_code == input.project_code
                && c.location.eq_ignore_ascii_case(&input.location)
        });
        let mut candidate = RelayConfig {
            schema: 1,
            group_id: input.group_id,
            project_code: input.project_code,
            location: input.location,
            location_dbs: input.location_dbs,
            broker_host: input.broker.host,
            broker_port: input.broker.port.unwrap_or(1883),
            broker_username: input.broker.username,
            broker_password: password,
            shared_secret,
            advertise_base: input.advertise_base,
            manifest_interval_secs: input.manifest_interval_secs.or_else(|| member.map(|c| c.manifest_interval_secs)).unwrap_or(300),
            detect_interval_secs: input.detect_interval_secs.or_else(|| member.map(|c| c.detect_interval_secs)).unwrap_or(30),
            require_signature: input.require_signature.or_else(|| member.map(|c| c.require_signature)).unwrap_or(true),
            readonly_copies: input.readonly_copies.or_else(|| member.map(|c| c.readonly_copies)).unwrap_or(true),
            backup_keep: input.backup_keep.map(|n| n as usize).or_else(|| member.map(|c| c.backup_keep)).unwrap_or(2),
            inbox_max_attempts: input.inbox_max_attempts.or_else(|| member.map(|c| c.inbox_max_attempts)).unwrap_or(12),
            generation: previous.as_ref().and_then(|c| c.generation),
            updated_at: previous.as_ref().and_then(|c| c.updated_at.clone()),
        };
        if let Some(error) = config::validate(&candidate).into_iter().next() {
            return Err(RelayError::InvalidConfig(error));
        }
        if !candidate.project_matches(&self.core.backend_project_code) {
            return Err(RelayError::ProjectMismatch {
                expected: self.core.backend_project_code.clone(),
            });
        }
        let saved = !input.check_only;
        if saved {
            candidate.generation = Some(uuid::Uuid::new_v4());
            candidate.updated_at = Some(self.core.clock.now_utc().to_rfc3339());
            config::write_relay_toml(&self.core.paths, &candidate).map_err(|(is_invalid, msg)| {
                if is_invalid {
                    RelayError::InvalidConfig(FieldError {
                        field: "relay.toml".into(),
                        reason: msg,
                    })
                } else {
                    RelayError::Internal(msg)
                }
            })?;
            log::info!("collab: 已写入成员配置 group={} location={}", candidate.group_id, candidate.location);
        }
        let running_config = {
            let guard = self.core.runtime.lock().await;
            guard.as_ref().map(|r| Arc::clone(&r.config))
        };
        let active = running_config.is_some();
        let compared = if saved {
            &candidate
        } else {
            previous.as_ref().unwrap_or(&candidate)
        };
        let pending_activation = running_config
            .as_ref()
            .is_some_and(|running| (saved || previous.is_some()) && running.as_ref() != compared);
        Ok(PutConfigOutcome {
            saved,
            active,
            pending_activation,
            config: RelayConfigView::from(&candidate),
        })
    }

    pub async fn delete_config(&self) -> Result<DeleteConfigOutcome, RelayError> {
        let _guard = self.lock_lifecycle().await;
        self.delete_checked().await
    }

    async fn delete_checked(&self) -> Result<DeleteConfigOutcome, RelayError> {
        if !self.core.paths.config.is_file() {
            return Err(RelayError::NotConfigured);
        }
        let was_active = self.is_active().await;
        self.stop_inner().await;
        // 退组即使在台账不可用时也必须生效。先持久化撤销标记，下一次
        // 激活须先隔离旧成员收件，再恢复新成员。此处不创建或修复台账。
        config::atomic_write(&self.core.paths.root.join("membership.revoked"), b"revoked")
            .map_err(|e| RelayError::Internal(format!("无法登记退组: {e}")))?;
        if self.core.paths.sqlite.is_file() {
            if let Err(err) = self.core.store.retire_member() {
                log::warn!("退组后保留原台账，重新激活前必须完成隔离: {err}");
            }
        }
        remove_file_if_present(&self.core.paths.config, "relay.toml")?;
        remove_file_if_present(&self.core.paths.state, "state.json")?;
        log::info!("collab: 已退出协同 was_active={was_active}");
        Ok(DeleteConfigOutcome { removed: true, was_active })
    }

    pub async fn activate(&self) -> Result<ActivateOutcome, RelayError> {
        let _guard = self.lock_lifecycle().await;
        self.activate_checked().await
    }

    async fn activate_checked(&self) -> Result<ActivateOutcome, RelayError> {
        let config = match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => config,
            LoadedConfig::Missing => return Err(RelayError::NotConfigured),
            LoadedConfig::Invalid(error) => return Err(RelayError::StartFailed(error)),
        };
        if !config.project_matches(&self.core.backend_project_code) {
            return Err(RelayError::ProjectMismatch {
                expected: self.core.backend_project_code.clone(),
            });
        }
        let roots = (self.core.project_roots)();
        if roots.is_empty() {
            return Err(RelayError::StartFailed("工程根不可用".into()));
        }
        let (activated_at, reused_subscriber) = self
            .start_with_roots(Arc::new(config), roots)
            .await
            .map_err(|error| RelayError::StartFailed(format!("{error:#}")))?;
        if let Err(error) = config::store_state_at(&self.core.paths.state, Intent::Active, self.core.clock.now_utc()) {
            self.stop_inner().await;
            return Err(RelayError::StartFailed(format!("写 state.json 失败：{error}")));
        }
        let status = self.status().await;
        Ok(ActivateOutcome {
            active: true,
            activated_at: activated_at.to_rfc3339(),
            reused_subscriber,
            status,
        })
    }

    pub(crate) async fn start_with_config(&self, config: Arc<RelayConfig>) -> anyhow::Result<()> {
        let roots = (self.core.project_roots)();
        self.start_with_roots(config, roots).await.map(|_| ())
    }

    async fn start_with_roots(
        &self,
        config: Arc<RelayConfig>,
        project_roots: Vec<(String, PathBuf)>,
    ) -> anyhow::Result<(DateTime<Utc>, bool)> {
        if project_roots.is_empty() {
            anyhow::bail!("工程根不可用");
        }
        self.core.paths.ensure_dirs()?;

        let scan = db_index::rebuild_file_index(
            &self.core.paths,
            &self.core.probe_cache,
            &project_roots,
            false,
            &[],
        )
        .await?;
        let index_paths = self.core.paths.clone();
        let files = Arc::new(
            tokio::task::spawn_blocking(move || db_index::load_file_index(&index_paths)).await??,
        );
        log::info!(
            "relay: 文件索引就绪，{} 个 db 文件（本次新扫 {}、读不了 {}）；group={} location={} dbs={:?} 签名={}",
            files.len(),
            scan.scanned,
            scan.errors.len(),
            config.group_id,
            config.location,
            config.location_dbs,
            if config.shared_secret_opt().is_some() { "开" } else { "关" }
        );
        let mut guard = self.core.runtime.lock().await;
        let previous = guard.take();
        let mut subscriber = None;
        if let Some(old) = previous {
            let _ = old.worker_stop_tx.send(true);
            tokio::join!(shutdown_task(old.watch_handle), drain_worker(old.inbox_handle));
            if !old.subscribe_handle.is_finished()
                && old.identity == MqttIdentity::from_config(&config)
                && old.config.shared_secret_opt() == config.shared_secret_opt()
            {
                subscriber = Some((
                    old.shared,
                    old.subscribe_handle,
                    old.sub_stop_tx,
                    old.subscriber_health,
                    old.sub_health,
                ));
            } else {
                let _ = old.sub_stop_tx.send(true);
                shutdown_task(old.subscribe_handle).await;
            }
        }
        let activation = uuid::Uuid::new_v4().to_string();
        let revoked = self.core.paths.root.join("membership.revoked");
        let bind = || -> anyhow::Result<()> {
            if revoked.try_exists()? {
                self.core.store.retire_member()?;
                std::fs::remove_file(&revoked)?;
            }
            self.core.store.bind_member(&config, &activation)?;
            Ok(())
        };
        if let Err(err) = bind() {
            if let Some((_, h, stop, _, _)) = subscriber {
                let _ = stop.send(true);
                shutdown_task(h).await;
            }
            return Err(err);
        }
        inbound::housekeeping_at(self.core.paths.sqlite.clone(), self.core.clock.now_utc()).await;

        let context = Arc::new(RelayContext {
            activation,
            config: Arc::clone(&config),
            paths: self.core.paths.clone(),
            project_roots: project_roots.clone(),
            files: Arc::clone(&files),
            store: self.core.store.clone(),
            conflicts: self.core.conflicts.clone(),
            activity: self.core.activity.clone(),
            manifest: self.core.manifest.clone(),
            clock: Arc::clone(&self.core.clock),
            transfer: Arc::clone(&self.core.archive_transfer),
        });
        let identity = context.identity();
        let activated_at = self.core.clock.now_utc();

        let (shared, subscribe_handle, sub_stop_tx, subscriber_health, sub_health, reused_subscriber) =
            if let Some((shared, h, tx, ch, sh)) = subscriber {
                shared.replace(Arc::clone(&context));
                (shared, h, tx, ch, sh, true)
            } else {
                let (shared, h, tx, ch, sh) = spawn_subscriber(
                    Arc::clone(&self.core.mqtt_bus),
                    Arc::clone(&context),
                    activated_at,
                    &self.core.conflicts,
                    Arc::clone(&self.core.clock),
                );
                (shared, h, tx, ch, sh, false)
            };
        self.core.conflicts.clear();
        let publisher_health =
            ConnCellHandle::new_not_running_labeled("publisher", &config.location, self.core.conflicts.clone());
        publisher_health.reset_for_activation(activated_at);
        let publisher_reporter = publisher_health.reporter(Arc::clone(&self.core.clock));
        let watch_health = WatchHandle::new();
        let watch_reporter = watch_health.reporter(Arc::clone(&self.core.clock));

        let (worker_stop_tx, worker_stop_rx) = tokio::sync::watch::channel(false);
        let watch_config = Arc::clone(&config);
        let watch_paths = self.core.paths.clone();
        let watch_roots = project_roots;
        let watch_files = Arc::clone(&files);
        let watch_manifest = self.core.manifest.clone();
        let watch_probe_cache = self.core.probe_cache.clone();
        let watch_clock = Arc::clone(&self.core.clock);
        let watch_bus = Arc::clone(&self.core.mqtt_bus);
        let detect_override = self.core.detect_interval_override;
        let watch_stop_rx = worker_stop_rx.clone();
        let watch_handle = tokio::spawn(async move {
            if let Err(error) = outbound::run_relay_watch(outbound::RelaySyncOptions {
                config: watch_config,
                paths: watch_paths,
                project_roots: watch_roots,
                files: watch_files,
                manifest: watch_manifest,
                probe_cache: watch_probe_cache,
                clock: watch_clock,
                mqtt_bus: watch_bus,
                detect_interval_override: detect_override,
                once: false,
                publisher: Some(publisher_reporter),
                watch: Some(watch_reporter),
                stop_rx: Some(watch_stop_rx),
            })
            .await
            {
                log::error!("relay 轮询退出: {error:#}");
            }
        });

        let inbox_max = config.inbox_max_attempts;
        let backup_keep = config.backup_keep;
        let poll_interval = self.core.poll_interval;
        let inbox_handle = tokio::spawn(inbound::run_worker(
            shared.clone(),
            inbox_max,
            backup_keep,
            poll_interval,
            worker_stop_rx,
        ));

        *guard = Some(RelayRuntime {
            identity,
            config,
            activated_at,
            shared,
            watch_handle,
            subscribe_handle,
            inbox_handle,
            worker_stop_tx,
            sub_stop_tx,
            publisher_health,
            subscriber_health,
            watch_health,
            sub_health,
        });
        Ok((activated_at, reused_subscriber))
    }

    pub async fn stop(&self) -> Result<StopOutcome, RelayError> {
        let _guard = self.lock_lifecycle().await;
        self.stop_checked().await
    }

    async fn stop_checked(&self) -> Result<StopOutcome, RelayError> {
        self.stop_inner().await;
        let stopped_at = self.core.clock.now_utc();
        config::store_state_at(&self.core.paths.state, Intent::Stopped, stopped_at)
            .map_err(|error| RelayError::Internal(format!("写 stopped 意图失败：{error}")))?;
        Ok(StopOutcome { active: false, stopped_at: stopped_at.to_rfc3339() })
    }

    async fn stop_inner(&self) {
        let runtime = self.core.runtime.lock().await.take();
        if let Some(runtime) = runtime {
            log::info!("relay: 停止 group={} location={}", runtime.config.group_id, runtime.config.location);
            let _ = runtime.worker_stop_tx.send(true);
            let _ = runtime.sub_stop_tx.send(true);
            tokio::join!(
                shutdown_task(runtime.watch_handle),
                shutdown_task(runtime.subscribe_handle),
                drain_worker(runtime.inbox_handle),
            );
            let now = self.core.clock.now_utc();
            runtime.publisher_health.mark_stopped(now);
            runtime.subscriber_health.mark_stopped(now);
            self.core.conflicts.clear();
            self.core.manifest.reset();
        }
    }

    async fn runtime_snapshot(&self) -> RuntimeSnapshot {
        let guard = self.core.runtime.lock().await;
        let Some(runtime) = guard.as_ref() else {
            return RuntimeSnapshot {
                active: false,
                config: None,
                activated_at: None,
                publisher: None,
                subscriber: None,
                watch: None,
                subscription: None,
            };
        };
        let watch_running = !runtime.watch_handle.is_finished();
        let sub_running = !runtime.subscribe_handle.is_finished();
        let now = self.core.clock.now_utc();
        RuntimeSnapshot {
            active: true,
            config: Some(Arc::clone(&runtime.config)),
            activated_at: Some(runtime.activated_at),
            publisher: Some(runtime.publisher_health.snapshot(
                health::EffectiveStateInputs { active: true, task_running: watch_running },
                now,
            )),
            subscriber: Some(runtime.subscriber_health.snapshot(
                health::EffectiveStateInputs { active: true, task_running: sub_running },
                now,
            )),
            watch: Some(runtime.watch_health.snapshot(watch_running)),
            subscription: Some(runtime.sub_health.snapshot(sub_running)),
        }
    }

    pub async fn status(&self) -> StatusSnapshot {
        let loaded = load_config(&self.core.paths);
        let configured = matches!(loaded, LoadedConfig::Ready(_));
        let intent_file = config::load_state(&self.core.paths.state);
        let intent = match intent_file.as_ref().map(|file| file.intent) {
            Some(Intent::Active) => "active",
            Some(Intent::Stopped) => "stopped",
            None => "never",
        };
        let view = self.runtime_snapshot().await;
        let file_config = match &loaded {
            LoadedConfig::Ready(config) => Some(config),
            _ => None,
        };
        let shown = view.config.as_deref().or(file_config);
        let inbox_counts = inbound::counts_at(self.core.paths.sqlite.clone()).await;
        let resume_snap = self.core.resume.snapshot();
        let publish = self.core.manifest.publish_snapshot();
        StatusSnapshot {
            config_generation: file_config.and_then(|c| c.generation),
            running_generation: view.config.as_ref().and_then(|c| c.generation),
            pending_activation: file_config != view.config.as_deref(),
            configured,
            active: view.active,
            intent,
            intent_changed_at: intent_file.map(|file| file.changed_at),
            group_id: shown.map(|c| c.group_id.clone()),
            location: shown.map(|c| c.location.clone()),
            project_code: shown.map(|c| c.project_code.clone()),
            location_dbs: shown.map(|c| c.location_dbs.clone()),
            activated_at: view.activated_at.map(|at| at.to_rfc3339()),
            publisher: view.publisher.as_ref().map(ConnStatusView::from_snapshot),
            subscriber: view.subscriber.as_ref().map(ConnStatusView::from_snapshot),
            watch: view.watch.map(|w| WatchStatusView {
                running: w.running,
                last_round_at: w.last_round_completed_at.map(|at| at.to_rfc3339()),
                interval_secs: shown.map(|c| c.detect_interval_secs).unwrap_or(30),
            }),
            subscription: view.subscription.map(|s| SubscriptionStatusView {
                running: s.running,
                last_message_at: s.last_message_at.map(|at| at.to_rfc3339()),
            }),
            manifest: if configured {
                Some(ManifestStatusView {
                    last_published_at: publish.last_published_at.map(|at| at.to_rfc3339()),
                    last_error: publish.last_error,
                    owned_count: publish.owned_count,
                })
            } else {
                None
            },
            inbox: inbox_counts,
            resume: ResumeStatusView::from(resume_snap),
            conflicts: self.core.conflicts.as_warnings(),
        }
    }

    pub async fn peers(&self) -> PeersSnapshot {
        let (location, dbs, group, interval) = match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => (
                config.location,
                config.location_dbs,
                config.group_id,
                config.manifest_interval_secs,
            ),
            _ => (String::new(), Vec::new(), String::new(), 300),
        };
        let active = self.is_active().await;
        inbound::peers_snapshot_at(
            self.core.paths.sqlite.clone(),
            &group,
            &location,
            &dbs,
            interval,
            active,
            &self.core.conflicts,
            self.core.clock.now_utc(),
        )
        .await
    }

    pub async fn doctor(&self) -> DoctorReport {
        let started = Instant::now();
        let loaded = load_config(&self.core.paths);
        let ready = match &loaded {
            LoadedConfig::Ready(config) => Some(config),
            _ => None,
        };
        let mut checks = Vec::with_capacity(DOCTOR_IDS.len());
        checks.push(match &loaded {
            LoadedConfig::Missing => doc_check("config.file", "fail", "relay.toml 不在", Some("先在组网向导里下发成员配置")),
            LoadedConfig::Invalid(error) => doc_check("config.file", "fail", format!("relay.toml 解析失败：{error}"), None),
            LoadedConfig::Ready(_) => doc_check("config.file", "ok", "relay.toml 可读", None),
        });
        checks.push(match ready {
            None => doc_check("config.project_code", "skip", "没有可用配置", None),
            Some(c) if c.project_matches(&self.core.backend_project_code) => {
                doc_check("config.project_code", "ok", "与本后端工程代号一致", None)
            }
            Some(_) => doc_check(
                "config.project_code",
                "fail",
                format!("与本后端 {} 不同", self.core.backend_project_code),
                Some("把成员的 project_code 改成这个后端的工程代号"),
            ),
        });
        checks.push(match ready {
            None => doc_check("config.location", "skip", "没有可用配置", None),
            Some(c) if config::is_ident(&c.location) => doc_check("config.location", "ok", "标识格式合法", None),
            Some(_) => doc_check("config.location", "fail", "不合标识格式", None),
        });
        checks.push(match ready {
            None => doc_check("config.location_dbs", "skip", "没有可用配置", None),
            Some(c) if c.location_dbs.is_empty() => {
                doc_check("config.location_dbs", "warn", "自有库为空，本站只收不发", None)
            }
            Some(_) => doc_check("config.location_dbs", "ok", "已分配自有库", None),
        });
        let roots = (self.core.project_roots)();
        checks.push(if roots.is_empty() {
            doc_check("project.roots", "fail", "工程根不可用", Some("确认本后端已经能定位工程目录"))
        } else {
            doc_check("project.roots", "ok", format!("{} 个工程根", roots.len()), None)
        });
        checks.push(doctor_index_check(&self.core.paths, ready).await);
        checks.push(doctor_writable_check(&self.core.paths, ready).await);
        let probe = match ready {
            Some(c) => Some(
                self.core
                    .mqtt_bus
                    .probe_broker(
                        &c.broker_host,
                        c.broker_port,
                        &c.broker_username,
                        &c.broker_password,
                        Some(c.group_id.as_str()),
                    )
                    .await,
            ),
            None => None,
        };
        checks.push(match &probe {
            None => doc_check("broker.connect", "skip", "没有可用配置", None),
            Some(p) if p.reachable => doc_check("broker.connect", "ok", p.message.clone(), None),
            Some(p) => doc_check("broker.connect", "fail", p.message.clone(), Some("核对 broker 地址、端口和口令")),
        });
        checks.push(match &probe {
            None => doc_check("broker.acl", "skip", "没有可用配置", None),
            Some(p) if !p.reachable => doc_check("broker.acl", "skip", "还没连上 broker", None),
            Some(p) => match p.subscribe_ok {
                Some(true) => doc_check("broker.acl", "ok", "可以订阅本组清单", None),
                Some(false) => doc_check(
                    "broker.acl",
                    "fail",
                    "订阅本组清单被拒",
                    Some("ACL 要放行 Sync/E3d/<group_id> 与 Sync/E3d/<group_id>/#"),
                ),
                None => doc_check("broker.acl", "skip", "没有组标识，没测订阅", None),
            },
        });
        checks.push(doctor_advertise_self(ready).await);
        checks.push(match ready {
            None => doc_check("advertise.loopback", "skip", "没有可用配置", None),
            Some(c) if advertise_is_loopback(&c.advertise_base) => {
                doc_check("advertise.loopback", "warn", "advertise_base 是回环地址，只适合本机多站点", None)
            }
            Some(_) => doc_check("advertise.loopback", "ok", "advertise_base 不是回环地址", None),
        });
        checks.push(match ready {
            None => doc_check("security.signature", "skip", "没有可用配置", None),
            Some(c) if !c.require_signature => {
                doc_check("security.signature", "warn", "require_signature = false，无签名消息也会收", None)
            }
            Some(_) => doc_check("security.signature", "ok", "无签名消息会拒收", None),
        });
        let active = self.is_active().await;
        let intent = config::load_state(&self.core.paths.state).map(|file| file.intent);
        let resume_snap = self.core.resume.snapshot();
        checks.push(match intent {
            None => doc_check("relay.active", "skip", "还没激活过", None),
            Some(Intent::Stopped) => doc_check("relay.active", "warn", "意图是 stopped", None),
            Some(Intent::Active) if active => doc_check("relay.active", "ok", "在跑", None),
            Some(Intent::Active) => doc_check(
                "relay.active",
                "fail",
                format!(
                    "意图是 active 但没在跑{}",
                    resume_snap.last_error.as_deref().map(|e| format!("：{e}")).unwrap_or_default()
                ),
                Some("看 resume.last_error，或再激活一次"),
            ),
        });
        let view = self.runtime_snapshot().await;
        checks.push(doctor_mqtt_check("mqtt.publisher", view.publisher.as_ref()));
        checks.push(doctor_mqtt_check("mqtt.subscriber", view.subscriber.as_ref()));
        let counts = inbound::counts_at(self.core.paths.sqlite.clone()).await;
        checks.push(if counts.dead > 0 {
            doc_check("inbox.dead", "warn", format!("{} 条死信", counts.dead), Some("在收件箱里重试或核对对端下载地址"))
        } else {
            doc_check("inbox.dead", "ok", "没有死信", None)
        });
        let peer_view = self.peers().await;
        let conflict_kinds = ["duplicate_location", "dbnums_overlap", "mqtt_flapping"];
        let hard_count = peer_view
            .warnings
            .iter()
            .filter(|w| conflict_kinds.contains(&w.kind.as_str()))
            .count();
        checks.push(if peer_view.items.is_empty() && hard_count == 0 {
            doc_check("peers.conflicts", "skip", "还没收到任何对端清单", None)
        } else if hard_count == 0 {
            doc_check("peers.conflicts", "ok", "没有库号重叠、location 重名或连接互踢", None)
        } else {
            doc_check("peers.conflicts", "fail", format!("{hard_count} 条冲突"), Some("调整成员的 location 和自有库号"))
        });
        let rejected: Vec<String> = peer_view
            .items
            .iter()
            .filter(|item| item.outcome() == "rejected")
            .map(|item| item.location().to_string())
            .collect();
        checks.push(if rejected.is_empty() {
            doc_check("peers.signature", "ok", "没有被拒的对端清单", None)
        } else {
            doc_check(
                "peers.signature",
                "fail",
                format!("对端清单被拒：{}", rejected.join(", ")),
                Some("多半是共享密钥不一致，轮换全组密钥"),
            )
        });
        let stale: Vec<String> = peer_view
            .items
            .iter()
            .filter(|item| item.is_stale())
            .map(|item| item.location().to_string())
            .collect();
        checks.push(if stale.is_empty() {
            doc_check("peers.stale", "ok", "没有过期的对端清单", None)
        } else {
            doc_check("peers.stale", "warn", format!("清单过期：{}", stale.join(", ")), None)
        });
        debug_assert_eq!(checks.len(), DOCTOR_IDS.len());
        let (mut ok, mut warn, mut fail, mut skip) = (0u64, 0u64, 0u64, 0u64);
        for item in &checks {
            match item.status {
                "ok" => ok += 1,
                "warn" => warn += 1,
                "skip" => skip += 1,
                _ => fail += 1,
            }
        }
        DoctorReport {
            checks,
            summary: DoctorSummary { ok, warn, fail, skip },
            latency_ms: started.elapsed().as_millis() as u64,
        }
    }

    pub async fn probe_broker(&self, input: BrokerProbeInput) -> Result<BrokerProbeResult, RelayError> {
        let file = match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => Some(config),
            _ => None,
        };
        let host = input
            .host
            .or_else(|| file.as_ref().map(|c| c.broker_host.clone()))
            .unwrap_or_default();
        let port = input.port.or_else(|| file.as_ref().map(|c| c.broker_port)).unwrap_or(1883);
        let username = input
            .username
            .or_else(|| file.as_ref().map(|c| c.broker_username.clone()))
            .unwrap_or_default();
        let password = input
            .password
            .or_else(|| file.as_ref().map(|c| c.broker_password.clone()))
            .unwrap_or_default();
        let group_id = input.group_id.or_else(|| file.as_ref().map(|c| c.group_id.clone()));
        if host.is_empty()
            || host.contains("://")
            || host.contains('/')
            || host.chars().any(|ch| ch.is_whitespace())
            || port == 0
        {
            return Err(RelayError::InvalidParam {
                param: "host",
                message: "broker 主机或端口不合法".into(),
            });
        }
        if let Some(group) = group_id.as_deref()
            && !group.is_empty()
            && !config::is_ident(group)
        {
            return Err(RelayError::InvalidParam {
                param: "group_id",
                message: "组标识不合法".into(),
            });
        }
        Ok(self
            .core
            .mqtt_bus
            .probe_broker(
                &host,
                port,
                &username,
                &password,
                group_id.as_deref().filter(|g| !g.is_empty()),
            )
            .await)
    }

    pub async fn list_inbox(
        &self,
        state: Option<&str>,
        limit: Option<u32>,
    ) -> Result<InboxListSnapshot, RelayError> {
        let state = match state {
            None => None,
            Some("pending") => Some(InboxState::Pending),
            Some("running") => Some(InboxState::Running),
            Some("done") => Some(InboxState::Done),
            Some("dead") => Some(InboxState::Dead),
            Some("superseded") => Some(InboxState::Superseded),
            Some("quarantined") => Some(InboxState::Quarantined),
            Some("settlement_pending") => Some(InboxState::SettlementPending),
            Some(_) => {
                return Err(RelayError::InvalidParam {
                    param: "state",
                    message:
                        "state 只能是 pending、running、done、dead、superseded、quarantined、settlement_pending"
                            .into(),
                });
            }
        };
        let limit = limit.unwrap_or(100);
        if !(1..=500).contains(&limit) {
            return Err(RelayError::InvalidParam {
                param: "limit",
                message: "limit 必须在 1–500".into(),
            });
        }
        let mut items = inbound::list_at(self.core.paths.sqlite.clone(), state, limit as usize)
            .await
            .map_err(RelayError::Internal)?;
        for row in &mut items {
            row.url = text::strip_url_query(&row.url);
            row.last_error = row.last_error.as_deref().map(text::redact_url_queries);
        }
        let counts = inbound::counts_at(self.core.paths.sqlite.clone()).await;
        Ok(InboxListSnapshot { items, counts, limit })
    }

    pub async fn retry_inbox(&self, id: String) -> Result<(), RelayError> {
        let ok = inbound::retry_at(self.core.paths.sqlite.clone(), id, self.core.clock.now_utc())
            .await
            .map_err(RelayError::Internal)?;
        if !ok {
            return Err(RelayError::InboxNotFound);
        }
        Ok(())
    }

    /// 只读本轮活动涉及的文件头，避免把队列中的预期会话当成文件实况。
    pub async fn file_sessions(&self, requested: Vec<(u32, String)>) -> std::collections::BTreeMap<u32, u32> {
        let Some(ctx) = self.core.runtime.lock().await.as_ref().map(|r| r.shared.current()) else {
            return Default::default();
        };
        tokio::task::spawn_blocking(move || {
            let mut out = std::collections::BTreeMap::new();
            for (dbnum, name) in requested {
                if out.contains_key(&dbnum) {
                    continue;
                }
                if let Some(path) = ctx.files.path_of(&name)
                    && ctx.files.dbnum_of(&path) == Some(dbnum)
                    && !landing::is_active(&path)
                    && let Some(sn) = verify::latest_sesno_of(&path)
                {
                    out.insert(dbnum, sn);
                }
            }
            out
        })
        .await
        .unwrap_or_default()
    }

    pub async fn activity(&self, recent: Option<u32>) -> Result<ActivitySnapshot, RelayError> {
        let recent = recent.unwrap_or(20);
        if !(1..=50).contains(&recent) {
            return Err(RelayError::InvalidParam {
                param: "recent",
                message: "recent 必须在 1–50".into(),
            });
        }
        let location = match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => Some(config.location),
            LoadedConfig::Missing | LoadedConfig::Invalid(_) => None,
        };
        let read = activity::read_recent(
            self.core.paths.sqlite.clone(),
            self.core.paths.archives.clone(),
            recent,
        )
        .await;
        Ok(ActivitySnapshot {
            generated_at: self.core.clock.now_utc().to_rfc3339(),
            location,
            queued: read.queued,
            in_flight: self.core.activity.current(),
            published: read.published,
            landed: read.landed,
        })
    }

    pub async fn push(&self) -> Result<(), RelayError> {
        if !self.is_active().await {
            return Err(RelayError::NotActive);
        }
        self.core.manifest.request_push();
        Ok(())
    }

    pub async fn pull(&self) -> Result<(usize, usize), RelayError> {
        let context = {
            let guard = self.core.runtime.lock().await;
            guard.as_ref().map(|r| r.shared.current())
        };
        let Some(context) = context else {
            return Err(RelayError::NotActive);
        };
        Ok(inbound::pull_all(&context).await)
    }

    pub async fn verify_archive_download(&self, name: &str, query: Option<&str>) -> Result<(), RelayError> {
        let secret = {
            let guard = self.core.runtime.lock().await;
            guard.as_ref().and_then(|r| r.config.shared_secret_opt().map(str::to_string))
        }
        .or_else(|| match load_config(&self.core.paths) {
            LoadedConfig::Ready(config) => config.shared_secret_opt().map(str::to_string),
            LoadedConfig::Missing | LoadedConfig::Invalid(_) => None,
        });
        let Some(secret) = secret.filter(|value| !value.is_empty()) else {
            return Err(RelayError::NotConfigured);
        };
        let now_secs = self.core.clock.now_utc().timestamp().max(0) as u64;
        if !protocol::verify_download(name, query, Some(&secret), now_secs) {
            return Err(RelayError::TokenInvalid);
        }
        Ok(())
    }
}

fn spawn_subscriber(
    mqtt_bus: Arc<dyn MqttBus>,
    context: Arc<RelayContext>,
    activated_at: DateTime<Utc>,
    conflicts: &ConflictRegistry,
    clock: Arc<dyn Clock>,
) -> (
    SharedContext,
    JoinHandle<()>,
    tokio::sync::watch::Sender<bool>,
    ConnCellHandle,
    SubHandle,
) {
    let subscriber_health =
        ConnCellHandle::new_not_running_labeled("subscriber", &context.config.location, conflicts.clone());
    subscriber_health.reset_for_activation(activated_at);
    let conn_reporter = subscriber_health.reporter(Arc::clone(&clock));
    let sub_health = SubHandle::new();
    let sub_reporter = sub_health.reporter(clock);
    let shared = SharedContext::new(context);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(inbound::poll_sync_e3d_mqtt_events_with_stop(
        mqtt_bus,
        shared.clone(),
        1_000,
        30_000,
        Some(conn_reporter),
        Some(sub_reporter),
        stop_rx,
    ));
    (shared, handle, stop_tx, subscriber_health, sub_health)
}

// 文件换入可能仍在阻塞线程执行，退出前等它完整收尾。
async fn drain_worker(handle: JoinHandle<()>) {
    let _ = handle.await;
}

async fn shutdown_task(mut handle: JoinHandle<()>) {
    if tokio::time::timeout(Duration::from_secs(3), &mut handle)
        .await
        .is_err()
    {
        handle.abort();
        let _ = handle.await;
    }
}

fn take_secret(incoming: Option<String>, previous: Option<&str>) -> Result<String, RelayError> {
    match incoming {
        Some(value) if value.is_empty() => Err(RelayError::SecretRequired),
        Some(value) => Ok(value),
        None => match previous.filter(|value| !value.is_empty()) {
            Some(value) => Ok(value.to_string()),
            None => Err(RelayError::SecretRequired),
        },
    }
}

fn remove_file_if_present(path: &Path, label: &str) -> Result<(), RelayError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(RelayError::Internal(format!("删 {label} 失败：{error}"))),
    }
}

fn doc_check(
    id: &'static str,
    status: &'static str,
    message: impl Into<String>,
    fix: Option<&str>,
) -> DoctorCheck {
    DoctorCheck { id, status, message: message.into(), fix: fix.map(str::to_string) }
}

async fn doctor_index_check(paths: &RelayPaths, ready: Option<&RelayConfig>) -> DoctorCheck {
    let Some(config) = ready else {
        return doc_check("project.index", "skip", "没有可用配置", None);
    };
    let Some(records) = db_index::load_all_db_files_ro(paths.sqlite.clone()).await else {
        return doc_check("project.index", "skip", "索引还没建", None);
    };
    let have: BTreeSet<u32> = records.iter().map(|record| record.dbnum).collect();
    let missing: Vec<u32> = config.location_dbs.iter().copied().filter(|db| !have.contains(db)).collect();
    if missing.is_empty() {
        doc_check("project.index", "ok", "自有库都在文件索引里", None)
    } else {
        doc_check("project.index", "warn", format!("文件索引里找不到自有库 {missing:?}"), None)
    }
}

async fn doctor_writable_check(paths: &RelayPaths, ready: Option<&RelayConfig>) -> DoctorCheck {
    let Some(config) = ready else {
        return doc_check("project.own_writable", "skip", "没有可用配置", None);
    };
    if config.location_dbs.is_empty() || !paths.sqlite.is_file() {
        return doc_check("project.own_writable", "ok", "没有需要写的自有库文件", None);
    }
    let Some(records) = db_index::load_all_db_files_ro(paths.sqlite.clone()).await else {
        return doc_check("project.own_writable", "skip", "索引还没建", None);
    };
    let own_dbs = config.location_dbs.clone();
    let readonly = tokio::task::spawn_blocking(move || {
        records
            .into_iter()
            .filter(|record| own_dbs.contains(&record.dbnum))
            .filter(|record| inbound::is_readonly(Path::new(&record.file_path)))
            .map(|record| record.file_name)
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    if readonly.is_empty() {
        doc_check("project.own_writable", "ok", "自有库文件可写", None)
    } else {
        doc_check(
            "project.own_writable",
            "fail",
            format!("自有库文件是只读的：{}", readonly.join(", ")),
            Some("去掉这些文件的只读属性；只读应该只打在外库副本上"),
        )
    }
}

fn doctor_mqtt_check(id: &'static str, snapshot: Option<&ConnSnapshot>) -> DoctorCheck {
    match snapshot {
        Some(snapshot) if snapshot.state == ConnState::Connected => doc_check(id, "ok", "已连接", None),
        Some(snapshot) => doc_check(
            id,
            "fail",
            format!("没连上（{}）", serde_json::to_value(snapshot.state).unwrap_or(serde_json::json!("unknown"))),
            None,
        ),
        None => doc_check(id, "skip", "中继没在跑", None),
    }
}

async fn doctor_advertise_self(ready: Option<&RelayConfig>) -> DoctorCheck {
    let Some(config) = ready else {
        return doc_check("advertise.self", "skip", "没有可用配置", None);
    };
    let url = format!("{}/", config.archives_url());
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(5)).build() {
        Ok(client) => client,
        Err(error) => return doc_check("advertise.self", "fail", format!("探测器初始化失败：{error}"), None),
    };
    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => {
            doc_check("advertise.self", "ok", format!("GET {url} 返回 {}", response.status()), None)
        }
        Ok(response) => doc_check(
            "advertise.self",
            "fail",
            format!("GET {url} 返回 {}", response.status()),
            Some("本机后端端口要对其他成员开放，并确认 advertise_base 写的是他们能访问的地址"),
        ),
        Err(error) => doc_check(
            "advertise.self",
            "fail",
            format!("GET {url} 失败：{error}"),
            Some("本机后端端口要对其他成员开放，并确认 advertise_base 写的是他们能访问的地址"),
        ),
    }
}

fn advertise_is_loopback(base: &str) -> bool {
    let Ok(url) = url::Url::parse(base) else {
        return false;
    };
    let host = url.host_str().unwrap_or("");
    let bare = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
    bare == "localhost" || bare.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}
