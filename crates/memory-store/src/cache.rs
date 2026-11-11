//! Disposable storage acceleration: the no-op cache and the bounded memory cache.
//!
//! Ported from `apps/server/src/persistence/cache.ts`. Semantics preserved
//! deliberately: a fixed 30 s default TTL, a
//! bounded entry count and byte budget over UTF-8 lengths including the key,
//! least-recently-read eviction, and the rule that an oversized replacement
//! deletes the old value rather than leaving a stale body behind.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::port::Cache;

const MAX_KEY_BYTES: u64 = 4096;
const DEFAULT_VALUE_BYTES: u64 = 256 * 1024;
const DEFAULT_TTL_MS: u64 = 30_000;
const DEFAULT_MAX_ENTRIES: u64 = 1000;
const DEFAULT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// `positive` in the Node port: an absent, zero or negative knob falls back.
fn positive(value: Option<u64>, fallback: u64) -> u64 {
    match value {
        Some(value) if value > 0 => value,
        _ => fallback,
    }
}

/// A clock in epoch milliseconds; tests inject a deterministic one.
pub type NowFn = Arc<dyn Fn() -> u64 + Send + Sync>;

#[derive(Clone, Default)]
pub struct MemoryCacheOptions {
    pub ttl_ms: Option<u64>,
    pub max_entries: Option<u64>,
    pub max_bytes: Option<u64>,
    pub max_value_bytes: Option<u64>,
    pub now: Option<NowFn>,
}

/// The disabled cache: `createNoopCache` never retains anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopCache;

impl Cache for NoopCache {
    async fn get(&self, _key: &str) -> Option<String> {
        None
    }

    async fn set(&self, _key: &str, _value: &str) {}

    async fn delete(&self, _key: &str) {}

    async fn close(&self) {}
}

struct Entry {
    value: String,
    expires_at: u64,
    bytes: u64,
    seq: u64,
}

struct Inner {
    entries: HashMap<String, Entry>,
    /// Insertion order of live entries; a read moves its key to the back, the
    /// way the Node `Map` delete/re-set pairs do.
    order: BTreeMap<u64, String>,
    tick: u64,
    bytes: u64,
    closed: bool,
}

/// `createMemoryCache`: entries expire without extending their TTL on reads,
/// eviction is least-recently-read, and the byte budget covers keys and values.
pub struct MemoryCache {
    inner: Mutex<Inner>,
    ttl_ms: u64,
    max_entries: u64,
    max_bytes: u64,
    max_value_bytes: u64,
    now: NowFn,
}

impl MemoryCache {
    #[must_use]
    pub fn new(options: MemoryCacheOptions) -> Self {
        Self {
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: BTreeMap::new(),
                tick: 0,
                bytes: 0,
                closed: false,
            }),
            ttl_ms: positive(options.ttl_ms, DEFAULT_TTL_MS),
            max_entries: positive(options.max_entries, DEFAULT_MAX_ENTRIES),
            max_bytes: positive(options.max_bytes, DEFAULT_MAX_BYTES),
            max_value_bytes: positive(options.max_value_bytes, DEFAULT_VALUE_BYTES),
            now: options.now.unwrap_or_else(|| {
                Arc::new(|| {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |duration| duration.as_millis() as u64)
                })
            }),
        }
    }

    fn remove(inner: &mut Inner, key: &str) {
        if let Some(entry) = inner.entries.remove(key) {
            inner.bytes -= entry.bytes;
            inner.order.remove(&entry.seq);
        }
    }
}

impl Cache for MemoryCache {
    async fn get(&self, key: &str) -> Option<String> {
        let now = (self.now)();
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        let entry = inner.entries.get(key)?;
        if entry.expires_at <= now {
            Self::remove(&mut inner, key);
            return None;
        }
        let value = entry.value.clone();
        let seq = entry.seq;
        let bytes = entry.bytes;
        let expires_at = entry.expires_at;
        inner.order.remove(&seq);
        inner.tick += 1;
        let seq = inner.tick;
        inner.order.insert(seq, key.to_owned());
        inner.entries.insert(
            key.to_owned(),
            Entry {
                value: value.clone(),
                expires_at,
                bytes,
                seq,
            },
        );
        Some(value)
    }

    async fn set(&self, key: &str, value: &str) {
        let now = (self.now)();
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        Self::remove(&mut inner, key);
        if inner.closed {
            return;
        }
        let key_bytes = key.len() as u64;
        let value_bytes = value.len() as u64;
        let size = key_bytes + value_bytes;
        if key_bytes > MAX_KEY_BYTES || value_bytes > self.max_value_bytes || size > self.max_bytes
        {
            return;
        }
        while inner.entries.len() as u64 >= self.max_entries || inner.bytes + size > self.max_bytes
        {
            let Some((seq, oldest)) = inner
                .order
                .iter()
                .next()
                .map(|(seq, key)| (*seq, key.clone()))
            else {
                break;
            };
            inner.order.remove(&seq);
            Self::remove(&mut inner, &oldest);
        }
        inner.tick += 1;
        let seq = inner.tick;
        inner.bytes += size;
        inner.order.insert(seq, key.to_owned());
        inner.entries.insert(
            key.to_owned(),
            Entry {
                value: value.to_owned(),
                expires_at: now + self.ttl_ms,
                bytes: size,
                seq,
            },
        );
    }

    async fn delete(&self, key: &str) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        Self::remove(&mut inner, key);
    }

    async fn close(&self) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        inner.closed = true;
        inner.entries.clear();
        inner.order.clear();
        inner.bytes = 0;
    }
}

/// Which cache implementation a handle is, for tests and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheKind {
    Noop,
    Memory,
}

/// The closed set of cache implementations a store can hold. `Cache` is not
/// object-safe (its methods return `impl Future`), so runtime dispatch is an
/// enum, exactly as `registry::AnyStateStore` dispatches state backends.
pub enum AnyCache {
    Noop(NoopCache),
    Memory(MemoryCache),
}

impl AnyCache {
    #[must_use]
    pub fn kind(&self) -> CacheKind {
        match self {
            AnyCache::Noop(_) => CacheKind::Noop,
            AnyCache::Memory(_) => CacheKind::Memory,
        }
    }

    pub async fn get(&self, key: &str) -> Option<String> {
        match self {
            AnyCache::Noop(cache) => cache.get(key).await,
            AnyCache::Memory(cache) => cache.get(key).await,
        }
    }

    pub async fn set(&self, key: &str, value: &str) {
        match self {
            AnyCache::Noop(cache) => cache.set(key, value).await,
            AnyCache::Memory(cache) => cache.set(key, value).await,
        }
    }

    pub async fn delete(&self, key: &str) {
        match self {
            AnyCache::Noop(cache) => cache.delete(key).await,
            AnyCache::Memory(cache) => cache.delete(key).await,
        }
    }

    pub async fn close(&self) {
        match self {
            AnyCache::Noop(cache) => cache.close().await,
            AnyCache::Memory(cache) => cache.close().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn clock() -> (Arc<AtomicU64>, NowFn) {
        let ticks = Arc::new(AtomicU64::new(0));
        let handle = Arc::clone(&ticks);
        (ticks, Arc::new(move || handle.load(Ordering::SeqCst)))
    }

    #[tokio::test]
    async fn memory_cache_expires_entries_without_extending_ttl_on_reads() {
        let (ticks, now) = clock();
        let cache = MemoryCache::new(MemoryCacheOptions {
            ttl_ms: Some(10),
            now: Some(now),
            ..Default::default()
        });
        cache.set("a", "value").await;
        ticks.store(9, Ordering::SeqCst);
        assert_eq!(cache.get("a").await, Some("value".to_owned()));
        ticks.store(10, Ordering::SeqCst);
        assert_eq!(cache.get("a").await, None, "a read must not extend the TTL");
    }

    #[tokio::test]
    async fn memory_cache_evicts_least_recently_read_entries() {
        let cache = MemoryCache::new(MemoryCacheOptions {
            max_entries: Some(2),
            ..Default::default()
        });
        cache.set("a", "one").await;
        cache.set("b", "two").await;
        assert_eq!(cache.get("a").await, Some("one".to_owned()));
        cache.set("c", "three").await;
        assert_eq!(cache.get("b").await, None, "b is the least recently read");
        assert_eq!(cache.get("a").await, Some("one".to_owned()));
    }

    #[tokio::test]
    async fn memory_cache_bounds_utf8_bytes_including_keys() {
        let cache = MemoryCache::new(MemoryCacheOptions {
            max_bytes: Some(10),
            max_value_bytes: Some(4),
            ..Default::default()
        });
        // Two two-byte characters plus a one-byte key exceed the byte budget.
        cache.set("a", "éé").await;
        cache.set("b", "1234").await;
        cache.set("c", "12").await;
        assert_eq!(cache.get("a").await, None);
        // An oversized replacement is rejected and does not leave the old
        // value standing.
        cache.set("b", "12345").await;
        assert_eq!(cache.get("b").await, None);
        cache.delete("c").await;
        assert_eq!(cache.get("c").await, None);
    }

    #[tokio::test]
    async fn memory_cache_stops_retaining_after_close() {
        let cache = MemoryCache::new(MemoryCacheOptions::default());
        cache.set("a", "value").await;
        cache.close().await;
        assert_eq!(cache.get("a").await, None);
        cache.set("new", "x").await;
        assert_eq!(cache.get("new").await, None);
    }

    #[tokio::test]
    async fn a_disabled_cache_does_not_retain_data() {
        let cache = NoopCache;
        cache.set("a", "secret").await;
        assert_eq!(cache.get("a").await, None);
        cache.delete("a").await;
        cache.close().await;
    }

    #[tokio::test]
    async fn the_memory_arm_dispatches_through_the_cache_enum() {
        let cache = AnyCache::Memory(MemoryCache::new(MemoryCacheOptions::default()));
        assert_eq!(cache.kind(), CacheKind::Memory);
        cache.set("a", "value").await;
        assert_eq!(cache.get("a").await, Some("value".to_owned()));
        cache.delete("a").await;
        assert_eq!(cache.get("a").await, None);
        cache.close().await;
    }
}
