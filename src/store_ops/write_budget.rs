//! SQL 从入队至提交或放弃共用同一份预算。超大事务独占所有许可。
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Semaphore, SemaphorePermit};

const LIMIT: usize = 64 * 1024 * 1024;
pub(super) static BUDGET: WriteBudget = WriteBudget::new(LIMIT);

pub(super) struct WriteBudget {
    permits: Semaphore,
    limit: usize,
    current: AtomicUsize,
    peak: AtomicUsize,
    oversize: AtomicUsize,
}

pub(crate) fn queued_bytes() -> usize {
    BUDGET.current.load(Ordering::Relaxed)
}

pub(crate) fn queue_stats() -> serde_json::Value {
    serde_json::json!({
        "max_bytes": LIMIT,
        "current_bytes": queued_bytes(),
        "peak_bytes": BUDGET.peak.load(Ordering::Relaxed),
        "oversize_total": BUDGET.oversize.load(Ordering::Relaxed),
    })
}

#[derive(Debug)]
pub(super) struct Charge {
    _permit: SemaphorePermit<'static>,
    current: &'static AtomicUsize,
    bytes: usize,
}

impl WriteBudget {
    pub(super) const fn new(limit: usize) -> Self {
        Self {
            permits: Semaphore::const_new(limit),
            limit,
            current: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            oversize: AtomicUsize::new(0),
        }
    }

    pub(super) async fn reserve(&'static self, bytes: usize) -> Charge {
        let permit = self
            .permits
            .acquire_many(bytes.clamp(1, self.limit) as u32)
            .await
            .expect("permanent SQL semaphore");
        if bytes > self.limit {
            self.oversize.fetch_add(1, Ordering::Relaxed);
            log::warn!("单事务独占写入队列 bytes={bytes}");
        }
        let current = self.current.fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.peak.fetch_max(current, Ordering::Relaxed);
        Charge {
            _permit: permit,
            current: &self.current,
            bytes,
        }
    }

    #[cfg(test)]
    pub(super) fn available(&self) -> usize {
        self.permits.available_permits()
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.current.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversized_transaction_waits_and_returns_permits() {
        static TEST: WriteBudget = WriteBudget::new(LIMIT);
        let first = TEST.reserve(1).await;
        let mut pending = Box::pin(TEST.reserve(LIMIT + 1));
        assert!(futures::poll!(&mut pending).is_pending());
        drop(first);
        let exclusive = pending.await;
        assert_eq!(TEST.available(), 0);
        assert_eq!(TEST.current.load(Ordering::Relaxed), LIMIT + 1);
        drop(exclusive);
        let all = TEST.reserve(LIMIT).await;
        assert_eq!(TEST.current.load(Ordering::Relaxed), LIMIT);
        assert_eq!(TEST.oversize.load(Ordering::Relaxed), 1);
        drop(all);
        assert_eq!(TEST.available(), LIMIT);
        assert_eq!(TEST.current.load(Ordering::Relaxed), 0);
    }
}
