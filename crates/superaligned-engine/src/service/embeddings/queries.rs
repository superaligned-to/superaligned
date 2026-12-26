use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::EmbeddingRuntime;

pub(super) const MAX_QUERIES: usize = 128;
const MAX_AGE: Duration = Duration::from_secs(60 * 60);

type Key = [u8; 32];
type Answer = Result<Arc<[f32]>, String>;

struct Query {
    answer: watch::Receiver<Option<Answer>>,
    asked: Instant,
    used: Instant,
}

impl Query {
    fn reusable(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.asked) < MAX_AGE
            && match &*self.answer.borrow() {
                Some(answer) => answer.is_ok(),
                None => self.answer.has_changed().is_ok(),
            }
    }
}

#[derive(Default)]
pub struct QueryVectors {
    queries: Mutex<HashMap<Key, Query>>,
}

fn key(runtime: &EmbeddingRuntime, text: &str) -> Key {
    let cfg = runtime.config();
    let mut hash = Sha256::new();
    for part in [
        cfg.effective_base_url().unwrap_or_default().as_str(),
        cfg.model_identity().as_str(),
        text,
    ] {
        hash.update(part.len().to_le_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

impl QueryVectors {
    pub async fn embed(&self, runtime: &Arc<EmbeddingRuntime>, text: &str) -> Answer {
        let mut answer = self.answer(runtime, text);
        match answer.wait_for(Option::is_some).await.as_deref() {
            Ok(Some(answer)) => answer.clone(),
            _ => Err("the embedding call ended without an answer".to_owned()),
        }
    }

    pub fn clear(&self) {
        self.queries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    fn answer(
        &self,
        runtime: &Arc<EmbeddingRuntime>,
        text: &str,
    ) -> watch::Receiver<Option<Answer>> {
        let key = key(runtime, text);
        let now = Instant::now();
        let mut queries = self.queries.lock().unwrap_or_else(PoisonError::into_inner);
        queries.retain(|_, query| query.reusable(now));
        if let Some(query) = queries.get_mut(&key) {
            query.used = now;
            return query.answer.clone();
        }
        if queries.len() >= MAX_QUERIES
            && let Some(oldest) = queries
                .iter()
                .min_by_key(|(_, query)| query.used)
                .map(|(key, _)| *key)
        {
            queries.remove(&oldest);
        }
        let (tx, answer) = watch::channel(None);
        queries.insert(
            key,
            Query {
                answer: answer.clone(),
                asked: now,
                used: now,
            },
        );
        drop(queries);
        let (runtime, text) = (Arc::clone(runtime), text.to_owned());
        tokio::spawn(async move {
            tx.send_replace(Some(runtime.embed_query(&text).await.map(Arc::from)));
        });
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_recent_vector_or_a_call_still_in_flight_is_reused() {
        let (tx, answer) = watch::channel(None);
        let asked = Instant::now();
        let query = Query {
            answer,
            asked,
            used: asked,
        };
        assert!(query.reusable(asked));
        tx.send_replace(Some(Ok(Arc::from([1.0]))));
        assert!(query.reusable(asked));
        assert!(!query.reusable(asked + MAX_AGE));
        tx.send_replace(Some(Err("provider down".to_owned())));
        assert!(!query.reusable(asked));
        tx.send_replace(None);
        drop(tx);
        assert!(!query.reusable(asked));
    }
}
