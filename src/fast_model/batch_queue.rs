//! The increment host as fast_model sees it. The host lives in `runtime_exec`; the modules here
//! that queue work (cross-library hand-off, catalogue reconcile) take this instead of the host.

use aios_increment::{BatchControlPlane, DiscoveredBatch, EnqueueOutcome};

pub trait BatchQueue: Send + Sync {
    /// The control plane: watch scope, queue snapshot, pause and failure state.
    fn plane(&self) -> &BatchControlPlane;

    /// Queue a discovered batch the way the host does it (its ordering, task id and clock).
    fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome;
}

impl<T: BatchQueue + ?Sized> BatchQueue for std::sync::Arc<T> {
    fn plane(&self) -> &BatchControlPlane { (**self).plane() }

    fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome {
        (**self).enqueue(found, hold)
    }
}

impl<'a> std::ops::Deref for dyn BatchQueue + 'a {
    type Target = BatchControlPlane;

    fn deref(&self) -> &Self::Target { self.plane() }
}
