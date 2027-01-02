//! Process-local model write-behind state machine.
//! The durable store is never read into this module. Root identities and rows
//! come only from [`ModelMemoryStore`]; RocksDB is an output and cold-read
//! `settle` 那条路已退役——两个写者写同一格水位，任务说完了库里还没有，正是它造出来的形状。

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use e3d_io::refno::RefNo;
use serde::Serialize;
use tokio::time::Instant;

use crate::model::db_adapter::{
    ExactAckCandidate, PersistFailureKind, PersistTarget, PersistedRows, RootPersistFailure,
    persist_dbnum, persist_roots_batched_unacked,
};
use crate::model::types::{ModelTarget, PersistMedium};
use crate::room::edge_recompute::frozen_room_calculator;
use crate::model::memory_store::{
    ModelMemoryStore, OverlayRejected, ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};

const ROOTS_PER_FLUSH: usize = 512;
const GEOMETRIES_PER_FLUSH: usize = 8_192;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const BLOCKED_SAMPLE_LIMIT: usize = 8;

/// 判定为 `Blocked` 的根多久再试一次。
/// 它曾经是一年，且 [`take_due_roots`] 还按 `status` 把 `Blocked` 整个滤掉——两者
/// 合起来等于**永不再试**。而一个不再试的根同时也**永不可淘汰**（按根数限额的逐出只挑
/// 从来没有过，ADR-082 §背景）。房间定义一时取不到这类整批 `Blocked` 的成因本来会自愈，
const BLOCKED_RETRY: Duration = Duration::from_secs(600);

/// 一批写库的兜底期限。单笔发布事务有自己的期限，但一批里还有读房间、读切片等别的 await，任何一处
/// 挂住，worker 就停在这一批上不再取根，等待方只看得到 `0 attempts: 无原因`。它必须明显短于收尾
/// 预算 `DURABLE_FLUSH_BUDGET`（600 s），收尾期限之前才至少有一次记下原因的尝试。
const PERSIST_BATCH_TIMEOUT: Duration = Duration::from_secs(300);

/// 等待方多久看一眼 worker 还活着没有：worker panic 退出时不会唤醒 `durable`。
const WORKER_CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
struct RootIdentity {
    source_sesno: u32,
    manifest_hash: String,
    geometry_count: usize,
    model_target: Option<ModelTarget>,
}

impl From<&RootReceipt> for RootIdentity {
    fn from(receipt: &RootReceipt) -> Self {
        Self {
            source_sesno: receipt.source_sesno,
            manifest_hash: receipt.manifest_hash.clone(),
            geometry_count: receipt.geometry_count,
            model_target: receipt.model_target.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingStatus {
    Pending,
    Persisting,
    Retryable,
    Blocked,
}

#[derive(Debug, Clone)]
struct PendingRoot {
    root: RefNo,
    identity: RootIdentity,
    attempts: u32,
    next_retry_at: Instant,
    status: PendingStatus,
    first_pending_at: Instant,
    last_error: Option<String>,
    submission_epoch: u64,
}

#[derive(Debug)]
struct State {
    accepting: bool,
    pending: BTreeMap<(u32, i64), PendingRoot>,
    /// 轮转调度游标：上一批刷过的 `dbnum`，避免小库号积压饿死大库号。
    last_flushed_dbnum: Option<u32>,
    superseded_submissions: u64,
    stale_jobs_dropped: u64,
    last_success_at: Option<String>,
    last_error: Option<String>,
    next_submission_epoch: u64,
    worker_restarts: u64,
    persist_attempts: u64,
    persist_retries: u64,
    blocked_transitions: u64,
    ack_mismatches: u64,
    last_attempt_at: Option<String>,
    /// 本进程起以来 durable 档真写进介质的行账，逐批累加（[`DurableBatchResult::rows`]）。
    rows_upserted: u64,
    rows_removed: u64,
    receipts_written: u64,
    commits: u64,
    room_edges_written: u64,
    /// 至今提交过的最大一笔事务字节数（取最大值，不累加）。
    max_transaction_bytes: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            accepting: true,
            pending: BTreeMap::new(),
            last_flushed_dbnum: None,
            superseded_submissions: 0,
            stale_jobs_dropped: 0,
            last_success_at: None,
            last_error: None,
            next_submission_epoch: 0,
            worker_restarts: 0,
            persist_attempts: 0,
            persist_retries: 0,
            blocked_transitions: 0,
            ack_mismatches: 0,
            last_attempt_at: None,
            rows_upserted: 0,
            rows_removed: 0,
            receipts_written: 0,
            commits: 0,
            room_edges_written: 0,
            max_transaction_bytes: 0,
        }
    }
}

type PortFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

trait PersistencePort: Send + Sync {
    fn persist<'a>(
        &'a self,
        store: &'static ModelMemoryStore,
        dbnum: u32,
        roots: Vec<RefNo>,
    ) -> PortFuture<'a, DurableBatchResult>;
}

#[derive(Debug, Default)]
struct DurableBatchResult {
    acknowledged: Vec<ExactAckCandidate>,
    failures: Vec<RootPersistFailure>,
    /// 这一批真写进介质的行账。`None` = 没走到写库那一步（根都被剔出去了 / 房间算不出来），
    /// 与「写了 0 行」不是一回事。
    rows: Option<PersistedRows>,
    room_edges: usize,
    max_transaction_bytes: usize,
}

struct ProcessPersistence;

impl PersistencePort for ProcessPersistence {
    fn persist<'a>(
        &'a self,
        store: &'static ModelMemoryStore,
        dbnum: u32,
        roots: Vec<RefNo>,
    ) -> PortFuture<'a, DurableBatchResult> {
        Box::pin(async move {
            let (invalid, roots): (Vec<_>, Vec<_>) =
                roots.into_iter().partition(|root| root.dbno() == 0);
            let mut deterministic_failures = invalid
                .into_iter()
                .map(|root| RootPersistFailure {
                    root,
                    kind: PersistFailureKind::Blocked,
                    error: format!("invalid root {root}: dbnum decodes to zero"),
                })
                .collect::<Vec<_>>();
            if roots.is_empty() {
                return DurableBatchResult {
                    failures: deterministic_failures,
                    ..Default::default()
                };
            }
            let rooms = match frozen_room_calculator() {
                Ok(rooms) => rooms,
                Err(error) => {
                    let error = format!("room calculator unavailable for this task: {error:#}");
                    deterministic_failures.extend(roots.into_iter().map(|root| {
                        RootPersistFailure {
                            root,
                            kind: PersistFailureKind::Blocked,
                            error: error.clone(),
                        }
                    }));
                    return DurableBatchResult {
                        failures: deterministic_failures,
                        ..Default::default()
                    };
                }
            };
            match persist_roots_batched_unacked(
                PersistTarget::process(),
                store,
                dbnum,
                &roots,
                rooms.as_ref(),
            )
            .await
            {
                Ok(report) => {
                    // 房间边是 bake 时带来的还是这里现算的（B/T4）：稳态下 recomputed 应为 0，
                    // 这行原先是 `log::info!` 且只在 `room_carried + room_recomputed > 0` 时打。
                    // 终端日志器只收 Warn 以上（`lib.rs` 的 `CombinedLogger`），info 只进另一个
                    // 多少行无处可查。改成 `println!`、且只要走到写库就打，与兄弟两行
                    // （`[model-write-behind] … memory=ready durable=pending` 与 `[model-persist]`）
                    let rows = report.rows.as_ref();
                    println!(
                        "[model-write-behind] dbnum={dbnum} flushed roots={} rows={} removed={} receipts={} commits={} room_edges={} room_carried={} room_recomputed={} max_transaction_bytes={}",
                        report.acknowledged.len(),
                        rows.map_or(0, |rows| rows.upserted),
                        rows.map_or(0, |rows| rows.removed),
                        rows.map_or(0, |rows| rows.receipts),
                        rows.map_or(0, |rows| rows.commits),
                        report.room_edges,
                        report.room_carried,
                        report.room_recomputed,
                        report.max_transaction_bytes
                    );
                    deterministic_failures.extend(report.failures);
                    DurableBatchResult {
                        acknowledged: report.acknowledged,
                        failures: deterministic_failures,
                        rows: report.rows,
                        room_edges: report.room_edges,
                        max_transaction_bytes: report.max_transaction_bytes,
                    }
                }
                Err(error) => {
                    let error = format!("{error:#}");
                    deterministic_failures.extend(roots.into_iter().map(|root| {
                        RootPersistFailure {
                            root,
                            kind: PersistFailureKind::Retryable,
                            error: error.clone(),
                        }
                    }));
                    DurableBatchResult {
                        failures: deterministic_failures,
                        ..Default::default()
                    }
                }
            }
        })
    }
}

struct ModelWriteBehind {
    state: Mutex<State>,
    /// 叫醒 worker 的：`notify_one`，有活了。
    notify: tokio::sync::Notify,
    /// 叫醒等刷盘的任务的：`notify_waiters`，每次根的状态迁移（ACK / Retryable / Blocked /
    /// 放弃）之后广播一次。跟 `notify` 分开——`notify_one` 只叫一个，混在一起会把 worker 的
    durable: tokio::sync::Notify,
    worker: Mutex<Option<tokio::task::JoinHandle<()>>>,
    store: &'static ModelMemoryStore,
    persistence: Arc<dyn PersistencePort>,
}

impl ModelWriteBehind {
    fn new(store: &'static ModelMemoryStore, persistence: Arc<dyn PersistencePort>) -> Self {
        Self {
            state: Mutex::new(State::default()),
            notify: tokio::sync::Notify::new(),
            durable: tokio::sync::Notify::new(),
            worker: Mutex::new(None),
            store,
            persistence,
        }
    }

    fn global() -> &'static Self {
        static CONTROLLER: OnceLock<ModelWriteBehind> = OnceLock::new();
        CONTROLLER.get_or_init(|| {
            ModelWriteBehind::new(ModelMemoryStore::global(), Arc::new(ProcessPersistence))
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ensure_worker(&'static self) -> anyhow::Result<()> {
        let mut slot = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.as_ref().is_some_and(|worker| !worker.is_finished()) {
            return Ok(());
        }
        anyhow::ensure!(
            self.state().accepting,
            "model write-behind is shutting down"
        );
        {
            let mut state = self.state();
            if slot.is_some() {
                state.worker_restarts = state.worker_restarts.saturating_add(1);
                for root in state.pending.values_mut() {
                    if root.status == PendingStatus::Persisting {
                        root.status = PendingStatus::Pending;
                        root.next_retry_at = Instant::now();
                    }
                }
            }
        }
        *slot = Some(tokio::spawn(worker_loop(self)));
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryReady {
    pub roots: Vec<RefNo>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BlockedRootSample {
    pub root: String,
    pub error: String,
}

/// `/health` 上的 write-behind 账。只有根级账：水位不在这里（任务收尾那一笔盖，
/// `/dbnums` 读镜像），原先的 `settlements` / `durable_target_by_dbnum` /
/// `settlement_state_by_dbnum` / `memory_target_by_dbnum` 四格随 `settle` 退役。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WriteBehindSnapshot {
    pub accepting: bool,
    pub worker_alive: bool,
    pub worker_restarts: u64,
    pub persist_attempts: u64,
    pub persist_retries: u64,
    pub blocked_transitions: u64,
    pub ack_mismatches: u64,
    pub last_attempt_at: Option<String>,
    pub pending_unique_roots: usize,
    pub pending_geometries: usize,
    pub pending_dbnums: usize,
    pub in_flight_roots: usize,
    pub retrying_roots: usize,
    pub blocked_roots: usize,
    pub superseded_submissions: u64,
    pub stale_jobs_dropped: u64,
    pub oldest_pending_ms: Option<u64>,
    pub last_success_at: Option<String>,
    pub last_error: Option<String>,
    pub blocked_samples: Vec<BlockedRootSample>,
    /// d-149 按根数的 overlay 闸：上限（0 = 不限）、进程起来以来累计逐出的根数。现值用同一节点上的
    pub overlay_root_limit: usize,
    pub overlay_evicted_total: u64,
    /// d-149 元素缓存的元素数上限（0 = 不限；`model_element_cache=false` 时无意义）。
    pub element_cache_max_entries: usize,
    /// durable 档写进介质的行账，本进程起累计。前面那几格数的都是**根**；换装复验要的是
    pub rows_upserted: u64,
    pub rows_removed: u64,
    pub receipts_written: u64,
    pub commits: u64,
    pub room_edges_written: u64,
    pub max_transaction_bytes: usize,
}

pub fn snapshot() -> WriteBehindSnapshot {
    let controller = ModelWriteBehind::global();
    snapshot_for(controller)
}

fn snapshot_for(controller: &ModelWriteBehind) -> WriteBehindSnapshot {
    let now = Instant::now();
    let worker_alive = controller
        .worker
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|worker| !worker.is_finished());
    let state = controller.state();
    let blocked_samples = state
        .pending
        .values()
        .filter(|root| root.status == PendingStatus::Blocked)
        .filter_map(|root| {
            Some(BlockedRootSample {
                root: root.root.to_string(),
                error: root.last_error.clone()?,
            })
        })
        .take(BLOCKED_SAMPLE_LIMIT)
        .collect();
    let mut pending_dbnums = BTreeSet::new();
    let mut pending_geometries = 0usize;
    for root in state.pending.values() {
        pending_dbnums.insert(root.root.dbno());
        pending_geometries = pending_geometries.saturating_add(root.identity.geometry_count);
    }
    WriteBehindSnapshot {
        accepting: state.accepting,
        worker_alive,
        worker_restarts: state.worker_restarts,
        persist_attempts: state.persist_attempts,
        persist_retries: state.persist_retries,
        blocked_transitions: state.blocked_transitions,
        ack_mismatches: state.ack_mismatches,
        last_attempt_at: state.last_attempt_at.clone(),
        pending_unique_roots: state.pending.len(),
        pending_geometries,
        pending_dbnums: pending_dbnums.len(),
        in_flight_roots: state
            .pending
            .values()
            .filter(|root| root.status == PendingStatus::Persisting)
            .count(),
        retrying_roots: state
            .pending
            .values()
            .filter(|root| root.status == PendingStatus::Retryable)
            .count(),
        blocked_roots: state
            .pending
            .values()
            .filter(|root| root.status == PendingStatus::Blocked)
            .count(),
        superseded_submissions: state.superseded_submissions,
        stale_jobs_dropped: state.stale_jobs_dropped,
        oldest_pending_ms: state
            .pending
            .values()
            .map(|root| {
                now.saturating_duration_since(root.first_pending_at)
                    .as_millis() as u64
            })
            .max(),
        last_success_at: state.last_success_at.clone(),
        last_error: state.last_error.clone(),
        blocked_samples,
        overlay_root_limit: crate::options::model_overlay_max_roots(),
        overlay_evicted_total: controller.store.overlay_evictions_total(),
        element_cache_max_entries: crate::options::model_element_cache_max_entries(),
        rows_upserted: state.rows_upserted,
        rows_removed: state.rows_removed,
        receipts_written: state.receipts_written,
        commits: state.commits,
        room_edges_written: state.room_edges_written,
        max_transaction_bytes: state.max_transaction_bytes,
    }
}

/// 一个库此刻还压在队列里的根（在飞的、待重试的、被判死的都算）。给一次性工具用
pub(crate) fn pending_roots(dbnum: u32) -> Vec<RefNo> {
    ModelWriteBehind::global()
        .state()
        .pending
        .values()
        .filter(|root| root.root.dbno() == dbnum)
        .map(|root| root.root)
        .collect()
}

/// 任务等本批根刷盘的预算（ADR-076 增量路计划 D2）。两项都是常量，不进配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushBudget {
    /// 一根最多试几次：`attempts` 到这个数就归 `exhausted`，不再等它的下一次退避。
    pub max_attempts_per_root: u32,
    /// 整批的期限：到点把还在 pending 的全部归 `exhausted`——worker 卡死时别让任务永远挂着。
    pub deadline: Duration,
}

/// [`await_roots_durable`] 的判决：点名的每一根恰好落在三格之一。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RootsFlushOutcome {
    /// 拿到 durable ACK 的——或本来就不在队列里的（非持久档从不登记）。
    pub acked: Vec<RefNo>,
    /// 判死的：确定性失败，等下去也不会好。
    pub blocked: Vec<(RefNo, String)>,
    /// Retryable 次数用尽、或到期限还没 ACK 的。
    pub exhausted: Vec<(RefNo, String)>,
}

impl RootsFlushOutcome {
    /// 一根都没放弃：收尾那一笔可以盖 `model_sesno`。
    /// 理由见 `batch_worker::batch_round_complete` 的空集真那一段。
    pub(crate) fn all_acked(&self) -> bool {
        self.blocked.is_empty() && self.exhausted.is_empty()
    }

    /// 要放弃的那批（`blocked ∪ exhausted`），交给 [`abandon_roots`] 与投影逐出。
    pub(crate) fn abandoned(&self) -> Vec<RefNo> {
        self.blocked
            .iter()
            .chain(self.exhausted.iter())
            .map(|(root, _)| *root)
            .collect()
    }
}

/// 等**点名的这批根**拿到 durable ACK（ADR-076 增量路计划 D1）。
/// `Blocked` 立刻归 `blocked`，不等期限；`attempts >= max_attempts_per_root` 归 `exhausted`；
/// 回执只是判决，不改队列：把 `blocked ∪ exhausted` 摘掉是调用方的事（[`abandon_roots`]）。
pub(crate) async fn await_roots_durable(
    dbnum: u32,
    roots: &[RefNo],
    budget: FlushBudget,
) -> RootsFlushOutcome {
    await_roots_durable_with_progress(dbnum, roots, budget, |_, _| {}).await
}

/// 按库分组等待按需生成的根（连同其 `room_relate` 边）在持久层落定，供 `POST /api/v1/model/generate`
/// 在返回 200 前完成房间边落库。预算超时不放弃根，后台 worker 继续按原有节奏重试。
pub async fn flush_roots(
    roots: &[RefNo],
    budget: FlushBudget,
) -> BTreeMap<u32, RootsFlushOutcome> {
    let mut outcomes = BTreeMap::new();
    if !crate::options::store_mode().is_durable() || roots.is_empty() {
        return outcomes;
    }
    let mut by_dbnum: BTreeMap<u32, Vec<RefNo>> = BTreeMap::new();
    for root in roots {
        if root.dbno() != 0 {
            by_dbnum.entry(root.dbno()).or_default().push(*root);
        }
    }
    for (dbnum, group) in by_dbnum {
        outcomes.insert(dbnum, await_roots_durable(dbnum, &group, budget).await);
    }
    outcomes
}

/// 大工作单生成得比写库快时，在生成组之间等后台腾出容量。只看本次重生成的根，
/// 不改队列、重试次数或落盘判决。最终仍由任务收尾检查全部回执。
#[derive(Default)]
pub(crate) struct GenerationPressure {
    roots: BTreeSet<(u32, i64)>,
    timed_out: bool,
    pub(crate) waited: Duration,
}

pub(crate) const GENERATION_BACKLOG: usize = 4 * ROOTS_PER_FLUSH;

impl GenerationPressure {
    pub(crate) async fn after_group(&mut self, roots: impl IntoIterator<Item = RefNo>) {
        self.after_group_on(ModelWriteBehind::global(), roots, GENERATION_BACKLOG)
            .await;
    }

    async fn after_group_on(
        &mut self,
        controller: &'static ModelWriteBehind,
        roots: impl IntoIterator<Item = RefNo>,
        limit: usize,
    ) {
        if self.timed_out {
            return;
        }
        self.roots
            .extend(roots.into_iter().map(|root| (root.dbno(), packed_refno(root))));
        let started = Instant::now();
        let deadline = started + PERSIST_BATCH_TIMEOUT;
        while self.roots.len() >= limit {
            let notified = controller.durable.notified();
            {
                let state = controller.state();
                if !state.accepting {
                    return;
                }
                // 已失败或正在重试的根留给最终栅栏，不能在这里等退避期。
                self.roots.retain(|key| {
                    state.pending.get(key).is_some_and(|entry| {
                        entry.attempts == 0
                            && matches!(entry.status, PendingStatus::Pending | PendingStatus::Persisting)
                    })
                });
            }
            if self.roots.len() < limit {
                break;
            }
            if Instant::now() >= deadline {
                // 后台停滞时，同一工作单只等一次超时，后续生成组不再重复等。
                self.timed_out = true;
                log::warn!(
                    "模型生成等待写库满 {PERSIST_BATCH_TIMEOUT:?}，还有 {} 个根，继续生成并在任务收尾核对",
                    self.roots.len()
                );
                break;
            }
            let _ = controller.ensure_worker();
            let waiting = Instant::now();
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(WORKER_CHECK_INTERVAL) => {}
                _ = tokio::time::sleep_until(deadline) => {}
            }
            self.waited += waiting.elapsed();
        }
    }
}

/// 同 [`await_roots_durable`]，每次醒来多喊一声 `on_progress(已 ACK, 共几根)`——给任务登记表
pub(crate) async fn await_roots_durable_with_progress(
    dbnum: u32,
    roots: &[RefNo],
    budget: FlushBudget,
    on_progress: impl FnMut(usize, usize),
) -> RootsFlushOutcome {
    let registered = reconcile_replayed_roots(roots);
    ModelWriteBehind::global()
        .await_roots_after_reconcile(dbnum, roots, budget, on_progress, registered)
        .await
}

/// 把这批根从队列摘掉、不再重试：预算用尽 / 判死后的处置（D3）。
pub(crate) fn abandon_roots(dbnum: u32, roots: &[RefNo]) {
    ModelWriteBehind::global().abandon(dbnum, roots)
}

/// 整库清理的写后台那一关：调用方已经攥着这个库的生成锁。
pub(crate) fn quiesce_dbnum_for_wipe(dbnum: u32) -> Result<QuiescedQueue, WriteBehindInFlight> {
    ModelWriteBehind::global().quiesce_dbnum(dbnum)
}

/// [`quiesce_dbnum_for_wipe`] 摘掉了多少：这个库的条目、顺带摘掉的过期条目。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct QuiescedQueue {
    pub(crate) purged: usize,
    pub(crate) stale: usize,
}

/// [`quiesce_dbnum_for_wipe`] 的回绝：写后台正在写这个库的 `roots` 根。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WriteBehindInFlight {
    pub(crate) dbnum: u32,
    pub(crate) roots: usize,
}

impl std::fmt::Display for WriteBehindInFlight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "dbnum {} 有写后台批次在飞（{} 根正在写）",
            self.dbnum, self.roots
        )
    }
}

impl ModelWriteBehind {
    fn quiesce_dbnum(&self, dbnum: u32) -> Result<QuiescedQueue, WriteBehindInFlight> {
        let current = |root: RefNo| {
            self.store
                .receipt(ProjectionScope::Current, root)
                .as_ref()
                .map(RootIdentity::from)
        };
        let mut state = self.state();
        let in_flight = state
            .pending
            .iter()
            .filter(|((entry_dbnum, _), entry)| {
                *entry_dbnum == dbnum
                    && entry.status == PendingStatus::Persisting
                    && current(entry.root).is_some()
            })
            .count();
        if in_flight > 0 {
            return Err(WriteBehindInFlight {
                dbnum,
                roots: in_flight,
            });
        }
        let mut queued = QuiescedQueue::default();
        state.pending.retain(|(entry_dbnum, _), entry| {
            if *entry_dbnum == dbnum {
                queued.purged += 1;
                false
            } else if current(entry.root).as_ref() != Some(&entry.identity) {
                queued.stale += 1;
                false
            } else {
                true
            }
        });
        drop(state);
        if queued != QuiescedQueue::default() {
            self.durable.notify_waiters();
        }
        Ok(queued)
    }
}

impl ModelWriteBehind {
    async fn await_roots(
        &'static self,
        dbnum: u32,
        roots: &[RefNo],
        budget: FlushBudget,
    ) -> RootsFlushOutcome {
        self.await_roots_reporting(dbnum, roots, budget, |_, _| {})
            .await
    }

    /// 补登记被拒 = write-behind 已停止接收：没进队列、内存回执又确实还没落盘的重放根，不能按
    /// 「不在队列 = 已 ACK」判成落盘——那会让收尾照常盖 `model_sesno`。它们改判 `exhausted`。
    async fn await_roots_after_reconcile(
        &'static self,
        dbnum: u32,
        roots: &[RefNo],
        budget: FlushBudget,
        on_progress: impl FnMut(usize, usize),
        registered: Result<(), OverlayRejected>,
    ) -> RootsFlushOutcome {
        let mut outcome = self
            .await_roots_reporting(dbnum, roots, budget, on_progress)
            .await;
        if registered.is_err() {
            let (unpersisted, acked): (Vec<_>, Vec<_>) = std::mem::take(&mut outcome.acked)
                .into_iter()
                .partition(|root| self.store.root_needs_persist(*root));
            outcome.acked = acked;
            if !unpersisted.is_empty() {
                eprintln!(
                    "模型写后台已停止接收：dbnum={dbnum} 有 {} 个重放根补登记被拒、尚未落盘，按未确认处理",
                    unpersisted.len()
                );
            }
            outcome
                .exhausted
                .extend(unpersisted.into_iter().map(|root| {
                    (
                        root,
                        "model write-behind stopped accepting before this replayed root was \
                         re-registered"
                            .to_owned(),
                    )
                }));
        }
        outcome
    }

    async fn await_roots_reporting(
        &'static self,
        dbnum: u32,
        roots: &[RefNo],
        budget: FlushBudget,
        mut on_progress: impl FnMut(usize, usize),
    ) -> RootsFlushOutcome {
        let deadline = Instant::now() + budget.deadline;
        let named = roots
            .iter()
            .map(|root| (packed_refno(*root), *root))
            .collect::<BTreeMap<_, _>>();
        loop {
            // 先登记再判：`Notified` 一造出来就收得到 `notify_waiters`，判与等之间的迁移丢不掉。
            let woken = self.durable.notified();
            let (outcome, still_waiting) = self.judge_roots(dbnum, &named, budget, deadline);
            on_progress(outcome.acked.len(), named.len());
            if !still_waiting {
                return outcome;
            }
            // worker 中途 panic 退出时没人唤醒 `durable`，在写的根停在 `Persisting`，只有等待方能把它
            // 拉起来（`ensure_worker` 顺带把这些根放回 `Pending`）。
            let _ = self.ensure_worker();
            tokio::select! {
                _ = woken => {}
                _ = tokio::time::sleep(WORKER_CHECK_INTERVAL) => {}
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    /// 对点名的根各判一格；`true` = 还有根既没 ACK 也没到放弃的条件，得接着等。
    fn judge_roots(
        &self,
        dbnum: u32,
        named: &BTreeMap<i64, RefNo>,
        budget: FlushBudget,
        deadline: Instant,
    ) -> (RootsFlushOutcome, bool) {
        let now = Instant::now();
        let state = self.state();
        let mut outcome = RootsFlushOutcome::default();
        let mut still_waiting = false;
        for (packed, root) in named {
            let Some(entry) = state.pending.get(&(dbnum, *packed)) else {
                outcome.acked.push(*root);
                continue;
            };
            let last_error = || entry.last_error.clone().unwrap_or_else(|| "无原因".into());
            if entry.status == PendingStatus::Blocked {
                outcome.blocked.push((*root, last_error()));
            } else if entry.attempts >= budget.max_attempts_per_root {
                outcome.exhausted.push((
                    *root,
                    format!("{} attempts used up: {}", entry.attempts, last_error()),
                ));
            } else if !state.accepting {
                outcome
                    .exhausted
                    .push((*root, "model write-behind is shutting down".to_owned()));
            } else if now >= deadline {
                outcome.exhausted.push((
                    *root,
                    format!(
                        "still not durable after {:?} ({} attempts) [status={:?}]: {}",
                        budget.deadline,
                        entry.attempts,
                        entry.status,
                        last_error()
                    ),
                ));
            } else {
                still_waiting = true;
            }
        }
        (outcome, still_waiting)
    }

    fn abandon(&self, dbnum: u32, roots: &[RefNo]) {
        let mut state = self.state();
        for root in roots {
            state.pending.remove(&(dbnum, packed_refno(*root)));
        }
        drop(state);
        self.durable.notify_waiters();
    }
}

/// Atomically publish a current projection cohort to memory and register every
/// root receipt with the process-local durability state machine.
pub(crate) fn publish(commits: Vec<ProjectionCommit>) -> Result<MemoryReady, OverlayRejected> {
    if !crate::options::store_mode().is_durable() {
        let roots = ModelMemoryStore::global()
            .try_commit_current(commits)
            .into_iter()
            .map(|(root, _)| root)
            .collect();
        return Ok(MemoryReady { roots });
    }
    ModelWriteBehind::global().publish_commits(commits)
}

/// 幂等重放闸（`RepublishGate::SkipAlreadyAtTarget`）跳过 `publish` 的根：内存回执已在 `T`，
/// 若已拿到匹配的 durable ACK 则不动；若仍待落盘（[`ModelMemoryStore::root_needs_persist`]），
/// 补登记进 write-behind 队列并叫醒 worker，防止 `await_roots_durable` 因队列缺席而假阳性判 `acked`。
pub(crate) fn reconcile_replayed_roots(roots: &[RefNo]) -> Result<(), OverlayRejected> {
    if !crate::options::store_mode().is_durable() {
        return Ok(());
    }
    ModelWriteBehind::global().reconcile_roots_if_unacked(roots)
}

impl ModelWriteBehind {
    fn reconcile_roots_if_unacked(&'static self, roots: &[RefNo]) -> Result<(), OverlayRejected> {
        let unacked: Vec<(RefNo, RootReceipt)> = roots
            .iter()
            .copied()
            .filter(|root| self.store.root_needs_persist(*root))
            .filter_map(|root| {
                self.store
                    .receipt(ProjectionScope::Current, root)
                    .map(|receipt| (root, receipt))
            })
            .collect();
        if unacked.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let mut state = self.state();
        if !state.accepting {
            return Err(OverlayRejected);
        }
        for (root, receipt) in unacked {
            let identity = RootIdentity::from(&receipt);
            let key = (root.dbno(), packed_refno(root));
            let rearm = match same_identity_status(&state, key, &identity) {
                Some(
                    PendingStatus::Pending | PendingStatus::Persisting | PendingStatus::Blocked,
                ) => None,
                _ => Some(allocate_submission_epoch(&mut state)),
            };
            upsert_pending(&mut state, root.dbno(), root, identity, now, rearm);
        }
        drop(state);
        let _ = self.ensure_worker();
        self.notify.notify_one();
        Ok(())
    }
    fn publish_commits(
        &'static self,
        commits: Vec<ProjectionCommit>,
    ) -> Result<MemoryReady, OverlayRejected> {
        let now = Instant::now();
        let mut state = self.state();
        if !state.accepting {
            return Err(OverlayRejected);
        }
        // 登记的 durable 身份必须是存储**实际盖下**的那份回执：`Partial` 提交的
        let receipts = self
            .store
            .try_commit_current(commits)
            .into_iter()
            .map(|(root, receipt)| (packed_refno(root), (root, receipt)))
            .collect::<BTreeMap<_, _>>();
        for (root, receipt) in receipts.values() {
            let identity = RootIdentity::from(receipt);
            let key = (root.dbno(), packed_refno(*root));
            // 同一份回执再发布：不作废在写的那批，也不抹掉退避中的次数和原因，否则在写的回执
            // 永远被当成过期丢掉，期限到了只剩 `0 attempts: 无原因`。`Blocked` 照旧重新计数。
            let rearm = match same_identity_status(&state, key, &identity) {
                Some(
                    PendingStatus::Pending
                    | PendingStatus::Persisting
                    | PendingStatus::Retryable,
                ) => None,
                _ => Some(allocate_submission_epoch(&mut state)),
            };
            upsert_pending(&mut state, root.dbno(), *root, identity, now, rearm);
        }
        drop(state);
        // d-149：刚发布的这批根还没 ACK、不在候选里；被挤出去的是更早已落盘的根。
        enforce_overlay_root_limit(self.store, "publish");
        let _ = self.ensure_worker();
        self.notify.notify_one();
        Ok(MemoryReady {
            roots: receipts.into_values().map(|(root, _)| root).collect(),
        })
    }
}

/// 按根数上限收 overlay（d-149，`model_overlay_max_roots`）。只在 durable 介质下、上限 > 0 时动：
/// 嵌入 kv-mem 时 overlay 就是唯一一份，没有可回退的冷读。两处调：发布之后（挤出更早落盘的根）、
fn enforce_overlay_root_limit(store: &ModelMemoryStore, moment: &str) {
    let limit = crate::options::model_overlay_max_roots();
    if limit == 0 || !crate::options::store_mode().is_durable() {
        return;
    }
    // 房间开关从 options 读、传进去（store 对配置无知）：开着时 ACK 没带房间代号的根不逐（d-149 补丁 D7）。
    let started_at = std::time::Instant::now();
    let outcome = store.enforce_root_limit(limit, crate::options::room_membership());
    if outcome.evicted > 0 {
        println!(
            "模型投影 overlay 按根数上限收回（{moment}）：{} → {} 根，上限 {}，逐出 {}，耗时 {}ms{}",
            outcome.resident_before,
            outcome.resident_after,
            outcome.limit,
            outcome.evicted,
            started_at.elapsed().as_millis(),
            if outcome.still_over_limit() {
                "；剩下的都还没落盘，先留着"
            } else {
                ""
            }
        );
    }
}

impl ModelWriteBehind {
    fn stop_now(&self) {
        self.state().accepting = false;
        self.notify.notify_waiters();
        self.durable.notify_waiters();
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            worker.abort();
        }
    }
}

async fn worker_loop(controller: &'static ModelWriteBehind) {
    loop {
        if !controller.state().accepting {
            return;
        }
        if let Some((dbnum, roots)) = take_due_roots(controller) {
            persist_batch(controller, dbnum, roots).await;
            continue;
        }
        tokio::select! {
            _ = controller.notify.notified() => {},
            _ = tokio::time::sleep(POLL_INTERVAL) => {},
        }
    }
}

fn next_due_dbnum(state: &State, now: Instant) -> Option<u32> {
    let is_due = |root: &PendingRoot| {
        root.status != PendingStatus::Persisting && root.next_retry_at <= now
    };
    if let Some(last) = state.last_flushed_dbnum {
        if let Some(next_db) = last.checked_add(1) {
            if let Some(root) = state
                .pending
                .range((next_db, i64::MIN)..)
                .map(|(_, root)| root)
                .find(|root| is_due(root))
            {
                return Some(root.root.dbno());
            }
        }
        return state
            .pending
            .range(..=(last, i64::MAX))
            .map(|(_, root)| root)
            .find(|root| is_due(root))
            .map(|root| root.root.dbno());
    }
    state
        .pending
        .values()
        .find(|root| is_due(root))
        .map(|root| root.root.dbno())
}

fn take_due_roots(controller: &ModelWriteBehind) -> Option<(u32, Vec<PersistJob>)> {
    let now = Instant::now();
    let mut state = controller.state();
    // 到点就试，`Blocked` 也一样：它的到点在 [`BLOCKED_RETRY`] 之后，不是永不。
    let dbnum = next_due_dbnum(&state, now)?;
    state.last_flushed_dbnum = Some(dbnum);
    let mut roots = Vec::new();
    let mut batch_geometries = 0usize;
    for (_, root) in state
        .pending
        .range_mut((dbnum, i64::MIN)..=(dbnum, i64::MAX))
    {
        if root.status == PendingStatus::Persisting || root.next_retry_at > now {
            continue;
        }
        let geom_weight = root.identity.geometry_count.max(1);
        if !roots.is_empty()
            && (roots.len() >= ROOTS_PER_FLUSH
                || batch_geometries.saturating_add(geom_weight) > GEOMETRIES_PER_FLUSH)
        {
            break;
        }
        root.status = PendingStatus::Persisting;
        batch_geometries = batch_geometries.saturating_add(geom_weight);
        roots.push(PersistJob {
            root: root.root,
            identity: root.identity.clone(),
            submission_epoch: root.submission_epoch,
        });
    }
    if roots.is_empty() {
        return None;
    }
    Some((dbnum, roots))
}

#[derive(Debug, Clone)]
struct PersistJob {
    root: RefNo,
    identity: RootIdentity,
    submission_epoch: u64,
}

async fn persist_batch(controller: &ModelWriteBehind, dbnum: u32, jobs: Vec<PersistJob>) {
    let roots = jobs.iter().map(|job| job.root).collect::<Vec<_>>();
    {
        let mut state = controller.state();
        state.persist_attempts = state.persist_attempts.saturating_add(jobs.len() as u64);
        state.last_attempt_at = Some(chrono::Utc::now().to_rfc3339());
    }
    let outcome = {
        use tracing::Instrument;
        let span = tracing::info_span!(
            "write_behind.persist_batch",
            dbnum,
            roots = jobs.len()
        );
        let persisted = controller
            .persistence
            .persist(controller.store, dbnum, roots.clone())
            .instrument(span);
        match tokio::time::timeout(PERSIST_BATCH_TIMEOUT, persisted).await {
            Ok(outcome) => outcome,
            Err(_) => persist_batch_timed_out(dbnum, &roots),
        }
    };
    // 行账先收进来再动队列：`acknowledged` / `failures` 下面就被 `into_iter` 吃掉了。
    // 没走到写库那一步（`rows` 是 `None`）就一格都不动——那与「写了 0 行」不是一回事。
    if let Some(rows) = outcome.rows {
        let mut state = controller.state();
        state.rows_upserted = state.rows_upserted.saturating_add(rows.upserted as u64);
        state.rows_removed = state.rows_removed.saturating_add(rows.removed as u64);
        state.receipts_written = state.receipts_written.saturating_add(rows.receipts as u64);
        state.commits = state.commits.saturating_add(rows.commits as u64);
        state.room_edges_written = state
            .room_edges_written
            .saturating_add(outcome.room_edges as u64);
        state.max_transaction_bytes = state
            .max_transaction_bytes
            .max(outcome.max_transaction_bytes);
    }
    let acknowledgements = outcome
        .acknowledged
        .into_iter()
        .map(|candidate| (packed_refno(candidate.root), candidate))
        .collect::<BTreeMap<_, _>>();
    let failures = outcome
        .failures
        .into_iter()
        .map(|failure| (packed_refno(failure.root), failure))
        .collect::<BTreeMap<_, _>>();
    let now = Instant::now();
    let mut state = controller.state();
    for job in jobs {
        let root = job.root;
        let key = (dbnum, packed_refno(root));
        let current = controller
            .store
            .receipt(ProjectionScope::Current, root)
            .as_ref()
            .map(RootIdentity::from);
        let Some(entry) = state.pending.get(&key) else {
            continue;
        };
        if entry.submission_epoch != job.submission_epoch || entry.identity != job.identity {
            state.stale_jobs_dropped += 1;
            continue;
        }
        if current.as_ref() != Some(&job.identity) {
            // 条目还是这一批取走的那份，回执却退役了或换了（按需删除不碰写后台队列）：没有能写的了，出队。
            state.stale_jobs_dropped += 1;
            state.pending.remove(&key);
            continue;
        }
        if let Some(candidate) = acknowledgements.get(&packed_refno(root)) {
            if controller.store.record_publication_ack(
                ProjectionScope::Current,
                root,
                candidate.ack.clone(),
            ) {
                state.pending.remove(&key);
                state.last_success_at = Some(chrono::Utc::now().to_rfc3339());
                continue;
            }
            state.ack_mismatches = state.ack_mismatches.saturating_add(1);
        }
        let failure = failures.get(&packed_refno(root));
        let kind = failure.map_or(PersistFailureKind::Retryable, |failure| failure.kind);
        let error = failure
            .map(|failure| failure.error.clone())
            .unwrap_or_else(|| "durable ACK did not match the current root receipt".to_owned());
        let blocked = kind == PersistFailureKind::Blocked;
        if blocked {
            state.blocked_transitions = state.blocked_transitions.saturating_add(1);
        } else {
            state.persist_retries = state.persist_retries.saturating_add(1);
        }
        if let Some(entry) = state.pending.get_mut(&key) {
            entry.attempts = entry.attempts.saturating_add(1);
            entry.status = if blocked {
                PendingStatus::Blocked
            } else {
                PendingStatus::Retryable
            };
            entry.next_retry_at = if blocked {
                now + BLOCKED_RETRY
            } else {
                now + retry_delay(entry.attempts)
            };
            entry.last_error = Some(error.clone());
        }
        state.last_error = Some(error);
    }
    drop(state);
    // d-149：这一批刚记下 durable ACK 的根成了可逐出候选，上限之上的这时才收得动。
    enforce_overlay_root_limit(controller.store, "durable-ack");
    controller.notify.notify_one();
    controller.durable.notify_waiters();
}

/// 整批写库超过 [`PERSIST_BATCH_TIMEOUT`]：整批记成可重试失败，走和写库报错同一条记账路（次数 +1、
/// 原因落到每个根上、按 [`retry_delay`] 退避）。被丢掉的那次写入可能还在服务端执行，重试撞上它只会
/// 是写冲突；模型行按根幂等，冲突由逐笔重试吸收。
fn persist_batch_timed_out(dbnum: u32, roots: &[RefNo]) -> DurableBatchResult {
    let error = format!(
        "persist batch did not finish within {PERSIST_BATCH_TIMEOUT:?} (dbnum={dbnum}, roots={})",
        roots.len()
    );
    log::warn!("model write-behind: {error}");
    DurableBatchResult {
        failures: roots
            .iter()
            .map(|&root| RootPersistFailure {
                root,
                kind: PersistFailureKind::Retryable,
                error: error.clone(),
            })
            .collect(),
        ..Default::default()
    }
}

fn allocate_submission_epoch(state: &mut State) -> u64 {
    state.next_submission_epoch = state.next_submission_epoch.wrapping_add(1).max(1);
    state.next_submission_epoch
}

/// 没有条目、或条目登记的已不是这份 identity 时为 `None`。
fn same_identity_status(
    state: &State,
    key: (u32, i64),
    identity: &RootIdentity,
) -> Option<PendingStatus> {
    state
        .pending
        .get(&key)
        .filter(|entry| entry.identity == *identity)
        .map(|entry| entry.status)
}

fn upsert_pending(
    state: &mut State,
    dbnum: u32,
    root: RefNo,
    identity: RootIdentity,
    now: Instant,
    submission_epoch: Option<u64>,
) {
    let key = (dbnum, packed_refno(root));
    match state.pending.get_mut(&key) {
        Some(entry) if entry.identity == identity => {
            if let Some(submission_epoch) = submission_epoch {
                entry.submission_epoch = submission_epoch;
                entry.attempts = 0;
                entry.status = PendingStatus::Pending;
                entry.next_retry_at = now;
                entry.last_error = None;
            } else if entry.status == PendingStatus::Retryable {
                entry.next_retry_at = now;
            }
            return;
        }
        Some(_) => state.superseded_submissions += 1,
        None => {}
    }
    let submission_epoch = submission_epoch.unwrap_or_else(|| allocate_submission_epoch(state));
    state.pending.insert(
        key,
        PendingRoot {
            root,
            identity,
            attempts: 0,
            next_retry_at: now,
            status: PendingStatus::Pending,
            first_pending_at: now,
            last_error: None,
            submission_epoch,
        },
    );
}

fn retry_delay(attempts: u32) -> Duration {
    Duration::from_secs(1u64 << attempts.min(5))
}

#[derive(Debug, Clone, Copy)]
pub struct DurableFlush {
    pub medium: PersistMedium,
    pub roots: usize,
    pub waited: Duration,
}

pub async fn wait_until_model_rows_are_durable(
    dbnum: u32,
    timeout: Duration,
) -> anyhow::Result<DurableFlush> {
    let started = Instant::now();
    let medium = PersistTarget::process().medium();
    if !crate::options::store_mode().is_durable() {
        let rows = persist_dbnum(dbnum).await?;
        return Ok(DurableFlush {
            medium,
            roots: rows.commits,
            waited: started.elapsed(),
        });
    }
    let roots = pending_roots(dbnum);
    let outcome = await_roots_durable(
        dbnum,
        &roots,
        FlushBudget {
            max_attempts_per_root: u32::MAX,
            deadline: timeout,
        },
    )
    .await;
    if !outcome.blocked.is_empty() {
        anyhow::bail!(
            "dbnum {dbnum} 有 {} 根被 write-behind 判死：{}",
            outcome.blocked.len(),
            outcome
                .blocked
                .iter()
                .map(|(root, error)| format!("{root} {error}"))
                .collect::<Vec<_>>()
                .join("；")
        );
    }
    anyhow::ensure!(
        outcome.exhausted.is_empty(),
        "等 dbnum {dbnum} 的模型行落库超过 {timeout:?}，还剩 {} 根",
        outcome.exhausted.len()
    );
    Ok(DurableFlush {
        medium,
        roots: roots.len(),
        waited: started.elapsed(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ScriptedPersistence {
        outcomes: Mutex<VecDeque<DurableBatchResult>>,
        calls: AtomicUsize,
    }

    struct BlockingFirstPersistence {
        outcomes: Mutex<VecDeque<DurableBatchResult>>,
        calls: AtomicUsize,
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl PersistencePort for BlockingFirstPersistence {
        fn persist<'a>(
            &'a self,
            _store: &'static ModelMemoryStore,
            _dbnum: u32,
            _roots: Vec<RefNo>,
        ) -> PortFuture<'a, DurableBatchResult> {
            Box::pin(async move {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    self.started.notify_waiters();
                    self.release.notified().await;
                }
                self.outcomes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front()
                    .unwrap_or_default()
            })
        }
    }

    struct PanickingPersistence {
        calls: AtomicUsize,
        root: RefNo,
    }

    impl PersistencePort for PanickingPersistence {
        fn persist<'a>(
            &'a self,
            _store: &'static ModelMemoryStore,
            _dbnum: u32,
            _roots: Vec<RefNo>,
        ) -> PortFuture<'a, DurableBatchResult> {
            Box::pin(async move {
                if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    panic!("scripted persistence panic");
                }
                DurableBatchResult { acknowledged: vec![ack(self.root, "panic")],..Default::default() }
            })
        }
    }

    impl ScriptedPersistence {
        fn new(outcomes: Vec<DurableBatchResult>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into()),
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl PersistencePort for ScriptedPersistence {
        fn persist<'a>(
            &'a self,
            _store: &'static ModelMemoryStore,
            _dbnum: u32,
            _roots: Vec<RefNo>,
        ) -> PortFuture<'a, DurableBatchResult> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.outcomes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front()
                    .unwrap_or_default()
            })
        }
    }

    fn identity(manifest: &str) -> RootIdentity {
        RootIdentity {
            source_sesno: 42,
            manifest_hash: manifest.into(),
            geometry_count: 1,
            model_target: None,
        }
    }

    fn receipt(manifest: &str) -> RootReceipt {
        RootReceipt {
            source_sesno: 42,
            manifest_hash: manifest.into(),
            geometry_count: 0,
            published_line_count: 0,
            model_target: None,
            published_via: "regen".into(),
            room: None,
        }
    }

    fn commit(root: RefNo, manifest: &str) -> ProjectionCommit {
        ProjectionCommit { receipt: Some((root, receipt(manifest))),..Default::default() }
    }

    fn ack(root: RefNo, manifest: &str) -> ExactAckCandidate {
        ExactAckCandidate {
            root,
            ack: crate::model::memory_store::RootPublicationAck {
                dbnum: root.dbno(),
                source_sesno: 42,
                geometry_count: 0,
                manifest_hash: manifest.into(),
                model_target: None,
                room_membership: false,
                room_generation: None,
                medium: crate::model::db_adapter::PersistMedium::RocksDb,
            },
        }
    }

    fn acked(root: RefNo, manifest: &str) -> DurableBatchResult {
        DurableBatchResult { acknowledged: vec![ack(root, manifest)],..Default::default() }
    }

    fn failed(root: RefNo, kind: PersistFailureKind, error: &str) -> DurableBatchResult {
        DurableBatchResult {
            failures: vec![RootPersistFailure {
                root,
                kind,
                error: error.into(),
            }],
            ..Default::default()
        }
    }

    fn budget(max_attempts_per_root: u32, deadline_secs: u64) -> FlushBudget {
        FlushBudget { max_attempts_per_root, deadline: Duration::from_secs(deadline_secs), }
    }

    fn blocking_persistence(outcomes: Vec<DurableBatchResult>) -> Arc<BlockingFirstPersistence> {
        Arc::new(BlockingFirstPersistence {
            outcomes: Mutex::new(outcomes.into()),
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        })
    }

    async fn wait_until(mut predicate: impl FnMut() -> bool) {
        for _ in 0..100 {
            if predicate() {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("condition did not become true");
    }

    #[test]
    fn ten_thousand_submissions_of_one_root_coalesce_to_one_entry() {
        let mut state = State::default();
        let root = RefNo::new(7997, 100);
        let now = Instant::now();
        for _ in 0..10_000 {
            upsert_pending(&mut state, 7997, root, identity("same"), now, None);
        }
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.superseded_submissions, 0);
    }

    #[test]
    fn a_new_manifest_supersedes_and_unblocks_the_old_root_state() {
        let mut state = State::default();
        let root = RefNo::new(7997, 100);
        let now = Instant::now();
        upsert_pending(&mut state, 7997, root, identity("old"), now, None);
        let entry = state.pending.values_mut().next().unwrap();
        entry.status = PendingStatus::Blocked;
        entry.attempts = 7;
        upsert_pending(&mut state, 7997, root, identity("new"), now, None);
        let entry = state.pending.values().next().unwrap();
        assert_eq!(entry.identity.manifest_hash, "new");
        assert_eq!(entry.status, PendingStatus::Pending);
        assert_eq!(entry.attempts, 0);
        assert_eq!(state.superseded_submissions, 1);
    }

    #[test]
    fn failures_are_classified_before_the_state_machine_receives_them() {
        assert_ne!(PersistFailureKind::Blocked, PersistFailureKind::Retryable);
        assert_eq!(retry_delay(1), Duration::from_secs(2));
        assert_eq!(retry_delay(99), Duration::from_secs(32));
    }

    #[test]
    fn a_new_publish_rearms_a_blocked_root_even_when_identity_is_unchanged() {
        let mut state = State::default();
        let root = RefNo::new(7997, 101);
        let now = Instant::now();
        upsert_pending(&mut state, 7997, root, identity("same"), now, Some(1));
        let entry = state.pending.values_mut().next().unwrap();
        entry.status = PendingStatus::Blocked;
        entry.attempts = 3;

        upsert_pending(&mut state, 7997, root, identity("same"), now, Some(2));
        let entry = state.pending.values().next().unwrap();
        assert_eq!(entry.status, PendingStatus::Pending);
        assert_eq!(entry.attempts, 0);
        assert_eq!(entry.submission_epoch, 2);
    }

    /// `Blocked` 是「很慢地重试」，不是终态。
    #[test]
    fn a_blocked_root_becomes_due_again_after_the_blocked_backoff() {
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let adapter = Arc::new(ScriptedPersistence::new(Vec::new()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));
        let root = RefNo::new(7997, 113);
        let now = Instant::now();
        {
            let mut state = controller.state();
            upsert_pending(&mut state, 7997, root, identity("same"), now, Some(1));
            let entry = state.pending.values_mut().next().unwrap();
            entry.status = PendingStatus::Blocked;
            entry.next_retry_at = now + BLOCKED_RETRY;
        }
        assert!(take_due_roots(controller).is_none(), "退避没走完之前不重试");
        controller.state().pending.values_mut().next().unwrap().next_retry_at = Instant::now();
        let (dbnum, jobs) = take_due_roots(controller).expect("到点的 Blocked 根要重新进批");
        assert_eq!(dbnum, 7997);
        assert_eq!(jobs.len(), 1);
        assert!(BLOCKED_RETRY <= Duration::from_secs(3600), "退避必须是个人等得起的数，否则与永不重试无异");
    }

    /// write-behind 登记的 durable 身份必须是**盖完的那份**——从 `commits` 里提前抄走占位值，
    #[tokio::test(start_paused = true)]
    async fn a_partial_publish_registers_the_receipt_the_store_actually_stamped() {
        use crate::model::memory_store::{CommitScope, ProjectedGeometry, ProjectedShape};
        let root = RefNo::new(7997, 140);
        let source = RefNo::new(7997, 141);
        let adapter = Arc::new(ScriptedPersistence::new(Vec::new()));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));

        let placeholder = RootReceipt {
            source_sesno: 43,
            model_target: None,
            manifest_hash: "placeholder".into(),
            geometry_count: 99,
            published_line_count: 0,
            published_via: "unit".into(),
            room: None,
        };
        controller
            .publish_commits(vec![ProjectionCommit {
                upserts: vec![ProjectedGeometry {
                    record_id: "unit-record".into(),
                    geometry_id: e3d_model::elmodl::GeometryId::Element { refno: source.to_string(), },
                    source_refno: source,
                    dbnum: 7997,
                    source_sesno: 43,
                    noun: "BOX".into(),
                    mesh_id: "mesh".into(),
                    world_transform: glam::DMat4::IDENTITY,
                    world_bounds: [[0.0; 3], [1.0; 3]],
                    ancestors: vec![packed_refno(source), packed_refno(root)],
                    shape: ProjectedShape::Baked,
                    tube: None,
                }],
                receipt: Some((root, placeholder.clone())),
                scope: CommitScope::Partial,
                ..Default::default()
            }])
            .unwrap();
        let stamped = store
            .receipt(ProjectionScope::Current, root)
            .expect("局部提交也盖章");
        assert_ne!(stamped.manifest_hash, placeholder.manifest_hash);
        assert_eq!(stamped.geometry_count, 1);
        let registered = controller
            .state()
            .pending
            .get(&(7997, packed_refno(root)))
            .expect("发布即登记").identity.clone();
        assert_eq!(registered, RootIdentity::from(&stamped), "登记的身份必须是存储盖完的那份，不是调用方递进来的占位");
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn publish_rearms_same_identity_after_a_typed_blocked_failure() {
        let root = RefNo::new(7997, 103);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            DurableBatchResult {
                failures: vec![RootPersistFailure {
                    root,
                    kind: PersistFailureKind::Blocked,
                    error: "projection incomplete".into(),
                }],
                ..Default::default()
            },
            DurableBatchResult { acknowledged: vec![ack(root, "same")],..Default::default() },
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        wait_until(|| snapshot_for(controller).blocked_roots == 1).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        assert!(!store.root_needs_persist(root));
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn retryable_failure_obeys_backoff_before_the_exact_ack() {
        let root = RefNo::new(7997, 104);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            DurableBatchResult {
                failures: vec![RootPersistFailure {
                    root,
                    kind: PersistFailureKind::Retryable,
                    error: "connection reset".into(),
                }],
                ..Default::default()
            },
            DurableBatchResult { acknowledged: vec![ack(root, "retry")],..Default::default() },
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "retry")]).unwrap();
        wait_until(|| snapshot_for(controller).retrying_roots == 1).await;
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        assert_eq!(snapshot_for(controller).persist_retries, 1);
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    /// 连 `None` 那一档一起钉：没走到写库那一步（根被剔出去 / 房间算不出来）**一格都不许动**，
    #[tokio::test(start_paused = true)]
    async fn the_durable_row_account_reaches_health_so_a_swap_recheck_can_count_rows() {
        fn rows(upserted: usize, removed: usize, receipts: usize, commits: usize) -> PersistedRows {
            PersistedRows {
                medium: crate::model::db_adapter::PersistMedium::RocksDb,
                upserted,
                removed,
                receipts,
                commits,
            }
        }

        let first = RefNo::new(7997, 131);
        let second = RefNo::new(7997, 132);
        let third = RefNo::new(7997, 133);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            DurableBatchResult {
                acknowledged: vec![ack(first, "rows")],
                rows: Some(rows(103, 2, 1, 1)),
                room_edges: 7,
                max_transaction_bytes: 4096,
                ..Default::default()
            },
            DurableBatchResult {
                acknowledged: vec![ack(second, "rows")],
                rows: Some(rows(16, 0, 1, 2)),
                room_edges: 0,
                max_transaction_bytes: 1024,
                ..Default::default()
            },
            DurableBatchResult {
                failures: vec![RootPersistFailure {
                    root: third,
                    kind: PersistFailureKind::Blocked,
                    error: "room membership".into(),
                }],
                rows: None,
                ..Default::default()
            },
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(first, "rows")]).unwrap();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        let after_first = snapshot_for(controller);
        assert_eq!(
            (
                after_first.rows_upserted,
                after_first.rows_removed,
                after_first.receipts_written,
                after_first.commits,
                after_first.room_edges_written,
                after_first.max_transaction_bytes,
            ),
            (103, 2, 1, 1, 7, 4096)
        );
        controller.publish_commits(vec![commit(second, "rows")]).unwrap();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        let after_second = snapshot_for(controller);
        assert_eq!(
            (
                after_second.rows_upserted,
                after_second.rows_removed,
                after_second.receipts_written,
                after_second.commits,
                after_second.room_edges_written,
            ),
            (119, 2, 2, 3, 7),
            "逐批累加：复验读前后两次取差就是这一轮写的行数"
        );
        assert_eq!(after_second.max_transaction_bytes, 4096, "最大一笔取最大值，不被后面较小的那笔改小");
        controller.publish_commits(vec![commit(third, "rows")]).unwrap();
        wait_until(|| snapshot_for(controller).blocked_roots == 1).await;
        let after_blocked = snapshot_for(controller);
        assert_eq!(
            (
                after_blocked.rows_upserted,
                after_blocked.rows_removed,
                after_blocked.receipts_written,
                after_blocked.commits,
                after_blocked.room_edges_written,
                after_blocked.max_transaction_bytes,
            ),
            (119, 2, 2, 3, 7, 4096),
            "rows 是 None = 压根没走到写库那一步，一格都不许动"
        );
        assert_eq!(after_blocked.persist_attempts, 3);

        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn ten_thousand_publishes_of_one_root_keep_one_pending_state() {
        let root = RefNo::new(7997, 109);
        let adapter = Arc::new(BlockingFirstPersistence {
            outcomes: Mutex::new(VecDeque::new()),
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));

        for _ in 0..10_000 {
            controller.publish_commits(vec![commit(root, "coalesced")]).unwrap();
        }
        assert_eq!(snapshot_for(controller).pending_unique_roots, 1);
        assert_eq!(store.current_counts(), (0, 1));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn mixed_batch_transitions_each_root_independently() {
        let accepted = RefNo::new(7997, 110);
        let retrying = RefNo::new(7997, 111);
        let blocked = RefNo::new(7997, 112);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            DurableBatchResult {
                acknowledged: vec![ack(accepted, "accepted")],
                failures: vec![
                    RootPersistFailure {
                        root: retrying,
                        kind: PersistFailureKind::Retryable,
                        error: "timeout".into(),
                    },
                    RootPersistFailure {
                        root: blocked,
                        kind: PersistFailureKind::Blocked,
                        error: "invalid root".into(),
                    },
                ],
                ..Default::default()
            },
            DurableBatchResult { acknowledged: vec![ack(retrying, "retrying")],..Default::default() },
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));

        controller
            .publish_commits(vec![
                commit(accepted, "accepted"),
                commit(retrying, "retrying"),
                commit(blocked, "blocked"),
            ])
            .unwrap();
        wait_until(|| {
            let snapshot = snapshot_for(controller);
            snapshot.blocked_roots == 1 && snapshot.retrying_roots == 1
        })
        .await;
        tokio::time::advance(Duration::from_secs(2)).await;
        wait_until(|| {
            let snapshot = snapshot_for(controller);
            snapshot.pending_unique_roots == 1 && snapshot.blocked_roots == 1
        })
        .await;
        assert!(!store.root_needs_persist(accepted));
        assert!(!store.root_needs_persist(retrying));
        assert!(store.root_needs_persist(blocked));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_in_flight_ack_cannot_clear_a_new_manifest() {
        let root = RefNo::new(7997, 105);
        let adapter = Arc::new(BlockingFirstPersistence {
            outcomes: Mutex::new(
                vec![
                    DurableBatchResult { acknowledged: vec![ack(root, "old")],..Default::default() },
                    DurableBatchResult { acknowledged: vec![ack(root, "new")],..Default::default() },
                ]
                .into(),
            ),
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "old")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        controller.publish_commits(vec![commit(root, "new")]).unwrap();
        adapter.release.notify_one();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;

        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        assert_eq!(snapshot_for(controller).stale_jobs_dropped, 1);
        assert!(!store.root_needs_persist(root));
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn republishing_the_same_identity_mid_flight_keeps_the_in_flight_batch() {
        let root = RefNo::new(7997, 120);
        let adapter = blocking_persistence(vec![acked(root, "same"), acked(root, "same")]);
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        adapter.release.notify_one();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;

        assert_eq!(snapshot_for(controller).stale_jobs_dropped, 0);
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
        assert!(!store.root_needs_persist(root));
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn republishing_a_retryable_root_retries_now_and_keeps_its_history() {
        let root = RefNo::new(7997, 121);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            failed(root, PersistFailureKind::Retryable, "connection reset"),
            acked(root, "same"),
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        wait_until(|| snapshot_for(controller).retrying_roots == 1).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        {
            let state = controller.state();
            let entry = &state.pending[&(root.dbno(), packed_refno(root))];
            assert_eq!(entry.attempts, 1);
            assert_eq!(entry.last_error.as_deref(), Some("connection reset"));
            assert!(entry.status == PendingStatus::Retryable);
        }
        // 不推进时钟：退避（2s）还没到，能 ACK 只能是再发布让它立刻重试。
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        assert!(!store.root_needs_persist(root));
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    struct SlowRetryablePersistence {
        root: RefNo,
        calls: AtomicUsize,
    }

    impl PersistencePort for SlowRetryablePersistence {
        fn persist<'a>(
            &'a self,
            _store: &'static ModelMemoryStore,
            _dbnum: u32,
            _roots: Vec<RefNo>,
        ) -> PortFuture<'a, DurableBatchResult> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(2)).await;
                failed(self.root, PersistFailureKind::Retryable, "connection reset")
            })
        }
    }

    /// 截图里的 `still not durable after 600s (0 attempts): 无原因`：写一批比两次再发布的间隔长，
    /// 每次再发布都把在写的那批作废，期限到了既没有次数也没有原因。
    #[tokio::test(start_paused = true)]
    async fn a_deadline_under_repeated_republishing_reports_real_attempts_and_cause() {
        let root = RefNo::new(7997, 122);
        let adapter = Arc::new(SlowRetryablePersistence {
            root,
            calls: AtomicUsize::new(0),
        });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        let republisher = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if controller.publish_commits(vec![commit(root, "same")]).is_err() {
                    return;
                }
            }
        });
        let outcome = controller.await_roots(7997, &[root], budget(100, 30)).await;
        republisher.abort();

        assert!(outcome.acked.is_empty());
        assert!(outcome.blocked.is_empty());
        assert_eq!(outcome.exhausted.len(), 1);
        let (reported, reason) = &outcome.exhausted[0];
        assert_eq!(*reported, root);
        assert!(reason.contains("connection reset"), "{reason}");
        assert!(!reason.contains("(0 attempts)"), "{reason}");
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    struct HangingPersistence {
        calls: AtomicUsize,
    }

    impl PersistencePort for HangingPersistence {
        fn persist<'a>(
            &'a self,
            _store: &'static ModelMemoryStore,
            _dbnum: u32,
            _roots: Vec<RefNo>,
        ) -> PortFuture<'a, DurableBatchResult> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                std::future::pending().await
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_batch_times_out_as_a_counted_retry_and_then_succeeds() {
        let root = RefNo::new(7997, 123);
        let adapter = blocking_persistence(vec![acked(root, "same")]);
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        tokio::time::sleep(PERSIST_BATCH_TIMEOUT + Duration::from_secs(1)).await;
        {
            let state = controller.state();
            let entry = &state.pending[&(root.dbno(), packed_refno(root))];
            assert_eq!(entry.attempts, 1);
            assert_eq!(entry.status, PendingStatus::Retryable);
            let error = entry.last_error.as_deref().unwrap_or_default();
            assert!(error.contains("did not finish within"), "{error}");
        }
        let outcome = controller.await_roots(7997, &[root], budget(5, 600)).await;
        assert_eq!(outcome.acked, vec![root]);
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_that_never_returns_still_reports_attempts_status_and_cause_at_the_deadline() {
        let root = RefNo::new(7997, 124);
        let adapter = Arc::new(HangingPersistence { calls: AtomicUsize::new(0) });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "same")]).unwrap();
        let outcome = controller.await_roots(7997, &[root], budget(5, 600)).await;

        assert!(outcome.acked.is_empty());
        assert_eq!(outcome.exhausted.len(), 1);
        let (_, reason) = &outcome.exhausted[0];
        assert!(reason.contains("(1 attempts)"), "{reason}");
        assert!(reason.contains("[status=Persisting]"), "{reason}");
        assert!(reason.contains("did not finish within"), "{reason}");
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn a_worker_that_dies_mid_wait_is_restarted_by_the_waiter() {
        let root = RefNo::new(7997, 125);
        let adapter = Arc::new(PanickingPersistence { calls: AtomicUsize::new(0), root });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "panic")]).unwrap();
        let started = Instant::now();
        let outcome = controller.await_roots(7997, &[root], budget(5, 600)).await;

        assert_eq!(outcome.acked, vec![root]);
        assert!(started.elapsed() < Duration::from_secs(60), "{:?}", started.elapsed());
        assert_eq!(snapshot_for(controller).worker_restarts, 1);
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 2);
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_worker_is_restarted_and_recovers_its_root() {
        let root = RefNo::new(7997, 106);
        let adapter = Arc::new(PanickingPersistence { calls: AtomicUsize::new(0), root, });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "panic")]).unwrap();
        wait_until(|| {
            controller
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(tokio::task::JoinHandle::is_finished)
        })
        .await;

        controller.publish_commits(vec![commit(root, "panic")]).unwrap();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        assert_eq!(snapshot_for(controller).worker_restarts, 1);
        assert!(!store.root_needs_persist(root));
        controller.state().accepting = false;
        controller.notify.notify_waiters();
    }

    #[test]
    fn the_write_behind_never_touches_the_model_watermark() {
        let production = include_str!("write_behind.rs")
            .split_once("#[cfg(test)]")
            .expect("tests follow").0;
        for forbidden in [
            "commit_task_end_on",
            "TaskModelOutcome",
            "request_settlement",
            "fn settle",
            "lock_db_generation",
            "model_sesno = ",
        ] {
            assert!(
                !production.contains(forbidden),
                "write-behind 不许再碰 `{forbidden}`：水位是任务收尾那一笔的"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_is_immediate_and_never_accepts_an_in_flight_ack() {
        let root = RefNo::new(7997, 108);
        let adapter = Arc::new(BlockingFirstPersistence {
            outcomes: Mutex::new(
                vec![DurableBatchResult { acknowledged: vec![ack(root, "shutdown")],..Default::default() }]
                .into(),
            ),
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "shutdown")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        controller.stop_now();
        tokio::task::yield_now().await;

        assert!(!snapshot_for(controller).accepting);
        assert!(store.root_needs_persist(root));
        assert!(
            controller
                .publish_commits(vec![commit(root, "after-shutdown")])
                .is_err()
        );
        assert_eq!(
            store
                .receipt(ProjectionScope::Current, root)
                .unwrap().manifest_hash,
            "shutdown"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn awaiting_roots_returns_when_every_named_root_is_acked() {
        let first = RefNo::new(7997, 120);
        let second = RefNo::new(7997, 121);
        let adapter = blocking_persistence(vec![DurableBatchResult {
            acknowledged: vec![ack(first, "both"), ack(second, "both")],
            ..Default::default()
        }]);
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(first, "both"), commit(second, "both")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        let waiter = tokio::spawn(async move {
            controller
                .await_roots(7997, &[first, second], budget(5, 600))
                .await
        });
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert!(!waiter.is_finished(), "the task must sit in the barrier while the batch is still in flight");
        adapter.release.notify_one();
        let outcome = waiter.await.unwrap();
        assert_eq!(outcome.acked, vec![first, second]);
        assert!(outcome.all_acked());
        assert!(outcome.abandoned().is_empty());
        assert!(!store.root_needs_persist(first));
        assert!(!store.root_needs_persist(second));
        controller.stop_now();
    }

    /// GitHub #88：ACK 全到齐时栅栏立刻返回，最后一声进度就是满格 `(N, N)`。7997 那次面板停在
    #[tokio::test(start_paused = true)]
    async fn the_fence_returns_at_once_with_a_full_progress_report_when_every_root_is_acked() {
        let roots = (130..136).map(|n| RefNo::new(7997, n)).collect::<Vec<_>>();
        let adapter = Arc::new(ScriptedPersistence::new(vec![DurableBatchResult {
            acknowledged: roots.iter().map(|root| ack(*root, "all")).collect(),
            ..Default::default()
        }]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller
            .publish_commits(roots.iter().map(|root| commit(*root, "all")).collect())
            .unwrap();
        let started = Instant::now();
        let mut reports = Vec::new();
        let outcome = controller
            .await_roots_reporting(7997, &roots, budget(5, 600), |acked, total| {
                reports.push((acked, total))
            })
            .await;
        assert!(outcome.all_acked());
        assert_eq!(outcome.acked.len(), roots.len());
        assert_eq!(reports.last(), Some(&(roots.len(), roots.len())));
        assert!(started.elapsed() < Duration::from_secs(1), "ACK 齐了就返回，不等期限：{:?}", started.elapsed());
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1, "一批刷完");
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn a_blocked_root_is_reported_at_once_instead_of_waiting_for_the_deadline() {
        let root = RefNo::new(7997, 122);
        let adapter = Arc::new(ScriptedPersistence::new(vec![failed(
            root,
            PersistFailureKind::Blocked,
            "room calculator unavailable",
        )]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "dead")]).unwrap();
        let started = Instant::now();
        let outcome = controller.await_roots(7997, &[root], budget(5, 600)).await;
        assert_eq!(
            outcome.blocked,
            vec![(root, "room calculator unavailable".to_owned())]
        );
        assert!(outcome.acked.is_empty());
        assert!(outcome.exhausted.is_empty());
        assert_eq!(outcome.abandoned(), vec![root]);
        assert!(started.elapsed() < Duration::from_secs(600), "a deterministic failure must not wait for the deadline");
        assert_eq!(
            snapshot_for(controller).blocked_roots,
            1,
            "judging leaves the entry alone; abandon_roots removes it"
        );
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn the_fifth_retryable_failure_exhausts_the_root() {
        let root = RefNo::new(7997, 123);
        let mut outcomes = (1..=5)
            .map(|attempt| {
                failed(
                    root,
                    PersistFailureKind::Retryable,
                    &format!("timeout {attempt}"),
                )
            })
            .collect::<Vec<_>>();
        outcomes.push(acked(root, "late"));
        let adapter = Arc::new(ScriptedPersistence::new(outcomes));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "late")]).unwrap();
        let outcome = controller.await_roots(7997, &[root], budget(5, 600)).await;
        assert_eq!(outcome.exhausted.len(), 1, "{outcome:?}");
        let (exhausted, reason) = &outcome.exhausted[0];
        assert_eq!(*exhausted, root);
        assert!(
            reason.contains("5 attempts") && reason.contains("timeout 5"),
            "{reason}"
        );
        assert!(outcome.acked.is_empty());
        assert!(outcome.blocked.is_empty());
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 5, "the sixth, late ACK was never asked for before the verdict");
        assert!(store.root_needs_persist(root));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn generation_waits_for_its_own_backlog_and_resumes_before_the_final_fence() {
        let a = RefNo::new(7997, 901);
        let b = RefNo::new(7997, 902);
        let other = RefNo::new(7998, 901);
        let adapter = blocking_persistence(vec![acked(a, "a")]);
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));
        controller.publish_commits(vec![commit(a, "a")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        controller
            .publish_commits(vec![commit(b, "b"), commit(other, "other")])
            .unwrap();
        let mut pressure = GenerationPressure::default();
        pressure.after_group_on(controller, [a, a], 2).await;
        assert!(pressure.waited.is_zero(), "duplicate roots count once");
        let release = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            adapter.release.notify_one();
        };
        tokio::join!(pressure.after_group_on(controller, [b], 2), release);
        assert_eq!(pressure.waited, Duration::from_secs(1));
        assert!(!store.root_needs_persist(a));
        assert!(store.root_needs_persist(b));
        assert!(store.root_needs_persist(other));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn generation_does_not_wait_for_backoff_or_hide_failures_from_the_fence() {
        let a = RefNo::new(7997, 903);
        let b = RefNo::new(7997, 904);
        let mut outcome = failed(a, PersistFailureKind::Blocked, "blocked");
        outcome.failures.extend(failed(b, PersistFailureKind::Retryable, "busy").failures);
        let adapter = Arc::new(ScriptedPersistence::new(vec![outcome]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));
        controller.publish_commits(vec![commit(a, "a"), commit(b, "b")]).unwrap();
        let mut pressure = GenerationPressure::default();
        let start = Instant::now();
        pressure.after_group_on(controller, [a, b], 1).await;
        assert!(start.elapsed().is_zero());
        let verdict = controller.await_roots(7997, &[a, b], budget(1, 600)).await;
        assert_eq!(verdict.blocked, [(a, "blocked".to_owned())]);
        assert_eq!(verdict.exhausted, [(b, "1 attempts used up: busy".to_owned())]);
        assert!(verdict.acked.is_empty());
        assert_eq!(snapshot_for(controller).pending_unique_roots, 2);
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn generation_pacing_keeps_a_slow_healthy_writer_inside_the_final_budget() {
        // 每批都在单批期限内，六批合计 660 秒，超过一次收尾的 600 秒。
        struct SlowWriter;
        impl PersistencePort for SlowWriter {
            fn persist<'a>(
                &'a self,
                _store: &'static ModelMemoryStore,
                _dbnum: u32,
                roots: Vec<RefNo>,
            ) -> PortFuture<'a, DurableBatchResult> {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(110)).await;
                    DurableBatchResult {
                        acknowledged: roots.into_iter().map(|root| ack(root, "slow")).collect(),
                        ..Default::default()
                    }
                })
            }
        }

        let roots: Vec<_> = (1..=6 * ROOTS_PER_FLUSH)
            .map(|n| RefNo::new(7997, n as u32))
            .collect();
        for paced in [false, true] {
            let store = Box::leak(Box::new(ModelMemoryStore::default()));
            let controller = Box::leak(Box::new(ModelWriteBehind::new(store, Arc::new(SlowWriter))));
            let mut pressure = GenerationPressure::default();
            let mut groups = roots.chunks(ROOTS_PER_FLUSH).peekable();
            while let Some(group) = groups.next() {
                controller
                    .publish_commits(group.iter().map(|&root| commit(root, "slow")).collect())
                    .unwrap();
                if paced && groups.peek().is_some() {
                    pressure
                        .after_group_on(controller, group.iter().copied(), GENERATION_BACKLOG)
                        .await;
                }
            }
            let outcome = controller.await_roots(7997, &roots, budget(5, 600)).await;
            assert!(outcome.blocked.is_empty());
            assert_eq!(snapshot_for(controller).persist_retries, 0);
            if paced {
                assert!(!pressure.timed_out && !pressure.waited.is_zero());
                assert_eq!(outcome.acked.len(), roots.len());
                assert!(outcome.all_acked());
                assert_eq!(snapshot_for(controller).pending_unique_roots, 0);
            } else {
                assert_eq!(outcome.acked.len(), 5 * ROOTS_PER_FLUSH);
                assert_eq!(outcome.exhausted.len(), ROOTS_PER_FLUSH);
            }
            controller.stop_now();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn generation_stall_times_out_once_without_abandoning_unstarted_roots() {
        let a = RefNo::new(7997, 905);
        let b = RefNo::new(7997, 906);
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(
            store,
            Arc::new(ScriptedPersistence::new(vec![])),
        )));
        *controller.worker.lock().unwrap() = Some(tokio::spawn(std::future::pending()));
        controller.publish_commits(vec![commit(a, "a"), commit(b, "b")]).unwrap();
        let mut pressure = GenerationPressure::default();
        let start = Instant::now();
        pressure.after_group_on(controller, [a], 1).await;
        assert!(pressure.timed_out);
        pressure.after_group_on(controller, [b], 1).await;
        assert_eq!(start.elapsed(), PERSIST_BATCH_TIMEOUT);
        assert_eq!(snapshot_for(controller).pending_unique_roots, 2);
        assert_eq!(snapshot_for(controller).persist_attempts, 0);
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn generation_recovers_a_worker_that_exits_while_under_pressure() {
        let root = RefNo::new(7997, 907);
        let adapter = Arc::new(PanickingPersistence { calls: AtomicUsize::new(0), root });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));
        controller.publish_commits(vec![commit(root, "panic")]).unwrap();
        let mut pressure = GenerationPressure::default();
        pressure.after_group_on(controller, [root], 1).await;
        assert_eq!(pressure.waited, WORKER_CHECK_INTERVAL);
        assert_eq!(snapshot_for(controller).worker_restarts, 1);
        assert!(!store.root_needs_persist(root));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_exhausts_whatever_is_still_pending() {
        let root = RefNo::new(7997, 124);
        let adapter = blocking_persistence(Vec::new());
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "stuck")]).unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;
        let started = Instant::now();
        let outcome = controller.await_roots(7997, &[root], budget(5, 3)).await;
        assert!(started.elapsed() >= Duration::from_secs(3));
        assert_eq!(outcome.exhausted.len(), 1, "{outcome:?}");
        let (exhausted, reason) = &outcome.exhausted[0];
        assert_eq!(*exhausted, root);
        assert!(
            reason.contains("3s") && reason.contains("0 attempts"),
            "{reason}"
        );
        assert_eq!(
            snapshot_for(controller).in_flight_roots,
            1,
            "the verdict does not touch the in-flight entry"
        );
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_named_roots_are_awaited_even_when_the_dbnum_has_other_pending_roots() {
        let named = RefNo::new(7997, 125);
        let other = RefNo::new(7997, 126);
        let adapter = Arc::new(ScriptedPersistence::new(vec![DurableBatchResult {
            acknowledged: vec![ack(named, "named")],
            failures: vec![RootPersistFailure {
                root: other,
                kind: PersistFailureKind::Retryable,
                error: "timeout".into(),
            }],
            ..Default::default()
        }]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));

        controller.publish_commits(vec![commit(named, "named"), commit(other, "other")]).unwrap();
        let outcome = controller.await_roots(7997, &[named], budget(5, 600)).await;
        assert_eq!(outcome.acked, vec![named]);
        assert!(outcome.all_acked());
        assert_eq!(snapshot_for(controller).pending_unique_roots, 1);
        assert!(!store.root_needs_persist(named));
        assert!(store.root_needs_persist(other));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn abandoned_roots_are_never_persisted_again() {
        let root = RefNo::new(7997, 127);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            failed(root, PersistFailureKind::Retryable, "timeout"),
            acked(root, "abandoned"),
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(root, "abandoned")]).unwrap();
        wait_until(|| snapshot_for(controller).retrying_roots == 1).await;
        controller.abandon(7997, &[root]);
        assert_eq!(snapshot_for(controller).pending_unique_roots, 0);

        tokio::time::advance(Duration::from_secs(64)).await;
        for _ in 0..5 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            adapter.calls.load(Ordering::SeqCst),
            1,
            "the scripted ACK stays unconsumed: the worker never picks the root up again"
        );
        assert!(
            store.root_needs_persist(root),
            "abandoning does not fake durability; the projection eviction is the caller's (S3)"
        );
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn a_non_durable_store_acks_immediately_because_nothing_is_pending() {
        let first = RefNo::new(7996, 128);
        let second = RefNo::new(7996, 129);
        let adapter = Arc::new(ScriptedPersistence::new(Vec::new()));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        // 非持久档的 `publish` 只写投影、不登记 write-behind（见 `publish` 里的 `is_durable` 分叉）。
        store.try_commit_current(vec![commit(first, "mem"), commit(second, "mem")]);
        let started = Instant::now();
        let outcome = controller
            .await_roots(7996, &[first, second], budget(5, 600))
            .await;
        assert_eq!(outcome.acked, vec![first, second]);
        assert!(outcome.all_acked());
        assert_eq!(started.elapsed(), Duration::ZERO);
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn tasks_on_different_dbnums_do_not_wait_for_each_other() {
        // 7996 排在 7997 前面（队列按 (dbnum, refno) 有序），worker 先碰它、它一直失败。
        let slow = RefNo::new(7996, 130);
        let quick = RefNo::new(7997, 131);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            failed(slow, PersistFailureKind::Retryable, "timeout"),
            acked(quick, "quick"),
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));

        controller.publish_commits(vec![commit(slow, "slow")]).unwrap();
        controller.publish_commits(vec![commit(quick, "quick")]).unwrap();
        let slow_waiter =
            tokio::spawn(
                async move { controller.await_roots(7996, &[slow], budget(5, 600)).await },
            );
        let outcome = controller.await_roots(7997, &[quick], budget(5, 600)).await;
        assert_eq!(outcome.acked, vec![quick]);
        assert!(outcome.all_acked());
        tokio::task::yield_now().await;
        assert!(
            !slow_waiter.is_finished(),
            "7996 is still retrying; the 7997 task did not wait for it"
        );
        assert_eq!(snapshot_for(controller).pending_unique_roots, 1);
        assert!(store.root_needs_persist(slow));
        assert!(!store.root_needs_persist(quick));
        slow_waiter.abort();
        controller.stop_now();
    }

    #[test]
    fn production_current_projection_writes_use_admission_and_generation_fence() {
        let generation = concat!(
            include_str!("service.rs"),
            "\n",
            include_str!("service/input_cache.rs"),
            "\n",
            include_str!("service/delta_publish.rs"),
        );
        assert!(generation.contains("db_generation_lock(dbnum).lock_owned()"));
        assert!(generation.contains("write_behind::publish(commits)?"));
        assert!(generation.contains("write_behind::publish(vec![commit])?"));

        let deletion = include_str!("../runtime_exec/projection_removal.rs");
        assert!(deletion.contains("lock_db_generation(dbnum)"));
        assert!(deletion.contains("write_behind::publish"));
    }

    #[tokio::test(start_paused = true)]
    async fn reconciling_replayed_roots_enqueues_unacked_overlay_and_ignores_already_acked_roots() {
        let acked_root = RefNo::new(7997, 140);
        let unacked_replayed = RefNo::new(7997, 141);
        let adapter = Arc::new(ScriptedPersistence::new(vec![
            acked(acked_root, "already-acked"),
            acked(unacked_replayed, "replayed-at-t"),
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller
            .publish_commits(vec![commit(acked_root, "already-acked")])
            .unwrap();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        assert!(!store.root_needs_persist(acked_root));
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);

        store.try_commit_current(vec![commit(unacked_replayed, "replayed-at-t")]);
        assert!(store.root_needs_persist(unacked_replayed));
        assert_eq!(snapshot_for(controller).pending_unique_roots, 0);
        controller.reconcile_roots_if_unacked(&[acked_root, unacked_replayed]).unwrap();
        let outcome = controller
            .await_roots(7997, &[acked_root, unacked_replayed], budget(5, 600))
            .await;
        assert_eq!(outcome.acked, vec![acked_root, unacked_replayed]);
        assert!(outcome.all_acked());
        assert!(!store.root_needs_persist(unacked_replayed));
        assert_eq!(
            adapter.calls.load(Ordering::SeqCst),
            2,
            "未 ACK 的重放根必须补进 write-behind 落盘，已 ACK 的根不重复刷"
        );
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn reconcile_roots_if_unacked_preserves_blocked_status_on_existing_pending_root() {
        let blocked_root = RefNo::new(7997, 142);
        let adapter = Arc::new(ScriptedPersistence::new(vec![failed(
            blocked_root,
            PersistFailureKind::Blocked,
            "projection incomplete",
        )]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller
            .publish_commits(vec![commit(blocked_root, "blocked-at-t")])
            .unwrap();
        wait_until(|| snapshot_for(controller).blocked_roots == 1).await;
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);

        // 重放补登记不应把已处于 Blocked 的同身份条目清零重置为立即重试
        controller
            .reconcile_roots_if_unacked(&[blocked_root])
            .unwrap();
        assert_eq!(snapshot_for(controller).blocked_roots, 1);
        let outcome = controller
            .await_roots(7997, &[blocked_root], budget(5, 600))
            .await;
        assert_eq!(outcome.blocked.len(), 1);
        assert_eq!(adapter.calls.load(Ordering::SeqCst), 1);
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn a_rejected_replay_registration_is_not_reported_as_durable() {
        let acked_root = RefNo::new(7997, 143);
        let unacked_replayed = RefNo::new(7997, 144);
        let adapter = Arc::new(ScriptedPersistence::new(vec![acked(
            acked_root,
            "already-acked",
        )]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller
            .publish_commits(vec![commit(acked_root, "already-acked")])
            .unwrap();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        store.try_commit_current(vec![commit(unacked_replayed, "replayed-at-t")]);
        assert!(store.root_needs_persist(unacked_replayed));

        controller.state().accepting = false;
        let roots = [acked_root, unacked_replayed];
        let registered = controller.reconcile_roots_if_unacked(&roots);
        assert_eq!(registered, Err(OverlayRejected));
        let outcome = controller
            .await_roots_after_reconcile(7997, &roots, budget(5, 600), |_, _| {}, registered)
            .await;
        assert_eq!(outcome.acked, vec![acked_root]);
        assert_eq!(
            outcome
                .exhausted
                .iter()
                .map(|(root, _)| *root)
                .collect::<Vec<_>>(),
            vec![unacked_replayed]
        );
        assert!(!outcome.all_acked());
        controller.stop_now();
    }

    struct RecordingPersistence {
        outcomes: Mutex<VecDeque<DurableBatchResult>>,
        calls: Mutex<Vec<(u32, Vec<RefNo>)>>,
    }

    impl RecordingPersistence {
        fn new(outcomes: Vec<DurableBatchResult>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls_on(&self, dbnum: u32) -> usize {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .filter(|(called, _)| *called == dbnum)
                .count()
        }
    }

    impl PersistencePort for RecordingPersistence {
        fn persist<'a>(
            &'a self,
            _store: &'static ModelMemoryStore,
            dbnum: u32,
            roots: Vec<RefNo>,
        ) -> PortFuture<'a, DurableBatchResult> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((dbnum, roots));
                self.outcomes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front()
                    .unwrap_or_default()
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_wipe_is_refused_while_a_batch_of_the_dbnum_is_being_written() {
        let root = RefNo::new(7985, 1);
        let adapter = Arc::new(BlockingFirstPersistence {
            outcomes: Mutex::new(vec![acked(root, "in-flight")].into()),
            calls: AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        });
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller
            .publish_commits(vec![commit(root, "in-flight")])
            .unwrap();
        wait_until(|| adapter.calls.load(Ordering::SeqCst) == 1).await;

        assert_eq!(
            controller.quiesce_dbnum(7985),
            Err(WriteBehindInFlight {
                dbnum: 7985,
                roots: 1
            })
        );
        assert_eq!(snapshot_for(controller).in_flight_roots, 1, "回 busy 时一根不摘");
        assert_eq!(controller.quiesce_dbnum(7984), Ok(QuiescedQueue::default()));

        adapter.release.notify_one();
        wait_until(|| snapshot_for(controller).pending_unique_roots == 0).await;
        assert!(!store.root_needs_persist(root));
        assert_eq!(controller.quiesce_dbnum(7985), Ok(QuiescedQueue::default()));
        controller.stop_now();
    }

    #[tokio::test(start_paused = true)]
    async fn roots_purged_by_a_wipe_are_never_written_afterwards() {
        let wiped = RefNo::new(7983, 1);
        let other = RefNo::new(7982, 1);
        let adapter = Arc::new(RecordingPersistence::new(vec![
            failed(wiped, PersistFailureKind::Retryable, "database busy"),
            failed(other, PersistFailureKind::Retryable, "database busy"),
            acked(other, "other"),
        ]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));

        controller.publish_commits(vec![commit(wiped, "wiped")]).unwrap();
        wait_until(|| snapshot_for(controller).retrying_roots == 1).await;
        controller.publish_commits(vec![commit(other, "other")]).unwrap();
        wait_until(|| snapshot_for(controller).retrying_roots == 2).await;

        assert_eq!(
            controller.quiesce_dbnum(7983),
            Ok(QuiescedQueue {
                purged: 1,
                stale: 0
            })
        );
        tokio::time::sleep(Duration::from_secs(120)).await;

        assert_eq!(snapshot_for(controller).pending_unique_roots, 0);
        assert_eq!(adapter.calls_on(7983), 1, "清理之后不补写");
        assert_eq!(adapter.calls_on(7982), 2, "别的库照常重试");
        assert!(!store.root_needs_persist(other));
        controller.stop_now();
    }

    #[test]
    fn the_wipe_also_purges_stale_entries_of_every_dbnum() {
        let wiped = RefNo::new(7981, 1);
        let zombie = RefNo::new(7981, 2);
        let retired = RefNo::new(7980, 1);
        let replaced = RefNo::new(7980, 2);
        let live = RefNo::new(7980, 3);
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(
            store,
            Arc::new(ScriptedPersistence::new(Vec::new())),
        )));
        store.try_commit_current(vec![commit(wiped, "wiped"), commit(replaced, "new"), commit(live, "live"),]);
        let now = Instant::now();
        {
            let mut state = controller.state();
            for (root, manifest) in [
                (wiped, "wiped"),
                (zombie, "zombie"),
                (retired, "retired"),
                (replaced, "old"),
                (live, "live"),
            ] {
                let identity = RootIdentity::from(&receipt(manifest));
                upsert_pending(&mut state, root.dbno(), root, identity, now, None);
            }
            for entry in state.pending.values_mut() {
                if entry.root == zombie || entry.root == retired {
                    entry.status = PendingStatus::Persisting;
                }
            }
        }
        assert_eq!(
            controller.quiesce_dbnum(7981),
            Ok(QuiescedQueue {
                purged: 2,
                stale: 2
            })
        );
        let left = controller
            .state()
            .pending
            .values()
            .map(|entry| entry.root)
            .collect::<Vec<_>>();
        assert_eq!(left, vec![live]);
    }

    #[tokio::test]
    async fn both_whole_dbnum_wipes_are_refused_while_the_write_behind_writes_the_dbnum() {
        let dbnum = 6912;
        let root = RefNo::new(dbnum, 1);
        let key = (dbnum, packed_refno(root));
        let controller = ModelWriteBehind::global();
        controller
            .store
            .try_commit_current(vec![commit(root, "in-flight")]);
        {
            let mut state = controller.state();
            let identity = RootIdentity::from(&receipt("in-flight"));
            let later = Instant::now() + Duration::from_secs(3600);
            upsert_pending(&mut state, dbnum, root, identity, later, None);
            state.pending.get_mut(&key).expect("registered").status = PendingStatus::Persisting;
        }

        let model_face = crate::runtime_exec::fast_delete::wipe_dbnum_model_face(
            dbnum,
            crate::runtime_exec::mesh_purge::ClearGeometry::Keep,
        )
        .await
        .expect_err("the write-behind is writing the dbnum");
        assert_eq!(
            model_face
                .downcast_ref::<crate::runtime_exec::fast_delete::ModelFaceGenerationBusy>()
                .map(|busy| (busy.dbnum, busy.holder)),
            Some((dbnum, "写后台批次")),
            "{model_face:#}"
        );
        assert!(controller.state().pending.contains_key(&key), "回 busy 时条目原样留着");
        controller.state().pending.remove(&key);
        controller
            .store
            .retire_deleted_root(ProjectionScope::Current, root);
    }

    #[tokio::test]
    async fn a_root_whose_receipt_is_retired_mid_batch_leaves_the_queue() {
        let retired = RefNo::new(7979, 1);
        let superseded = RefNo::new(7979, 2);
        let adapter = Arc::new(RecordingPersistence::new(vec![DurableBatchResult {
            acknowledged: vec![ack(retired, "retired"), ack(superseded, "old")],
            ..Default::default()
        }]));
        let store = Box::leak(Box::new(ModelMemoryStore::default()));
        let controller = Box::leak(Box::new(ModelWriteBehind::new(store, adapter.clone())));
        store.try_commit_current(vec![commit(retired, "retired"), commit(superseded, "old")]);
        let now = Instant::now();
        {
            let mut state = controller.state();
            for (root, manifest) in [(retired, "retired"), (superseded, "old")] {
                let identity = RootIdentity::from(&receipt(manifest));
                upsert_pending(&mut state, 7979, root, identity, now, None);
            }
        }
        let (dbnum, jobs) = take_due_roots(controller).expect("两根都到点");
        assert_eq!((dbnum, jobs.len()), (7979, 2));

        store.retire_deleted_root(ProjectionScope::Current, retired);
        store.try_commit_current(vec![commit(superseded, "new")]);
        {
            let mut state = controller.state();
            let identity = RootIdentity::from(&receipt("new"));
            upsert_pending(&mut state, 7979, superseded, identity, now, None);
        }
        persist_batch(controller, dbnum, jobs).await;

        assert_eq!(adapter.calls_on(7979), 1);
        assert_eq!(snapshot_for(controller).stale_jobs_dropped, 2);
        assert!(!store.root_needs_persist(retired));
        let left = controller
            .state()
            .pending
            .values()
            .map(|entry| (entry.root, entry.identity.clone(), entry.status))
            .collect::<Vec<_>>();
        assert_eq!(
            left,
            vec![(superseded, RootIdentity::from(&receipt("new")), PendingStatus::Pending)],
            "回执没了的那根出队；换了身份的那根照旧排着"
        );
        let (_, again) = take_due_roots(controller).expect("新身份照常到点");
        assert_eq!(
            again.iter().map(|job| job.root).collect::<Vec<_>>(),
            vec![superseded],
            "出队的那根不会再被取出来"
        );
    }

    #[test]
    fn take_due_roots_round_robins_across_dbnums_without_starvation() {
        let store: &'static ModelMemoryStore = Box::leak(Box::new(ModelMemoryStore::default()));
        let adapter = Arc::new(ScriptedPersistence::new(Vec::new()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));
        let now = Instant::now();
        let identity = |geoms: usize| RootIdentity {
            source_sesno: 1,
            manifest_hash: "m".to_string(),
            geometry_count: geoms,
            model_target: None,
        };
        {
            let mut state = controller.state();
            // dbnum 1001 has two batches worth of roots; 2002 and 3003 have one root each.
            for i in 1..=3u32 {
                upsert_pending(
                    &mut state,
                    1001,
                    RefNo::new(1001, i),
                    identity(5_000),
                    now,
                    None,
                );
            }
            upsert_pending(&mut state, 2002, RefNo::new(2002, 1), identity(10), now, None);
            upsert_pending(&mut state, 3003, RefNo::new(3003, 1), identity(10), now, None);
        }

        let snap = snapshot_for(controller);
        assert_eq!(snap.pending_dbnums, 3);
        assert_eq!(snap.pending_geometries, 15_020);

        let (first_db, first_jobs) = take_due_roots(controller).unwrap();
        let (second_db, second_jobs) = take_due_roots(controller).unwrap();
        let (third_db, third_jobs) = take_due_roots(controller).unwrap();
        let (fourth_db, fourth_jobs) = take_due_roots(controller).unwrap();
        assert_eq!([first_db, second_db, third_db, fourth_db], [1001, 2002, 3003, 1001]);
        assert_eq!(first_jobs.len(), 1, "5_000 + 5_000 > GEOMETRIES_PER_FLUSH caps batch to 1");
        assert_eq!(second_jobs.len(), 1);
        assert_eq!(third_jobs.len(), 1);
        assert_eq!(fourth_jobs.len(), 1);
    }

    #[test]
    fn take_due_roots_still_admits_single_oversized_root() {
        let store: &'static ModelMemoryStore = Box::leak(Box::new(ModelMemoryStore::default()));
        let adapter = Arc::new(ScriptedPersistence::new(Vec::new()));
        let controller: &'static ModelWriteBehind =
            Box::leak(Box::new(ModelWriteBehind::new(store, adapter)));
        let now = Instant::now();
        let huge = RootIdentity {
            source_sesno: 1,
            manifest_hash: "huge".to_string(),
            geometry_count: GEOMETRIES_PER_FLUSH * 3,
            model_target: None,
        };
        {
            let mut state = controller.state();
            upsert_pending(&mut state, 7997, RefNo::new(7997, 1), huge.clone(), now, None);
            upsert_pending(&mut state, 7997, RefNo::new(7997, 2), huge, now, None);
        }
        let (dbnum, jobs) = take_due_roots(controller).expect("oversized root must still be admitted");
        assert_eq!(dbnum, 7997);
        assert_eq!(jobs.len(), 1);
    }
}
