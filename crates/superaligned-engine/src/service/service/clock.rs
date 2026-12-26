use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::core::temporal::iso_instant;

pub type NowFn = Arc<dyn Fn() -> String + Send + Sync>;
pub type MsFn = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Clone)]
pub struct Clock {
    pub now: NowFn,
    pub wall_ms: MsFn,
    pub mono_ms: MsFn,
}

fn epoch_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

impl Clock {
    #[must_use]
    pub fn system() -> Self {
        let start = Instant::now();
        Self {
            now: Arc::new(|| iso_instant(epoch_ms()).unwrap_or_default()),
            wall_ms: Arc::new(epoch_ms),
            mono_ms: Arc::new(move || start.elapsed().as_secs_f64() * 1000.0),
        }
    }

    #[must_use]
    pub fn fixed(iso: &str, ms: f64) -> Self {
        let iso = iso.to_owned();
        Self {
            now: Arc::new(move || iso.clone()),
            wall_ms: Arc::new(move || ms),
            mono_ms: Arc::new(|| 0.0),
        }
    }

    #[cfg(test)]
    pub(crate) fn moving(start_ms: f64, step_ms: u64) -> Self {
        let reads = Arc::new(AtomicU64::new(0));
        let read = Arc::clone(&reads);
        let at = move |n: u64| start_ms + (n * step_ms) as f64;
        Self {
            now: Arc::new(move || {
                iso_instant(at(reads.fetch_add(1, Ordering::SeqCst))).unwrap_or_default()
            }),
            wall_ms: Arc::new(move || at(read.load(Ordering::SeqCst))),
            mono_ms: Arc::new(|| 0.0),
        }
    }
}
