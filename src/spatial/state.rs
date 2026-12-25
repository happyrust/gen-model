//! 空间树进程态：状态机、全局空间串行锁与消费者门禁。
//! 方案 `docs/plans/2026-08-12-spatial-tree-consistency-closure-plan.md`。
//! 状态只回答一个问题：**空间消费者现在能不能安全地用 `GLOBAL_AABB_TREE`**。
//! `Ready` 的定义是「无未知漂移」（方案 D5）：任务落库后的就地收敛（ADR-072 D4，
//! DATA_COMMIT_SERIAL → SPATIAL_STATE_SERIAL → GLOBAL_AABB_TREE

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 空间树进程状态（方案 §2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpatialTreeState {
    /// 进程刚起，还没跑过启动装载。
    #[default]
    Uninitialized,
    /// 启动装载进行中。
    Loading,
    /// 树 = 某次校验通过的快照/重建产物 + 其后串行锁内的增量同步。
    Ready,
    /// 校验成功且库里可用指针为 0（全新库/清库）：消费者可运行，语义上无候选。
    ReadyEmpty,
    /// 快照可用但有已提交待重放的空间意图：重放完成前空间消费者不可运行。
    ReplayRequired,
    /// 指针重建进行中。
    Rebuilding,
    /// 库侧指纹暂时读不到，降级复用快照；等 revalidator 复检。
    DegradedReuse,
    /// 指针重建连续失败/漂移；等 revalidator 退避重试。
    DegradedBlocked,
}

impl SpatialTreeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::ReadyEmpty => "ready_empty",
            Self::ReplayRequired => "replay_required",
            Self::Rebuilding => "rebuilding",
            Self::DegradedReuse => "degraded_reuse",
            Self::DegradedBlocked => "degraded_blocked",
        }
    }

    /// 空间消费者（房间重建/重算、直接遍历树的业务查询）是否放行。
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready | Self::ReadyEmpty)
    }

    /// 当前内存树是否「经校验的产物 + 串行锁内增量」，允许**公共入口**覆盖快照文件。
    /// 漂移被洗白。`DegradedBlocked` 下树可能是空的（启动重建失败），
    /// `Loading`/`Uninitialized` 下树内容未定——覆盖快照会把残缺内容写过好文件
    pub(crate) fn allows_snapshot_publish(self) -> bool {
        matches!(self, Self::Ready | Self::ReadyEmpty | Self::ReplayRequired)
    }
}

/// 允许互不相干的模型落库并行。快照发布、装载及重建换树须先独占此门，
/// 再取空间串行锁。初始化会在任务内对齐房间，不能跨整个任务持空间串行锁。
static MODEL_PUBLICATION: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());
static POINTER_SCAN_REQUIRED: AtomicBool = AtomicBool::new(false);

#[must_use]
#[derive(Debug)]
pub(crate) struct ModelPublication {
    _guard: tokio::sync::RwLockReadGuard<'static, ()>,
    complete: AtomicBool,
}

impl ModelPublication {
    pub(crate) async fn begin() -> Self {
        Self {
            _guard: MODEL_PUBLICATION.read().await,
            complete: AtomicBool::new(false),
        }
    }

    pub(crate) fn converged(&self) {
        self.complete.store(true, Ordering::Release);
    }
}

impl Drop for ModelPublication {
    fn drop(&mut self) {
        // 部分事务可能已经成功。取消、错误或 panic 后不得以新指纹发布未收敛的树。
        if !self.complete.load(Ordering::Acquire) {
            require_pointer_scan();
        }
    }
}

pub(crate) fn require_pointer_scan() {
    POINTER_SCAN_REQUIRED.store(true, Ordering::Release);
    super::aabb_tree::mark_aabb_tree_dirty();
}

pub(crate) fn pointer_scan_required() -> bool {
    POINTER_SCAN_REQUIRED.load(Ordering::Acquire)
}

pub(crate) fn pointers_rebuilt() {
    POINTER_SCAN_REQUIRED.store(false, Ordering::Release);
}

pub(crate) async fn lock_snapshot() -> tokio::sync::RwLockWriteGuard<'static, ()> {
    MODEL_PUBLICATION.write().await
}

pub(crate) fn try_lock_snapshot() -> Option<tokio::sync::RwLockWriteGuard<'static, ()>> {
    MODEL_PUBLICATION.try_write().ok()
}

/// 空间写入全局串行段（方案 D6）。
/// - 数据批次提交后的空间收敛与发布（`reconcile_spatial_pending`，经
///   `DATA_COMMIT_SERIAL` → 本锁）；
/// - direct/non-staged 指针事务到内存树同步（`aabb_refresh` 直写、
///   `delete_helper::delete_room_membership` 直写删除）；
/// - 快照落盘（`persist_aabb_tree*`）与启动装载。
pub(crate) static SPATIAL_STATE_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct SpatialSerialGuard {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    acquired_at: Instant,
}

impl Drop for SpatialSerialGuard {
    fn drop(&mut self) {
        SPATIAL_SERIAL_HELD_MICROS.fetch_add(
            self.acquired_at
                .elapsed()
                .as_micros()
                .min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
    }
}

static SPATIAL_SERIAL_WAITING: AtomicUsize = AtomicUsize::new(0);
static SPATIAL_SERIAL_WAIT_MICROS: AtomicU64 = AtomicU64::new(0);
static SPATIAL_SERIAL_HELD_MICROS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct SpatialSerialSnapshot {
    pub waiting: usize,
    pub wait_micros: u64,
    pub held_micros: u64,
}

pub fn spatial_serial_snapshot() -> SpatialSerialSnapshot {
    SpatialSerialSnapshot {
        waiting: SPATIAL_SERIAL_WAITING.load(Ordering::Relaxed),
        wait_micros: SPATIAL_SERIAL_WAIT_MICROS.load(Ordering::Relaxed),
        held_micros: SPATIAL_SERIAL_HELD_MICROS.load(Ordering::Relaxed),
    }
}

/// 一次排队取锁的等待簿记。取锁的 future 可能半路被丢（调用方给的上限到了、HTTP 连接断了），
struct SerialWait(Instant);

impl SerialWait {
    fn start() -> Self {
        SPATIAL_SERIAL_WAITING.fetch_add(1, Ordering::Relaxed);
        Self(Instant::now())
    }
}

impl Drop for SerialWait {
    fn drop(&mut self) {
        SPATIAL_SERIAL_WAITING.fetch_sub(1, Ordering::Relaxed);
        SPATIAL_SERIAL_WAIT_MICROS.fetch_add(
            self.0.elapsed().as_micros().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
    }
}

fn serial_held(guard: tokio::sync::MutexGuard<'static, ()>) -> SpatialSerialGuard {
    SpatialSerialGuard {
        _guard: guard,
        acquired_at: Instant::now(),
    }
}

/// 取空间串行锁。锁序纪律：若同时需要 `DATA_COMMIT_SERIAL`，必须先取它；
/// 若随后要 `GLOBAL_AABB_TREE` 写锁，必须在本锁**之后**取。
pub(crate) async fn lock_spatial_serial() -> SpatialSerialGuard {
    let wait = SerialWait::start();
    let guard = SPATIAL_STATE_SERIAL.lock().await;
    drop(wait);
    serial_held(guard)
}

/// 同 [`lock_spatial_serial`]，但最多等 `limit`，等不到回 `None`。给只读的点查用：长作业
/// （房间重算、快照落盘）持锁时，点查该很快答「稍后重试」，不陪着干等到客户端超时。锁序纪律相同。
pub(crate) async fn lock_spatial_serial_within(limit: Duration) -> Option<SpatialSerialGuard> {
    let wait = SerialWait::start();
    let guard = tokio::time::timeout(limit, SPATIAL_STATE_SERIAL.lock())
        .await
        .ok();
    drop(wait);
    guard.map(serial_held)
}

/// 进程内状态与诊断簿记（health 曝光用）。std Mutex，绝不跨 await 持有。
#[derive(Debug, Clone)]
pub(crate) struct SpatialStateSnapshot {
    pub state: SpatialTreeState,
    pub last_error: Option<String>,
    pub last_rebuild_attempts: u32,
    pub last_verified_at_unix: Option<u64>,
    pub usable_pointer_rows: Option<u64>,
    pub invalid_pointer_rows: Option<u64>,
}

static STATE: Mutex<SpatialStateSnapshot> = Mutex::new(SpatialStateSnapshot {
    state: SpatialTreeState::Uninitialized,
    last_error: None,
    last_rebuild_attempts: 0,
    last_verified_at_unix: None,
    usable_pointer_rows: None,
    invalid_pointer_rows: None,
});

fn with_state<T>(f: impl FnOnce(&mut SpatialStateSnapshot) -> T) -> T {
    let mut cell = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut cell)
}

pub fn current_state() -> SpatialTreeState {
    with_state(|cell| cell.state)
}

pub(crate) fn snapshot() -> SpatialStateSnapshot {
    with_state(|cell| cell.clone())
}

pub(crate) fn set_state(state: SpatialTreeState) {
    with_state(|cell| cell.state = state);
}

/// 校验成功后的收口：按树条目数落到 Ready / ReadyEmpty，盖上验证时刻并清错。
pub(crate) fn set_ready_by_entries(entries: usize) {
    with_state(|cell| {
        cell.state = if entries == 0 {
            SpatialTreeState::ReadyEmpty
        } else {
            SpatialTreeState::Ready
        };
        cell.last_error = None;
        cell.last_verified_at_unix = Some(now_unix());
    });
}

/// 树的条目数变了之后，把 `Ready` ⇄ `ReadyEmpty` 这一格跟上。
/// `ReadyEmpty` 说的是「校验成功且**库里没有可用几何指针**，语义上无候选」。冷启动打在空库上时
/// 三轮 live 都是这个样子，而 `vacuous_room_build_reason` 又正是拿 `ReadyEmpty` 判「全量重建
/// 各自管自己的迁移，这里不碰；验证时刻与 `last_error` 也不动——这不是一次校验，只是把
pub(crate) fn refresh_ready_kind(entries: usize) {
    with_state(|cell| {
        if !cell.state.is_ready() {
            return;
        }
        cell.state = if entries == 0 {
            SpatialTreeState::ReadyEmpty
        } else {
            SpatialTreeState::Ready
        };
    });
}

pub(crate) fn record_error(error: &str) {
    with_state(|cell| cell.last_error = Some(error.to_string()));
}

pub(crate) fn record_rebuild_attempts(attempts: u32) {
    with_state(|cell| cell.last_rebuild_attempts = attempts);
}

/// 记录最近一次全量扫描的口径统计（usable / invalid，方案 §4）。
pub(crate) fn record_scan_stats(usable: u64, invalid: u64) {
    with_state(|cell| {
        cell.usable_pointer_rows = Some(usable);
        cell.invalid_pointer_rows = Some(invalid);
    });
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 空间消费者被门禁时错误信息携带的内部错误码（方案 §6）。
pub const SPATIAL_TREE_NOT_READY: &str = "SPATIAL_TREE_NOT_READY";

/// 空间消费者入口闸：启动全量房间重建、RoomRecalc 面板/元素消费、空闲房间轮、
/// 直接遍历 `GLOBAL_AABB_TREE` 的业务查询。被拒的 durable 房间任务保留待重试。
/// 直查数据库 `inst_relate` 的 `model.spatial.bounds`。
pub fn ensure_spatial_ready() -> anyhow::Result<()> {
    let state = current_state();
    anyhow::ensure!(
        state.is_ready(),
        "{SPATIAL_TREE_NOT_READY}: 空间树状态为 {}，空间消费者暂不可运行（等重放/重建/复检收敛）",
        state.as_str()
    );
    Ok(())
}

/// 显式测试装载模式（方案 §2 步骤 0）：live 夹具自己灌树、不走启动校验时调用。
static FIXTURE_PRELOAD: AtomicBool = AtomicBool::new(false);

pub(crate) fn fixture_preload_requested() -> bool {
    FIXTURE_PRELOAD.load(Ordering::SeqCst)
}

/// env 门控崩溃注入点（方案 §8 崩溃窗口）。
/// `spatial_direct_after_db_commit`（直写事务提交后、树同步/摘除前）、
/// 未设 env 时只是一次环境变量查找；注入点全部位于低频路径（提交尾、落盘、
pub fn failpoint(name: &str) {
    if failpoint_armed(std::env::var("AIOS_FAILPOINT").ok().as_deref(), name) {
        eprintln!("[failpoint] {name} 命中，按注入要求终止进程");
        std::process::abort();
    }
}

/// 纯判定半边：configured 必须与注入点名**精确相等**才触发。
fn failpoint_armed(configured: Option<&str>, name: &str) -> bool {
    configured == Some(name)
}

// ── 降级复检 revalidator（方案 §6）───────────────────────────────────────────

const REVALIDATE_INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(30);
const REVALIDATE_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(300);

/// 拉起后台降级复检任务（幂等，多次调用只 spawn 一次）。
/// 只管 `DegradedReuse` / `DegradedBlocked` 两态：前者重跑启动装载（库侧指纹恢复
pub fn spawn_spatial_revalidator(on_recovered: Arc<dyn Fn() + Send + Sync>) {
    static SPAWNED: std::sync::Once = std::sync::Once::new();
    SPAWNED.call_once(|| {
        tokio::spawn(revalidator_loop(on_recovered));
    });
}

async fn revalidator_loop(on_recovered: Arc<dyn Fn() + Send + Sync>) {
    let mut backoff = REVALIDATE_INITIAL_BACKOFF;
    loop {
        tokio::time::sleep(backoff).await;
        let state = current_state();
        if !matches!(
            state,
            SpatialTreeState::DegradedReuse | SpatialTreeState::DegradedBlocked
        ) {
            backoff = REVALIDATE_INITIAL_BACKOFF;
            continue;
        }
        println!("空间树降级复检开始（当前状态 {}）", state.as_str());
        let attempt = match state {
            SpatialTreeState::DegradedReuse => {
                crate::spatial::aabb_tree::load_project_tree_verified().await
            }
            SpatialTreeState::DegradedBlocked => {
                // 只有指针重建连续漂移/失败才会落到这一档（ADR-072 之后启动判据本身
                crate::spatial::aabb_tree::load_project_tree_verified().await
            }
            _ => unreachable!("上面刚筛过"),
        };
        match attempt {
            Ok(()) if current_state().is_ready() => {
                println!(
                    "空间树降级复检通过（{}），唤醒调度器",
                    current_state().as_str()
                );
                on_recovered();
                backoff = REVALIDATE_INITIAL_BACKOFF;
            }
            Ok(()) => {
                // 复检本身没报错但仍未 Ready（例如库侧指纹仍不可读、重新落回
                backoff = (backoff * 2).min(REVALIDATE_MAX_BACKOFF);
            }
            Err(error) => {
                println!("空间树降级复检未通过（退避重试）: {error:#}");
                backoff = (backoff * 2).min(REVALIDATE_MAX_BACKOFF);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_strings_are_stable() {
        let expect = [
            (SpatialTreeState::Uninitialized, "uninitialized"),
            (SpatialTreeState::Loading, "loading"),
            (SpatialTreeState::Ready, "ready"),
            (SpatialTreeState::ReadyEmpty, "ready_empty"),
            (SpatialTreeState::ReplayRequired, "replay_required"),
            (SpatialTreeState::Rebuilding, "rebuilding"),
            (SpatialTreeState::DegradedReuse, "degraded_reuse"),
            (SpatialTreeState::DegradedBlocked, "degraded_blocked"),
        ];
        for (state, name) in expect {
            assert_eq!(state.as_str(), name);
        }
    }

    #[test]
    fn only_ready_states_admit_consumers() {
        assert!(SpatialTreeState::Ready.is_ready());
        assert!(SpatialTreeState::ReadyEmpty.is_ready());
        for blocked in [
            SpatialTreeState::Uninitialized,
            SpatialTreeState::Loading,
            SpatialTreeState::ReplayRequired,
            SpatialTreeState::Rebuilding,
            SpatialTreeState::DegradedReuse,
            SpatialTreeState::DegradedBlocked,
        ] {
            assert!(!blocked.is_ready(), "{blocked:?} 不该放行空间消费者");
        }
    }

    #[test]
    fn snapshot_publish_gate_blocks_untrusted_tree_content() {
        for allowed in [
            SpatialTreeState::Ready,
            SpatialTreeState::ReadyEmpty,
            SpatialTreeState::ReplayRequired,
        ] {
            assert!(allowed.allows_snapshot_publish(), "{allowed:?} 应允许发布");
        }
        for denied in [
            SpatialTreeState::Uninitialized,
            SpatialTreeState::Loading,
            SpatialTreeState::Rebuilding,
            SpatialTreeState::DegradedReuse,
            SpatialTreeState::DegradedBlocked,
        ] {
            assert!(
                !denied.allows_snapshot_publish(),
                "{denied:?} 覆盖快照会把不可信内容写过好文件"
            );
        }
    }

    /// 而 `vacuous_room_build_reason` 正是拿这一档判「全量重建无事可做」。
    #[test]
    fn a_ready_label_follows_the_tree_and_never_touches_the_other_states() {
        let flip = |from: SpatialTreeState, entries: usize| {
            with_state(|cell| cell.state = from);
            refresh_ready_kind(entries);
            current_state()
        };
        assert_eq!(
            flip(SpatialTreeState::ReadyEmpty, 52_346),
            SpatialTreeState::Ready,
            "树填起来之后 ready_empty 必须翻面"
        );
        assert_eq!(
            flip(SpatialTreeState::Ready, 0),
            SpatialTreeState::ReadyEmpty,
            "清空之后也要翻回来"
        );
        assert_eq!(flip(SpatialTreeState::Ready, 7), SpatialTreeState::Ready);
        for untouched in [
            SpatialTreeState::Uninitialized,
            SpatialTreeState::Loading,
            SpatialTreeState::ReplayRequired,
            SpatialTreeState::Rebuilding,
            SpatialTreeState::DegradedReuse,
            SpatialTreeState::DegradedBlocked,
        ] {
            assert_eq!(flip(untouched, 52_346), untouched, "{untouched:?} 不该被翻");
            assert_eq!(flip(untouched, 0), untouched, "{untouched:?} 不该被翻");
        }
        with_state(|cell| {
            cell.state = SpatialTreeState::ReadyEmpty;
            cell.last_verified_at_unix = Some(7);
            cell.last_error = Some("旧错".to_string());
        });
        refresh_ready_kind(9);
        let after = snapshot();
        assert_eq!(after.state, SpatialTreeState::Ready);
        assert_eq!(after.last_verified_at_unix, Some(7), "不是校验，别盖时刻");
        assert_eq!(after.last_error.as_deref(), Some("旧错"), "也别清错");
        with_state(|cell| cell.state = SpatialTreeState::Uninitialized);
    }

    #[test]
    fn every_spatial_convergence_refreshes_the_ready_label() {
        let body = include_str!("aabb_tree.rs")
            .split_once("pub(crate) async fn converge_tree_after_persist(")
            .expect("落库后收敛还在").1;
        let end = body.find("\n}").expect("函数有尾");
        let body = &body[..end];
        assert!(
            body.contains("refresh_ready_kind(entries)"),
            "落库后收敛动了树就要把 Ready/ReadyEmpty 对齐树: {body}"
        );
    }

    #[test]
    fn failpoint_arms_only_on_exact_name() {
        assert!(failpoint_armed(
            Some("spatial_after_tree_sync"),
            "spatial_after_tree_sync"
        ));
        assert!(!failpoint_armed(
            Some("spatial_after_tree_sync"),
            "spatial_snapshot_tmp_written"
        ));
        assert!(!failpoint_armed(Some("spatial"), "spatial_after_tree_sync"));
        assert!(!failpoint_armed(None, "spatial_after_tree_sync"));
    }

    #[test]
    fn revalidator_only_handles_degraded_states_with_bounded_backoff() {
        let source = include_str!("state.rs");
        let body = source
            .split_once(concat!("async fn ", "revalidator_loop("))
            .expect("revalidator_loop must exist")
            .1
            .split_once("#[cfg(test)]")
            .expect("tests follow").0;
        assert!(
            body.contains("SpatialTreeState::DegradedReuse | SpatialTreeState::DegradedBlocked"),
            "只接管两个降级态: {body}"
        );
        assert!(
            body.contains("REVALIDATE_MAX_BACKOFF"),
            "退避必须有上界: {body}"
        );
        let ready_check_at = body
            .find("current_state().is_ready()")
            .expect("必须复核 Ready 才算恢复");
        let wake_at = body
            .find("on_recovered()")
            .expect("恢复后调用唤醒回调");
        assert!(ready_check_at < wake_at, "唤醒必须在 Ready 复核之后: {body}");
        assert!(
            !body.contains("reconcile_spatial_pending"),
            "常态 pending 重放归派发门，revalidator 不掺和: {body}"
        );
    }

    #[test]
    fn gate_error_carries_the_stable_error_code() {
        with_state(|cell| cell.state = SpatialTreeState::Rebuilding);
        let error = ensure_spatial_ready().expect_err("Rebuilding 必须被门禁");
        assert!(error.to_string().contains(SPATIAL_TREE_NOT_READY));
        with_state(|cell| cell.state = SpatialTreeState::Ready);
        ensure_spatial_ready().expect("Ready 必须放行");
        with_state(|cell| cell.state = SpatialTreeState::Uninitialized);
    }

    /// 有界取锁：锁被占着时到点回 `None`，放开后照常取到。两种取法都排在同一把锁上。
    #[tokio::test]
    async fn a_bounded_wait_gives_up_while_the_lock_is_held() {
        let held = lock_spatial_serial().await;
        assert!(
            lock_spatial_serial_within(Duration::from_millis(50))
                .await
                .is_none()
        );
        drop(held);
        let bounded = lock_spatial_serial_within(Duration::from_secs(30))
            .await
            .expect("锁放开后应取得到");
        assert!(
            lock_spatial_serial_within(Duration::from_millis(50))
                .await
                .is_none(),
            "有界取到的也是同一把锁"
        );
        drop(bounded);
    }
}
