use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::EmbeddingRuntime;
use super::client::truncate_embed_input;

pub(super) const MAX_QUERIES: usize = 128;
const MAX_AGE: Duration = Duration::from_secs(60 * 60);

type Key = [u8; 32];
type Answer = Result<Arc<[f32]>, String>;
type Call = JoinSet<()>;

struct Waiter {
    answer: watch::Receiver<Option<Answer>>,
    _call: Option<Arc<Call>>,
}

struct Query {
    answer: watch::Receiver<Option<Answer>>,
    call: Weak<Call>,
    asked: Instant,
    used: Instant,
}

impl Query {
    fn join(&self, now: Instant) -> Option<Waiter> {
        if now.saturating_duration_since(self.asked) >= MAX_AGE {
            return None;
        }
        let call = self.call.upgrade();
        let reusable = match &*self.answer.borrow() {
            Some(answer) => answer.is_ok(),
            None => call.is_some(),
        };
        reusable.then(|| Waiter {
            answer: self.answer.clone(),
            _call: call,
        })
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
        let mut waiter = self.waiter(runtime, text);
        match waiter.answer.wait_for(Option::is_some).await.as_deref() {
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

    fn waiter(&self, runtime: &Arc<EmbeddingRuntime>, text: &str) -> Waiter {
        let key = key(runtime, text);
        let now = Instant::now();
        let mut queries = self.queries.lock().unwrap_or_else(PoisonError::into_inner);
        queries.retain(|_, query| query.join(now).is_some());
        if let Some(query) = queries.get_mut(&key)
            && let Some(waiter) = query.join(now)
        {
            query.used = now;
            return waiter;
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
        let (runtime, text) = (Arc::clone(runtime), truncate_embed_input(text));
        let mut call = Call::new();
        call.spawn(async move {
            tx.send_replace(Some(runtime.embed_query(&text).await.map(Arc::from)));
        });
        let call = Arc::new(call);
        queries.insert(
            key,
            Query {
                answer: answer.clone(),
                call: Arc::downgrade(&call),
                asked: now,
                used: now,
            },
        );
        Waiter {
            answer,
            _call: Some(call),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_recent_vector_or_a_call_still_in_flight_is_reused() {
        let (tx, answer) = watch::channel(None);
        let asked = Instant::now();
        let call = Arc::new(Call::new());
        let query = Query {
            answer,
            call: Arc::downgrade(&call),
            asked,
            used: asked,
        };
        assert!(query.join(asked).is_some());
        drop(call);
        assert!(query.join(asked).is_none());
        tx.send_replace(Some(Ok(Arc::from([1.0]))));
        assert!(query.join(asked).is_some());
        assert!(query.join(asked + MAX_AGE).is_none());
        tx.send_replace(Some(Err("provider down".to_owned())));
        assert!(query.join(asked).is_none());
    }
}
