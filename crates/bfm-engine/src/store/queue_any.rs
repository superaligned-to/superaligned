use std::path::Path;
use std::sync::Arc;

use crate::store::ingest_queue::{EnqueueError, Enqueued, IngestQueueStore, NewItem, Stats};
use crate::store::port::StoreError;
use crate::store::registry::{AnyStateStore, state_resource};

macro_rules! both {
    ($self:ident, $s:ident => $call:expr) => {
        match $self {
            AnyStateStore::Postgres($s) => $call,
        }
    };
}

/// The store that holds the ingest queue of the data directory `data_dir`.
///
/// # Errors
///
/// Fails when no store is bound at `data_dir`.
pub fn queue_store(data_dir: &Path) -> Result<Arc<AnyStateStore>, StoreError> {
    state_resource(&data_dir.join("state").join("ingest-queue")).map(|(store, _)| store)
}

impl IngestQueueStore for AnyStateStore {
    async fn enqueue(
        &self,
        items: &[NewItem],
        max_depth: Option<u64>,
        now_ms: i64,
    ) -> Result<Vec<Enqueued>, EnqueueError> {
        both!(self, s => s.enqueue(items, max_depth, now_ms).await)
    }

    async fn stats(&self) -> Result<Stats, StoreError> {
        both!(self, s => s.stats().await)
    }
}
