//! 异地协同中继数据面（Spec 046 / ADR-105）。
//!
//! 配置在 `relay.toml`，台账在同一目录的 `relay.sqlite`。不读后端配置里的 mqtt / location 键，
//! 路径全部由调用方传入。

pub mod activity;
pub mod cba;
pub mod clock;
pub mod config;
pub mod conflicts;
pub mod context;
pub mod db_index;
pub mod file_sync;
pub mod health;
pub mod inbox;
pub mod landing;
pub mod ledger;
pub mod ledger_query;
pub mod manifest;
pub mod mqtt_msg;
pub mod paths;
pub mod persist;
pub mod resume;
pub mod signing;
pub mod state;
pub mod text;
pub mod topics;
pub mod watch;

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use clock::Clock;
use config::RelayConfig;
use context::{MqttIdentity, RelayContext, SharedContext};
use health::{ConnCellHandle, SubHandle, WatchHandle};
use paths::RelayPaths;

static LIFECYCLE_LOCK: Mutex<()> = Mutex::const_new(());
static RUNTIME: Mutex<Option<RelayRuntime>> = Mutex::const_new(None);

/// 串行化启停与配置/恢复，防止 `relay::resume` 与控制面 `activate` / `stop` / `delete_config` 竞态。
/// 锁序约定：永远先拿 `LIFECYCLE_LOCK`，再拿 `RUNTIME`。
pub async fn lock_lifecycle() -> tokio::sync::MutexGuard<'static, ()> {
    LIFECYCLE_LOCK.lock().await
}

struct RelayRuntime {
    identity: MqttIdentity,
    config: Arc<RelayConfig>,
    paths: RelayPaths,
    project_roots: Vec<(String, PathBuf)>,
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
    reused_subscriber: bool,
}

pub struct RuntimeView {
    pub active: bool,
    pub identity: Option<MqttIdentity>,
    pub config: Option<Arc<RelayConfig>>,
    pub paths: Option<RelayPaths>,
    pub project_roots: Vec<(String, PathBuf)>,
    pub activated_at: Option<DateTime<Utc>>,
    pub watch_task_running: bool,
    pub subscriber_task_running: bool,
    pub publisher: Option<health::ConnSnapshot>,
    pub subscriber: Option<health::ConnSnapshot>,
    pub watch: Option<health::WatchSnapshot>,
    pub subscription: Option<health::SubSnapshot>,
    pub detect_interval_secs: Option<u64>,
    pub reused_subscriber: bool,
}

pub async fn runtime_view(clock: &dyn Clock) -> RuntimeView {
    let guard = RUNTIME.lock().await;
    let Some(runtime) = guard.as_ref() else {
        return RuntimeView {
            active: false,
            identity: None,
            config: None,
            paths: None,
            project_roots: Vec::new(),
            activated_at: None,
            watch_task_running: false,
            subscriber_task_running: false,
            publisher: None,
            subscriber: None,
            watch: None,
            subscription: None,
            detect_interval_secs: None,
            reused_subscriber: false,
        };
    };
    let watch_running = !runtime.watch_handle.is_finished();
    let sub_running = !runtime.subscribe_handle.is_finished();
    let now = clock.now_utc();
    RuntimeView {
        active: true,
        identity: Some(runtime.identity.clone()),
        config: Some(Arc::clone(&runtime.config)),
        paths: Some(runtime.paths.clone()),
        project_roots: runtime.project_roots.clone(),
        activated_at: Some(runtime.activated_at),
        watch_task_running: watch_running,
        subscriber_task_running: sub_running,
        publisher: Some(runtime.publisher_health.snapshot(
            health::EffectiveStateInputs {
                active: true,
                task_running: watch_running,
            },
            now,
        )),
        subscriber: Some(runtime.subscriber_health.snapshot(
            health::EffectiveStateInputs {
                active: true,
                task_running: sub_running,
            },
            now,
        )),
        watch: Some(runtime.watch_health.snapshot(watch_running)),
        subscription: Some(runtime.sub_health.snapshot(sub_running)),
        detect_interval_secs: Some(runtime.config.detect_interval_secs),
        reused_subscriber: runtime.reused_subscriber,
    }
}

pub struct StartRequest {
    pub config: Arc<RelayConfig>,
    pub paths: RelayPaths,
    pub project_roots: Vec<(String, PathBuf)>,
}

pub struct StartOutcome {
    pub activated_at: DateTime<Utc>,
    pub reused_subscriber: bool,
}

async fn shutdown_task(mut handle: JoinHandle<()>) {
    if tokio::time::timeout(std::time::Duration::from_secs(3), &mut handle)
        .await
        .is_err()
    {
        handle.abort();
        let _ = handle.await;
    }
}

/// 建索引、起轮询 / 订阅 / 收件箱。连接六个字段没变就沿用订阅。
///
/// 失败时调用方不要改 `state.json`。成功后调用方写 `intent = active`。
pub async fn start(request: StartRequest) -> anyhow::Result<StartOutcome> {
    let StartRequest {
        config,
        paths,
        project_roots,
    } = request;
    if project_roots.is_empty() {
        anyhow::bail!("工程根不可用");
    }
    paths.ensure_dirs()?;

    let scan = db_index::rebuild_file_index(&paths, &project_roots, false).await?;
    let index_paths = paths.clone();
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
        if config.shared_secret_opt().is_some() {
            "开"
        } else {
            "关"
        }
    );
    ledger::ensure_schema_now_at(paths.sqlite.clone()).await;
    inbox::housekeeping_at(paths.sqlite.clone()).await;

    let context = Arc::new(RelayContext {
        config: Arc::clone(&config),
        paths: paths.clone(),
        project_roots: project_roots.clone(),
        files: Arc::clone(&files),
    });
    let identity = context.identity();
    let activated_at = Utc::now();
    let clock: Arc<dyn Clock> = Arc::new(clock::SystemClock);

    let mut guard = RUNTIME.lock().await;
    let previous = guard.take();
    let (shared, subscribe_handle, sub_stop_tx, subscriber_health, sub_health, reused_subscriber) =
        match previous {
            Some(previous) => {
                let _ = previous.worker_stop_tx.send(true);
                tokio::join!(
                    shutdown_task(previous.watch_handle),
                    shutdown_task(previous.inbox_handle),
                );
                let alive = !previous.subscribe_handle.is_finished();
                if alive && previous.identity == identity {
                    previous.shared.replace(Arc::clone(&context));
                    log::info!("relay: 重新激活，连接参数未变（{identity}），沿用订阅");
                    (
                        previous.shared,
                        previous.subscribe_handle,
                        previous.sub_stop_tx,
                        previous.subscriber_health,
                        previous.sub_health,
                        true,
                    )
                } else {
                    let _ = previous.sub_stop_tx.send(true);
                    shutdown_task(previous.subscribe_handle).await;
                    log::info!("relay: 重新激活，重建订阅（{identity}）");
                    let (shared, handle, stop_tx, health, sub) =
                        spawn_subscriber(Arc::clone(&context), activated_at, Arc::clone(&clock));
                    (shared, handle, stop_tx, health, sub, false)
                }
            }
            None => {
                let (shared, handle, stop_tx, health, sub) =
                    spawn_subscriber(Arc::clone(&context), activated_at, Arc::clone(&clock));
                (shared, handle, stop_tx, health, sub, false)
            }
        };

    // 重新激活先清空。订阅端若再收到仍冲突的清单会重新登记；不再冲突的旧记录不会粘住。
    conflicts::clear();
    let publisher_health = ConnCellHandle::new_not_running_labeled("publisher", &config.location);
    publisher_health.reset_for_activation(activated_at);
    let publisher_reporter = publisher_health.reporter(Arc::clone(&clock));
    let watch_health = WatchHandle::new();
    watch_health.mark_running();
    let watch_reporter = watch_health.reporter(clock);

    let (worker_stop_tx, worker_stop_rx) = tokio::sync::watch::channel(false);
    let watch_config = Arc::clone(&config);
    let watch_paths = paths.clone();
    let watch_roots = project_roots.clone();
    let watch_files = Arc::clone(&files);
    let watch_stop_rx = worker_stop_rx.clone();
    let watch_handle = tokio::spawn(async move {
        if let Err(error) = watch::run_relay_watch(watch::RelaySyncOptions {
            config: watch_config,
            paths: watch_paths,
            project_roots: watch_roots,
            files: watch_files,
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
    let inbox_handle = tokio::spawn(inbox::run_worker(
        shared.clone(),
        inbox_max,
        backup_keep,
        worker_stop_rx,
    ));

    *guard = Some(RelayRuntime {
        identity,
        config,
        paths,
        project_roots,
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
        reused_subscriber,
    });
    drop(guard);
    Ok(StartOutcome {
        activated_at,
        reused_subscriber,
    })
}

fn spawn_subscriber(
    context: Arc<RelayContext>,
    activated_at: DateTime<Utc>,
    clock: Arc<dyn Clock>,
) -> (
    SharedContext,
    JoinHandle<()>,
    tokio::sync::watch::Sender<bool>,
    ConnCellHandle,
    SubHandle,
) {
    let subscriber_health =
        ConnCellHandle::new_not_running_labeled("subscriber", &context.config.location);
    subscriber_health.reset_for_activation(activated_at);
    let conn_reporter = subscriber_health.reporter(Arc::clone(&clock));
    let sub_health = SubHandle::new();
    let sub_reporter = sub_health.reporter(clock);
    let shared = SharedContext::new(context);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(file_sync::poll_sync_e3d_mqtt_events_with_stop(
        shared.clone(),
        1_000,
        30_000,
        Some(conn_reporter),
        Some(sub_reporter),
        stop_rx,
    ));
    (shared, handle, stop_tx, subscriber_health, sub_health)
}

pub async fn current_context() -> Option<Arc<RelayContext>> {
    RUNTIME
        .lock()
        .await
        .as_ref()
        .map(|runtime| runtime.shared.current())
}

pub async fn is_active() -> bool {
    RUNTIME.lock().await.is_some()
}

/// 停轮询、订阅、收件箱。没在跑也成功。不写 `state.json`（调用方写 `stopped`）。
pub async fn stop() {
    let runtime = RUNTIME.lock().await.take();
    if let Some(runtime) = runtime {
        log::info!(
            "relay: 停止 group={} location={}",
            runtime.config.group_id,
            runtime.config.location
        );
        let _ = runtime.worker_stop_tx.send(true);
        let _ = runtime.sub_stop_tx.send(true);
        tokio::join!(
            shutdown_task(runtime.watch_handle),
            shutdown_task(runtime.subscribe_handle),
            shutdown_task(runtime.inbox_handle),
        );
        let now = Utc::now();
        runtime.publisher_health.mark_stopped(now);
        runtime.subscriber_health.mark_stopped(now);
        runtime.watch_health.mark_stopped();
        // 停掉再换 location 时清掉登记簿。它只增不减，不清的话改回不重名之后警告还会留在 peers 里。
        conflicts::clear();
    }
}

/// 唤醒轮询立刻再发一轮（含清单）。没在跑返回 false。
pub async fn request_push() -> bool {
    if !is_active().await {
        return false;
    }
    manifest::request_push();
    true
}

/// 按已收到的对端清单重新入队。没在跑返回 None。
pub async fn pull_all() -> Option<(usize, usize)> {
    let Some(context) = current_context().await else {
        return None;
    };
    Some(manifest::pull_all(&context).await)
}
