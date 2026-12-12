//! The increment host as the model domains see it. The host lives in `runtime_exec`; the modules here
//! that queue work (cross-library hand-off, catalogue reconcile) take this instead of the host.

use aios_increment::{DiscoveredBatch, EnqueueOutcome, ParkedVerdict, QueueRow, WatchPolicy};

pub trait BatchQueue: Send + Sync {
    fn watch_admits(&self, dbnum: u32) -> bool;

    fn watch_excluded_reason(&self, dbnum: u32) -> String;

    fn watch_policy_snapshot(&self) -> WatchPolicy;

    fn is_paused(&self) -> bool;

    fn snapshot(&self) -> Vec<QueueRow>;

    fn batch_failure_parked(&self, dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict>;

    /// Queue a discovered batch the way the host does it (its ordering, task id and clock).
    fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome;
}

impl<T: BatchQueue + ?Sized> BatchQueue for std::sync::Arc<T> {
    fn watch_admits(&self, dbnum: u32) -> bool {
        (**self).watch_admits(dbnum)
    }

    fn watch_excluded_reason(&self, dbnum: u32) -> String {
        (**self).watch_excluded_reason(dbnum)
    }

    fn watch_policy_snapshot(&self) -> WatchPolicy {
        (**self).watch_policy_snapshot()
    }

    fn is_paused(&self) -> bool {
        (**self).is_paused()
    }

    fn snapshot(&self) -> Vec<QueueRow> {
        (**self).snapshot()
    }

    fn batch_failure_parked(&self, dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict> {
        (**self).batch_failure_parked(dbnum, file_latest_sesno)
    }

    fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome {
        (**self).enqueue(found, hold)
    }
}
