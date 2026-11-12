use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::reply::Reply;

const MAX_TTL_SECS: u64 = 60;
const MAX_ENTRIES: usize = 256;

const HEAVY: [&str; 6] = [
    "GET /v1/memories/counts",
    "GET /v1/activity",
    "GET /v1/ingest-log/health",
    "GET /v1/overview",
    "GET /v1/recalls",
    "GET /v1/graph",
];

type Slot = Arc<tokio::sync::Mutex<Option<(Instant, Reply)>>>;

#[derive(Default)]
pub struct Swr {
    slots: Mutex<HashMap<String, Slot>>,
}

#[must_use]
pub fn ttl_of(key: &str, header: Option<&str>) -> Option<Duration> {
    if !HEAVY.contains(&key) {
        return None;
    }
    let secs = header?.trim().parse::<u64>().ok()?;
    (secs > 0).then(|| Duration::from_secs(secs.min(MAX_TTL_SECS)))
}

impl Swr {
    pub fn clear(&self) {
        self.slots.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    fn slot(&self, id: &str) -> Slot {
        let mut g = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        if g.len() >= MAX_ENTRIES && !g.contains_key(id) {
            g.clear();
        }
        g.entry(id.to_owned()).or_default().clone()
    }

    pub async fn get_or<F, Fut>(&self, id: &str, ttl: Duration, fill: F) -> Reply
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Reply>,
    {
        let slot = self.slot(id);
        let mut g = slot.lock().await;
        if let Some((at, reply)) = g.as_ref()
            && at.elapsed() < ttl
        {
            let age = at.elapsed().as_secs().to_string();
            return reply
                .clone()
                .with_header(&memory_core::compat::header_name("cache"), &age)
                .with_header(&memory_core::compat::old_header_name("cache"), &age);
        }
        let reply = fill().await;
        if reply.status == 200 {
            *g = Some((Instant::now(), reply.clone()));
        }
        reply
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn ok(body: &str) -> Reply {
        Reply::json(
            200,
            &memory_core::js_json::JsonValue::String(body.to_owned()),
        )
    }

    #[test]
    fn only_opted_in_heavy_routes_cache() {
        assert!(ttl_of("GET /v1/activity", None).is_none());
        assert!(ttl_of("GET /v1/memories", Some("10")).is_none());
        assert_eq!(
            ttl_of("GET /v1/activity", Some("999")),
            Some(Duration::from_secs(MAX_TTL_SECS))
        );
        assert!(ttl_of("GET /v1/activity", Some("0")).is_none());
    }

    #[tokio::test]
    async fn concurrent_fills_run_once_and_errors_are_not_cached() {
        let swr = Arc::new(Swr::default());
        let n = Arc::new(AtomicUsize::new(0));
        let mut hs = Vec::new();
        for _ in 0..8 {
            let (swr, n) = (swr.clone(), n.clone());
            hs.push(tokio::spawn(async move {
                swr.get_or("k", Duration::from_secs(5), || async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    n.fetch_add(1, Ordering::SeqCst);
                    ok("a")
                })
                .await
            }));
        }
        for h in hs {
            assert_eq!(h.await.unwrap_or_else(|e| panic!("{e}")).status, 200);
        }
        assert_eq!(n.load(Ordering::SeqCst), 1);
        let bad = swr
            .get_or("e", Duration::from_secs(5), || async { Reply::empty(500) })
            .await;
        assert_eq!(bad.status, 500);
        let again = swr
            .get_or("e", Duration::from_secs(5), || async { ok("b") })
            .await;
        assert!(again.headers.iter().all(|(k, _)| !k.ends_with("-cache")));
    }

    #[tokio::test]
    async fn clear_drops_entries() {
        let swr = Swr::default();
        swr.get_or("k", Duration::from_secs(5), || async { ok("a") })
            .await;
        swr.clear();
        let r = swr
            .get_or("k", Duration::from_secs(5), || async { ok("b") })
            .await;
        assert!(r.headers.iter().all(|(k, _)| !k.ends_with("-cache")));
    }
}
