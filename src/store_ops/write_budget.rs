//! SQL 从入队至提交或放弃共用同一份预算。超大事务独占所有许可。
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Semaphore, SemaphorePermit};

const LIMIT: usize = 64 * 1024 * 1024;
static BUDGET: Semaphore = Semaphore::const_new(LIMIT);
static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static OVERSIZE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn queued_bytes() -> usize {
    CURRENT.load(Ordering::Relaxed)
}
pub(crate) fn queue_stats() -> serde_json::Value {
    serde_json::json!({"max_bytes":LIMIT,"current_bytes":queued_bytes(),"peak_bytes":PEAK.load(Ordering::Relaxed),"oversize_total":OVERSIZE.load(Ordering::Relaxed)})
}

#[derive(Debug)]
pub(super) struct Charge {
    _permit: SemaphorePermit<'static>,
    bytes: usize,
}

impl Charge {
    pub(super) async fn reserve(bytes: usize) -> Self {
        let permit = BUDGET
            .acquire_many(bytes.clamp(1, LIMIT) as u32)
            .await
            .expect("permanent SQL semaphore");
        if bytes > LIMIT {
            OVERSIZE.fetch_add(1, Ordering::Relaxed);
            log::warn!("单事务独占写入队列 bytes={bytes}");
        }
        let current = CURRENT.fetch_add(bytes, Ordering::Relaxed) + bytes;
        PEAK.fetch_max(current, Ordering::Relaxed);
        Self {
            _permit: permit,
            bytes,
        }
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        CURRENT.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn oversized_transaction_waits_and_returns_permits() {
        let first = Charge::reserve(1).await;
        let mut pending = Box::pin(Charge::reserve(LIMIT + 1));
        assert!(futures::poll!(&mut pending).is_pending());
        drop(first);
        let exclusive = pending.await;
        assert_eq!(BUDGET.available_permits(), 0);
        drop(exclusive);
        let all = Charge::reserve(LIMIT).await;
        assert_eq!(queued_bytes(), LIMIT);
        drop(all);
    }
}
