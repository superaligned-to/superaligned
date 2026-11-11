use std::path::Path;
use std::sync::Arc;

use crate::ingest_queue::{
    Claim, EnqueueError, Enqueued, Failure, Group, IngestQueueStore, Item, NewItem, Stats, Status,
};
use crate::port::StoreError;
use crate::registry::{AnyStateStore, state_resource};

macro_rules! both {
    ($self:ident, $s:ident => $call:expr) => {
        match $self {
            AnyStateStore::Postgres($s) => $call,
            AnyStateStore::Sqlite($s) => $call,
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

    async fn claim(
        &self,
        filter: Claim<'_>,
        limit: usize,
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<Vec<Item>, StoreError> {
        both!(self, s => s.claim(filter, limit, worker, lease_ms, now_ms).await)
    }

    async fn claim_ids(
        &self,
        ids: &[i64],
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<u64, StoreError> {
        both!(self, s => s.claim_ids(ids, worker, lease_ms, now_ms).await)
    }

    async fn groups(
        &self,
        kind: &str,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<Group>, StoreError> {
        both!(self, s => s.groups(kind, now_ms, limit).await)
    }

    async fn complete(&self, ids: &[i64], now_ms: i64) -> Result<u64, StoreError> {
        both!(self, s => s.complete(ids, now_ms).await)
    }

    async fn fail(
        &self,
        ids: &[i64],
        error: &str,
        now_ms: i64,
        max_attempts: u32,
        base_ms: i64,
    ) -> Result<Failure, StoreError> {
        both!(self, s => s.fail(ids, error, now_ms, max_attempts, base_ms).await)
    }

    async fn release(&self, ids: &[i64], now_ms: i64) -> Result<u64, StoreError> {
        both!(self, s => s.release(ids, now_ms).await)
    }

    async fn extend(
        &self,
        ids: &[i64],
        worker: &str,
        lease_ms: i64,
        now_ms: i64,
    ) -> Result<u64, StoreError> {
        both!(self, s => s.extend(ids, worker, lease_ms, now_ms).await)
    }

    async fn release_expired(&self, now_ms: i64, max_attempts: u32) -> Result<u64, StoreError> {
        both!(self, s => s.release_expired(now_ms, max_attempts).await)
    }

    async fn stats(&self, namespace: Option<&str>) -> Result<Stats, StoreError> {
        both!(self, s => s.stats(namespace).await)
    }

    async fn list(
        &self,
        status: Option<Status>,
        namespace: Option<&str>,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Item>, StoreError> {
        both!(self, s => s.list(status, namespace, after, limit).await)
    }

    async fn retry_failed(&self, namespace: Option<&str>, now_ms: i64) -> Result<u64, StoreError> {
        both!(self, s => s.retry_failed(namespace, now_ms).await)
    }

    async fn purge_done(&self, older_than_ms: i64) -> Result<u64, StoreError> {
        both!(self, s => s.purge_done(older_than_ms).await)
    }
}
