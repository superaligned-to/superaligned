//! Warming the read projection and the vector index at boot.

use crate::core::log;
use serde_json::Value;
use std::sync::atomic::Ordering;

use crate::store::port::StorageLike;
use crate::store::vectors::Owner;

use crate::service::embeddings::vector_store::vector_store_for;

use super::MemoryService;

pub(super) const WARMING: &str =
    "semantic search is warming up after start; lexical and graph recall only";

impl<S: StorageLike + 'static> MemoryService<S> {
    /// Marks the service cold: recall skips vector search until `warm` ends.
    pub fn begin_warm(&self) {
        self.warming.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_warming(&self) -> bool {
        self.warming.load(Ordering::Acquire)
    }

    /// Loads the projection and the vectors for `read`, then lets recall use
    /// vectors again. Answers how long each step took, in milliseconds.
    pub async fn warm(&self, read: &[String]) -> Vec<(&'static str, f64)> {
        let mono = self.clock.mono_ms.clone();
        let mut laps = Vec::new();
        let mut at = mono();
        if let Err(err) = self
            .projections
            .get(&*self.storage, &self.data_dir, read)
            .await
        {
            log::warn(
                "service",
                "warm-up projection failed",
                &[("error", Value::String(err.to_string()))],
            );
        }
        let now = mono();
        laps.push(("projection", now - at));
        at = now;
        if let Some(space) = self.embeddings.as_ref().and_then(|e| e.space().ok()) {
            let probe = vec![1.0; space.dimensions as usize];
            let nodes = vector_store_for(&self.data_dir, Owner::Node, &space);
            if let Err(err) = nodes.search(&probe, 1).await {
                log::warn(
                    "service",
                    "warm-up vector load failed",
                    &[("error", Value::String(err.to_string()))],
                );
            }
        }
        laps.push(("vectors", mono() - at));
        self.warming.store(false, Ordering::Release);
        laps
    }
}
