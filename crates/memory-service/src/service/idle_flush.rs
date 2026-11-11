use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use memory_core::access::{AccessContext, Capabilities};
use memory_store::locator::sha256_hex;
use memory_store::pending::PendingBuffer;
use memory_store::port::StorageLike;
use memory_store::registry::{list_state_files, read_state};

use crate::buffer::Role;
use crate::ingest_queue::read_journal_since;

use super::MemoryService;
use super::buffer::PendingEntry;
use super::observe::ObserveRequest;

pub const IDLE_FLUSH_INTERVAL: Duration = Duration::from_secs(60);

pub const BACKOFF_BASE_MS: f64 = 60_000.0;
pub const BACKOFF_CAP_MS: f64 = 1_800_000.0;
pub const MAX_ATTEMPTS: u32 = 8;
pub const MAX_FLUSH_PER_TICK: usize = 8;
pub const RECOVER_MAX_AGE_MS: f64 = 86_400_000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Backoff {
    pub fails: u32,
    pub next_ms: f64,
    pub parked: bool,
}

pub(crate) type Backoffs = HashMap<String, Backoff>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    pub registered: usize,
    pub stale: usize,
    pub unmatched: usize,
}

#[must_use]
pub fn backoff_delay_ms(fails: u32, key: &str) -> f64 {
    let exp = BACKOFF_BASE_MS * 2f64.powi(fails.saturating_sub(1).min(20) as i32);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    fails.hash(&mut h);
    let jitter = (h.finish() % 41) as f64 / 100.0 - 0.2;
    exp.min(BACKOFF_CAP_MS) * (1.0 + jitter)
}

#[derive(Clone)]
pub(crate) struct SavedAccess {
    token_id: String,
    read_namespaces: Vec<String>,
    write_namespace: String,
    capabilities: Capabilities,
}

impl SavedAccess {
    fn context(&self) -> AccessContext<'_> {
        AccessContext {
            token_id: &self.token_id,
            read_namespaces: &self.read_namespaces,
            write_namespace: &self.write_namespace,
            capabilities: self.capabilities,
        }
    }
}

pub(crate) type Writers = HashMap<String, (SavedAccess, ObserveRequest)>;

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) fn remember_writer(
        &self,
        key: &str,
        context: &AccessContext<'_>,
        req: &ObserveRequest,
    ) {
        let flush = ObserveRequest {
            role: Role::User,
            content: String::new(),
            flush: true,
            turn_id: None,
            ..req.clone()
        };
        self.backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        self.writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key.to_owned(),
                (
                    SavedAccess {
                        token_id: context.token_id.to_owned(),
                        read_namespaces: context.read_namespaces.to_vec(),
                        write_namespace: context.write_namespace.to_owned(),
                        capabilities: context.capabilities,
                    },
                    flush,
                ),
            );
    }

    fn waiting(&self, key: &str, now_ms: f64) -> bool {
        self.backoff
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .is_some_and(|b| b.parked || now_ms < b.next_ms)
    }

    fn note_failure(&self, key: &str, session_key: &str, prior: Backoff, now_ms: f64) {
        let mut map = self.backoff.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key.to_owned()).or_default();

        *entry = prior;
        entry.fails += 1;

        if entry.fails >= MAX_ATTEMPTS {
            entry.parked = true;
            eprintln!(
                "memory: idle flush parked sessionKey={session_key} after {} failures; it stays pending until the session observes again or the daemon restarts",
                entry.fails
            );
        } else {
            entry.next_ms = now_ms + backoff_delay_ms(entry.fails, key);
        }
    }

    /// Extracts every buffer older than `buffer_max_minutes` through the
    /// explicit flush path, skipping keys that are backing off and flushing at
    /// most `MAX_FLUSH_PER_TICK` per call; returns how many it flushed.
    pub async fn flush_idle(&self, now_ms: f64) -> usize {
        let max_ms = match self.ingest_policy().await {
            Ok(policy) => policy.buffer.buffer_max_minutes * 60_000.0,
            Err(_) => return 0,
        };
        let writers: Vec<(String, (SavedAccess, ObserveRequest))> = self
            .writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut flushed = 0;
        let mut tried = 0;
        for (key, (access, req)) in writers {
            let opened = self.buffer.lock().snapshot(&key).map(|e| e.opened_at_ms);
            let Some(opened) = opened else {
                self.writers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                self.backoff
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                continue;
            };
            if now_ms - opened < max_ms || self.waiting(&key, now_ms) {
                continue;
            }
            if tried >= MAX_FLUSH_PER_TICK {
                break;
            }
            tried += 1;
            let prior = self
                .backoff
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .copied()
                .unwrap_or_default();
            match self.observe(&access.context(), &req).await {
                Ok(_) => {
                    flushed += 1;
                    self.backoff
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&key);
                }
                Err(err) => {
                    eprintln!(
                        "memory: idle flush failed sessionKey={} error={err}",
                        req.session_key
                    );
                    self.note_failure(&key, &req.session_key, prior, now_ms);
                }
            }
        }
        flushed
    }

    /// Registers the idle flush for pending batches that survived a restart:
    /// the pending file is named by a hash of `namespace NUL sessionKey`, so
    /// the plain key comes back from the ingest journal's `observed` entries
    /// and is accepted only when it hashes to the file's name. Batches older
    /// than `RECOVER_MAX_AGE_MS` are left alone and counted.
    pub async fn recover_pending(&self, now_ms: f64) -> Recovered {
        let mut out = Recovered::default();
        let dir = self.data_dir.join("state").join("pending");
        let Ok(names) = list_state_files(&dir).await else {
            return out;
        };
        let mut fresh: Vec<(String, PendingEntry)> = Vec::new();

        for name in names {
            let Some(hash) = name.strip_suffix(".json") else {
                continue;
            };
            let Ok(Some(raw)) = read_state(&dir.join(&name)).await else {
                continue;
            };
            let Ok(entry) = serde_json::from_str::<PendingEntry>(&raw) else {
                continue;
            };
            let opened = entry.opened_at_ms.as_f64().unwrap_or(0.0);

            if now_ms - opened > RECOVER_MAX_AGE_MS {
                out.stale += 1;
            } else {
                fresh.push((hash.to_owned(), entry));
            }
        }

        if fresh.is_empty() {
            return out;
        }

        let mut seen: HashMap<String, (String, String, Option<String>)> = HashMap::new();

        for ns in &self.cfg.namespaces {
            let since = now_ms - RECOVER_MAX_AGE_MS;
            let Ok(rows) = read_journal_since(&self.data_dir, &ns.name, since).await else {
                continue;
            };

            for row in rows.into_iter().filter(|r| r.stage == "observed") {
                seen.insert(
                    row.observation_id,
                    (row.namespace, row.session_key, row.token_id),
                );
            }
        }

        for (hash, entry) in fresh {
            let found = entry.observation_ids.iter().find_map(|id| {
                let (ns, sk, tok) = seen.get(id)?;
                let key = format!("{ns}\u{0}{sk}");

                (sha256_hex(&key) == hash).then(|| (key, ns.clone(), sk.clone(), tok.clone()))
            });
            let Some((key, ns, sk, tok)) = found else {
                out.unmatched += 1;
                continue;
            };

            if self.buffer.lock().snapshot(&key).is_none() {
                PendingBuffer::restore(&*self.buffer, &key, Some(entry));
            }

            let reads = vec![ns.clone()];
            let ctx = AccessContext {
                token_id: tok.as_deref().unwrap_or("local"),
                read_namespaces: &reads,
                write_namespace: &ns,
                capabilities: Capabilities::default(),
            };
            let req = ObserveRequest {
                workspace: None,
                session_key: sk,
                role: Role::User,
                content: String::new(),
                flush: true,
                agent: None,
                observed_at: None,
                turn_id: None,
            };

            self.remember_writer(&key, &ctx, &req);
            out.registered += 1;
        }

        eprintln!(
            "memory: pending recovery registered={} stale={} unmatched={}",
            out.registered, out.stale, out.unmatched
        );

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schedule_doubles_within_jitter_and_stops_at_the_cap() {
        let near = |got: f64, want: f64| (got - want).abs() <= want * 0.2 + 1e-6;

        for (fails, want) in [
            (1, 60_000.0),
            (2, 120_000.0),
            (3, 240_000.0),
            (4, 480_000.0),
            (5, 960_000.0),
        ] {
            assert!(near(backoff_delay_ms(fails, "k"), want), "{fails}");
        }

        for fails in [6, 7, 20, u32::MAX] {
            assert!(
                near(backoff_delay_ms(fails, "k"), BACKOFF_CAP_MS),
                "{fails}"
            );
        }
    }

    #[test]
    fn the_jitter_is_stable_per_key_and_attempt_and_differs_across_keys() {
        assert_eq!(backoff_delay_ms(3, "a"), backoff_delay_ms(3, "a"));

        let spread: std::collections::HashSet<u64> = (0..30)
            .map(|i| backoff_delay_ms(3, &format!("key-{i}")).to_bits())
            .collect();

        assert!(spread.len() > 5);
    }

    #[test]
    fn a_zero_failure_count_stays_within_the_first_gap() {
        let got = backoff_delay_ms(0, "k");

        assert!((got - BACKOFF_BASE_MS).abs() <= BACKOFF_BASE_MS * 0.2 + 1e-6);
    }
}
