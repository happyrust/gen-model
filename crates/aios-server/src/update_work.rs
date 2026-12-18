//! 同一个服务只服务一个 project / MDB / namespace。每个范围至多一轮在跑、
//! 一轮待扫。扫描开始后的请求等下一轮，确保能看见发请求前最后一次保存。

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::ApiError;

type Reply<T> = Option<Arc<T>>;
type Pending<T> = watch::Sender<Reply<T>>;

struct Slot<T> {
    since: Instant,
    next: Option<Pending<T>>,
}

struct Rounds<K, T> {
    slots: HashMap<K, Slot<T>>,
    // 只保留空闲范围的下次启动时间。没有回执、定时器或活动名额。
    recent: VecDeque<(K, Instant)>,
    started: u64,
    completed: u64,
    merged: u64,
    rejected: u64,
    failed: u64,
}

pub(crate) struct Group<K, T> {
    rounds: Mutex<Rounds<K, T>>,
    min_interval: Duration,
}

impl<K, T> Default for Group<K, T> {
    fn default() -> Self {
        Self::new(Duration::ZERO)
    }
}

impl<K, T> Group<K, T> {
    fn new(min_interval: Duration) -> Self {
        Self {
            rounds: Mutex::new(Rounds {
                slots: HashMap::new(),
                recent: VecDeque::new(),
                started: 0,
                completed: 0,
                merged: 0,
                rejected: 0,
                failed: 0,
            }),
            min_interval,
        }
    }
}

// 只限制不同范围。同一范围的等待者订阅同一份回执，不再各自启动一个任务。
const MAX_SCOPES: usize = 8;

impl<K, T> Group<K, T>
where
    K: Clone + Eq + Hash + Send + Sync + 'static,
    T: Send + Sync + 'static,
{
    fn lock(&self) -> std::sync::MutexGuard<'_, Rounds<K, T>> {
        self.rounds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn request<F, Fut>(
        self: &Arc<Self>,
        key: K,
        run: F,
    ) -> Result<watch::Receiver<Reply<T>>, ApiError>
    where
        F: Fn(K) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let mut work = self.lock();
        if let Some(slot) = work.slots.get_mut(&key) {
            if let Some(next) = &slot.next {
                let rx = next.subscribe();
                work.merged += 1;
                return Ok(rx);
            }
            let (tx, rx) = watch::channel(None);
            slot.next = Some(tx);
            return Ok(rx);
        }
        if work.slots.len() >= MAX_SCOPES {
            work.rejected += 1;
            return Err(ApiError::service_unavailable(
                "update_scans_busy",
                "正在处理多个不同范围的更新，请稍后重试",
            ));
        }
        let (tx, rx) = watch::channel(None);
        let now = Instant::now();
        work.recent.retain(|(_, until)| *until > now);
        let mut ready_at = work
            .recent
            .iter()
            .position(|(scope, _)| scope == &key)
            .and_then(|index| work.recent.remove(index))
            .map_or(now, |(_, until)| until);
        work.slots.insert(
            key.clone(),
            Slot {
                since: now,
                next: Some(tx),
            },
        );
        drop(work);

        // 工作独立于 HTTP 请求的寿命。单个客户端断开不能取消其他订阅者的扫描。
        let group = self.clone();
        tokio::spawn(async move {
            loop {
                // 只有实际收到请求才等。以启动时间为准，后来的请求不会延长窗口。
                if ready_at > Instant::now() {
                    tokio::time::sleep_until(ready_at).await;
                }
                let tx = {
                    let mut work = group.lock();
                    let slot = work.slots.get_mut(&key).expect("active scope");
                    let tx = slot.next.take().expect("pending request");
                    slot.since = Instant::now();
                    ready_at = slot.since + group.min_interval;
                    work.started += 1;
                    tx
                };
                let result = std::panic::AssertUnwindSafe(async { run(key.clone()).await })
                    .catch_unwind()
                    .await;
                let done = {
                    let mut work = group.lock();
                    if result.is_ok() {
                        work.completed += 1;
                    } else {
                        work.failed += 1;
                    }
                    let done = work.slots[&key].next.is_none();
                    if done {
                        work.slots.remove(&key);
                        if ready_at > Instant::now() {
                            if work.recent.len() == MAX_SCOPES {
                                work.recent.pop_front();
                            }
                            work.recent.push_back((key.clone(), ready_at));
                        }
                    }
                    done
                };
                match result {
                    Ok(value) => {
                        tx.send_replace(Some(Arc::new(value)));
                    }
                    Err(_) => {
                        log::error!("增量更新任务异常退出，释放本轮等待者，保留后续请求");
                    }
                }
                if done {
                    break;
                }
            }
        });
        Ok(rx)
    }

    pub(crate) fn snapshot(&self) -> Value {
        let work = self.lock();
        json!({
            "active_scopes": work.slots.len(),
            "pending_rounds": work.slots.values().filter(|s| s.next.is_some()).count(),
            "oldest_ms": work.slots.values().map(|s| s.since.elapsed().as_millis()).max().unwrap_or(0),
            "started": work.started,
            "completed": work.completed,
            "merged": work.merged,
            "rejected": work.rejected,
            "failed": work.failed,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct ScanScope {
    pub(crate) dbnums: Option<Vec<u32>>,
    pub(crate) watch: Vec<u32>,
    pub(crate) debug: Vec<u32>,
    pub(crate) allow_degraded_rooms: bool,
}

#[derive(Clone)]
pub(crate) struct UpdateWork {
    pub(crate) scans: Arc<Group<ScanScope, Result<axum::body::Bytes, ApiError>>>,
    pub(crate) catalogue: Arc<Group<(), ()>>,
    pub(crate) generator: Arc<Group<(), ()>>,
    pub(crate) read_through: Arc<Group<(), ()>>,
}

// 快速追平的库也可能连续收到人工触发。限制重复扫描和两项后台核对的启动频率，
// 不复用已完成的结果；慢轮次耗时超过间隔时，直接启动下一轮。
const SCAN_INTERVAL: Duration = Duration::from_millis(400);
// Scans are rate limited at admission. Their completion times can be
// arbitrarily close. A second cooldown would delay the last receipt's
// reconciliation even when there is no work in flight. Each group still
// runs one round at a time and coalesces callers into one follow-up.
const RECONCILE_INTERVAL: Duration = Duration::ZERO;

impl Default for UpdateWork {
    fn default() -> Self {
        Self {
            scans: Arc::new(Group::new(SCAN_INTERVAL)),
            catalogue: Arc::new(Group::new(RECONCILE_INTERVAL)),
            generator: Arc::new(Group::new(RECONCILE_INTERVAL)),
            read_through: Arc::default(),
        }
    }
}

impl UpdateWork {
    pub(crate) fn snapshot(&self) -> Value {
        json!({
            "scans": self.scans.snapshot(),
            "catalogue": self.catalogue.snapshot(),
            "generator": self.generator.snapshot(),
            "read_through": self.read_through.snapshot(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Notify;

    #[tokio::test(start_paused = true)]
    async fn idle_gap_keeps_the_latest_save_without_sliding_the_deadline() {
        let group = Arc::new(Group::new(SCAN_INTERVAL));
        let version = Arc::new(AtomicUsize::new(1));
        let run = {
            let version = version.clone();
            move |()| {
                let current = version.load(Ordering::SeqCst);
                async move { current }
            }
        };
        let start = Instant::now();
        let mut first = group.request((), run.clone()).unwrap();
        first.changed().await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(first.borrow().as_deref(), Some(&1));
        assert_eq!(group.snapshot()["active_scopes"], 0);
        let mut waiters = Vec::new();
        for i in 2..=4 {
            tokio::time::advance(Duration::from_millis(100)).await;
            version.store(i, Ordering::SeqCst);
            waiters.push(group.request((), run.clone()).unwrap());
            tokio::task::yield_now().await;
            assert_eq!(group.snapshot()["started"], 1);
            assert_eq!(group.snapshot()["pending_rounds"], 1);
        }
        for mut rx in waiters {
            rx.changed().await.unwrap();
            assert_eq!(rx.borrow().as_deref(), Some(&4));
        }
        assert!(start.elapsed() >= SCAN_INTERVAL);
        assert!(start.elapsed() <= SCAN_INTERVAL + Duration::from_millis(1));
        assert_eq!(group.snapshot()["completed"], 2);
        assert_eq!(group.snapshot()["merged"], 2);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(group.snapshot()["started"], 2);
    }

    #[tokio::test(start_paused = true)]
    async fn recent_scopes_are_bounded_and_never_reserve_capacity() {
        let group = Arc::new(Group::new(SCAN_INTERVAL));
        let start = Instant::now();
        for k in 0..3 * MAX_SCOPES {
            let mut rx = group.request(k, |k| async move { k }).unwrap();
            rx.changed().await.unwrap();
            assert_eq!(rx.borrow().as_deref(), Some(&k));
            assert_eq!(group.snapshot()["active_scopes"], 0);
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert_eq!(group.lock().recent.len(), MAX_SCOPES);
        for k in 0..MAX_SCOPES {
            drop(group.request(k, |k| async move { k }).unwrap());
        }
        assert_eq!(group.snapshot()["active_scopes"], MAX_SCOPES);
        tokio::task::yield_now().await;
        assert_eq!(group.snapshot()["completed"], 4 * MAX_SCOPES);
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn last_scan_does_not_pay_an_extra_reconcile_interval() {
        let work = UpdateWork::default();
        for group in [&work.catalogue, &work.generator] {
            let mut first = group.request((), |()| async {}).unwrap();
            first.changed().await.unwrap();
            tokio::time::advance(SCAN_INTERVAL).await;
            let start = Instant::now();
            let mut last = group.request((), |()| async {}).unwrap();
            let mut joined = group.request((), |()| async {}).unwrap();
            last.changed().await.unwrap();
            joined.changed().await.unwrap();
            assert_eq!(start.elapsed(), Duration::ZERO);
            assert_eq!(group.snapshot()["completed"], 2);
            assert_eq!(group.snapshot()["merged"], 1);
            assert_eq!(group.snapshot()["active_scopes"], 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn reconcile_does_not_accumulate_scan_completion_jitter() {
        let work = UpdateWork::default();
        // Consecutive scans start 400 ms apart. A slow first scan leaves
        // only 100 ms between their completions.
        for group in [&work.catalogue, &work.generator] {
            let mut first = group.request((), |()| async {}).unwrap();
            first.changed().await.unwrap();
            tokio::time::advance(Duration::from_millis(100)).await;
            let last_start = Instant::now();
            let mut last = group.request((), |()| async {}).unwrap();
            last.changed().await.unwrap();
            assert!(last_start.elapsed() <= Duration::from_millis(1), "extra wait {:?}", last_start.elapsed());
            assert_eq!(group.snapshot()["completed"], 2);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn slow_round_uses_up_the_interval_and_keeps_disconnected_follow_up() {
        let group = Arc::new(Group::new(RECONCILE_INTERVAL));
        let mut first = group
            .request((), |()| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
            })
            .unwrap();
        tokio::task::yield_now().await;
        drop(group.request((), |()| async {}).unwrap());
        first.changed().await.unwrap();
        assert_eq!(group.snapshot()["started"], 2);
        assert_eq!(group.snapshot()["pending_rounds"], 0);
    }

    #[tokio::test]
    async fn saves_during_a_scan_share_one_follow_up_even_if_the_first_client_leaves() {
        let group = Arc::new(Group::default());
        let version = Arc::new(AtomicUsize::new(1));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let run = {
            let version = version.clone();
            let entered = entered.clone();
            let release = release.clone();
            move |()| {
                let version = version.clone();
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    let value = version.load(Ordering::SeqCst);
                    if value == 1 {
                        entered.notify_one();
                        release.notified().await;
                    }
                    value
                }
            }
        };
        let first = group.request((), run.clone()).unwrap();
        entered.notified().await;
        drop(first);
        let mut waiters = Vec::new();
        for i in 2..=129 {
            version.store(i, Ordering::SeqCst);
            waiters.push(group.request((), run.clone()).unwrap());
        }
        assert_eq!(group.snapshot()["pending_rounds"], 1);
        release.notify_one();
        for mut rx in waiters {
            rx.changed().await.unwrap();
            assert_eq!(rx.borrow().as_deref(), Some(&129));
        }
        assert_eq!(group.snapshot()["completed"], 2);
        assert_eq!(group.snapshot()["merged"], 127);
        assert_eq!(group.snapshot()["active_scopes"], 0);
    }

    #[tokio::test]
    async fn panic_releases_current_waiters_and_the_pending_round_still_runs() {
        let group = Arc::new(Group::default());
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let run = {
            let entered = entered.clone();
            let release = release.clone();
            move |()| {
                let entered = entered.clone();
                let release = release.clone();
                let calls = calls.clone();
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        entered.notify_one();
                        release.notified().await;
                        panic!("injected scan panic");
                    }
                    42
                }
            }
        };
        let mut first = group.request((), run.clone()).unwrap();
        entered.notified().await;
        let mut follow_up = group.request((), run).unwrap();
        release.notify_one();
        assert!(first.changed().await.is_err());
        follow_up.changed().await.unwrap();
        assert_eq!(follow_up.borrow().as_deref(), Some(&42));
        assert_eq!(group.snapshot()["active_scopes"], 0);
        assert_eq!(group.snapshot()["failed"], 1);
        assert_eq!(group.snapshot()["completed"], 1);
    }

    #[tokio::test]
    async fn only_distinct_scopes_use_capacity_and_overload_returns_retry_after() {
        use axum::response::IntoResponse;
        let group = Arc::new(Group::default());
        for k in 0..MAX_SCOPES {
            let _ = group.request(k, |i| async move { i }).unwrap();
        }
        let mut shared = group.request(0, |i| async move { i }).unwrap();
        let response = group
            .request(MAX_SCOPES, |i| async move { i })
            .unwrap_err()
            .into_response();
        assert_eq!(response.status(), 503);
        assert_eq!(response.headers()["retry-after"], "2");
        shared.changed().await.unwrap();
        assert_eq!(shared.borrow().as_deref(), Some(&0));
        assert_eq!(group.snapshot()["started"], MAX_SCOPES);
    }
}
