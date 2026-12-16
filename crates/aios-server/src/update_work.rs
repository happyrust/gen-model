//! 同一个服务只服务一个 project / MDB / namespace。每个范围至多一轮在跑、
//! 一轮待扫。扫描开始后的请求等下一轮，确保能看见发请求前最后一次保存。

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::ApiError;

type Reply<T> = Option<Arc<T>>;
type Pending<T> = watch::Sender<Reply<T>>;

struct Slot<T> {
    since: Instant,
    next: Option<Pending<T>>,
}

struct Rounds<K, T> {
    slots: HashMap<K, Slot<T>>,
    started: u64,
    completed: u64,
    merged: u64,
    rejected: u64,
    failed: u64,
}

pub(crate) struct Group<K, T>(Mutex<Rounds<K, T>>);

impl<K, T> Default for Group<K, T> {
    fn default() -> Self {
        Self(Mutex::new(Rounds {
            slots: HashMap::new(),
            started: 0,
            completed: 0,
            merged: 0,
            rejected: 0,
            failed: 0,
        }))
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
        self.0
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
        work.slots.insert(
            key.clone(),
            Slot {
                since: Instant::now(),
                next: Some(tx),
            },
        );
        drop(work);

        // 工作独立于 HTTP 请求的寿命。单个客户端断开不能取消其他订阅者的扫描。
        let group = self.clone();
        tokio::spawn(async move {
            loop {
                let tx = {
                    let mut work = group.lock();
                    let slot = work
                        .slots
                        .get_mut(&key)
                        .expect("only the owner removes this slot");
                    let Some(tx) = slot.next.take() else {
                        work.slots.remove(&key);
                        break;
                    };
                    slot.since = Instant::now();
                    work.started += 1;
                    tx
                };
                let result = std::panic::AssertUnwindSafe(async { run(key.clone()).await })
                    .catch_unwind()
                    .await;
                match result {
                    Ok(value) => {
                        group.lock().completed += 1;
                        tx.send_replace(Some(Arc::new(value)));
                    }
                    Err(_) => {
                        group.lock().failed += 1;
                        log::error!("增量更新任务异常退出，释放本轮等待者，保留后续请求");
                    }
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

#[derive(Default, Clone)]
pub(crate) struct UpdateWork {
    pub(crate) scans: Arc<Group<ScanScope, Result<axum::body::Bytes, ApiError>>>,
    pub(crate) catalogue: Arc<Group<(), ()>>,
    pub(crate) generator: Arc<Group<(), ()>>,
    pub(crate) read_through: Arc<Group<(), ()>>,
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
