//! The injectable clock: system time in production, fixed time in tests.

use std::sync::Arc;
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
}
