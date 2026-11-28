//! Ingest queue constants and metrics gauges.

use crate::store::ingest_queue::IngestQueueStore as _;
use crate::store::port::StorageLike;
use crate::store::queue_any::queue_store;

use super::MemoryService;

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn publish_queue_gauges(&self) {
        let Ok(store) = queue_store(&self.data_dir) else {
            return;
        };
        let Ok(st) = store.stats().await else {
            return;
        };
        let age = st
            .oldest_queued_ms
            .map_or(0.0, |ms| (self.now_ms() - ms).max(0) as f64 / 1000.0);
        crate::core::metrics::set("bfm_ingest_queue_depth", &[], st.queued as f64);
        crate::core::metrics::set("bfm_ingest_queue_oldest_queued_age_seconds", &[], age);
    }
}
