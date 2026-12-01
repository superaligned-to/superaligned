use crate::core::log;
use serde_json::Value;
use std::sync::atomic::Ordering;

use crate::store::port::StorageLike;

use super::MemoryService;

impl<S: StorageLike + 'static> MemoryService<S> {
    pub fn begin_warm(&self) {
        self.warming.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_warming(&self) -> bool {
        self.warming.load(Ordering::Acquire)
    }

    pub async fn warm(&self, ns: &str) -> Vec<(&'static str, f64)> {
        let mono = self.clock.mono_ms.clone();
        let mut laps = Vec::new();
        let at = mono();
        if let Err(err) = self.projections.get(&*self.storage, ns).await {
            log::warn(
                "service",
                "warm-up projection failed",
                &[("error", Value::String(err.to_string()))],
            );
        }
        laps.push(("projection", mono() - at));
        self.warming.store(false, Ordering::Release);
        laps
    }
}
