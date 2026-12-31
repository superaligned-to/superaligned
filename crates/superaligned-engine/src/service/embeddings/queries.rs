use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinSet;

use super::EmbeddingRuntime;
use super::client::truncate_embed_input;

pub(super) const MAX_QUERIES: usize = 128;
const MAX_AGE: Duration = Duration::from_secs(60 * 60);
pub const RECALL_WAIT: Duration = Duration::from_millis(2500);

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
    expires: Instant,
    used: Instant,
}

impl Waiter {
    async fn answer(&mut self) -> Answer {
        match self.answer.wait_for(Option::is_some).await.as_deref() {
            Ok(Some(answer)) => answer.clone(),
            _ => Err("the embedding call ended without an answer".to_owned()),
        }
    }
}

impl Query {
    fn join(&self, now: Instant) -> Option<Waiter> {
        if now >= self.expires {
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
    late: Arc<AsyncMutex<()>>,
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
    pub async fn embed(
        &self,
        runtime: &Arc<EmbeddingRuntime>,
        text: &str,
        until: Instant,
    ) -> Answer {
        let mut waiter = self.waiter(runtime, text);
        if let Ok(answer) = tokio::time::timeout_at(until.into(), waiter.answer()).await {
            return answer;
        }
        if let Ok(only_one) = Arc::clone(&self.late).try_lock_owned() {
            tokio::spawn(async move {
                let _only_one = only_one;
                let _ = waiter.answer().await;
            });
        }
        Err("the query vector did not arrive in the time a recall waits for it".to_owned())
    }

    pub fn clear(&self) {
        self.queries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    pub(crate) fn forget_old(&self) {
        let now = Instant::now();
        self.queries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, query| query.join(now).is_some());
    }

    fn waiter(&self, runtime: &Arc<EmbeddingRuntime>, text: &str) -> Waiter {
        self.forget_old();
        let key = key(runtime, text);
        let now = Instant::now();
        let mut queries = self.queries.lock().unwrap_or_else(PoisonError::into_inner);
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
                expires: now + MAX_AGE,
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
    use serde_json::json;

    use super::*;
    use crate::core::compat::Env;
    use crate::service::config::parse_config;
    use crate::service::service::{GraphServices, ServiceDeps};
    use crate::store::postgres::Graphs;
    use crate::store::testing::temp_dir;

    #[test]
    fn only_a_recent_vector_or_a_call_still_in_flight_is_reused() {
        let (tx, answer) = watch::channel(None);
        let asked = Instant::now();
        let call = Arc::new(Call::new());
        let query = Query {
            answer,
            call: Arc::downgrade(&call),
            expires: asked + MAX_AGE,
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

    #[tokio::test]
    async fn old_vectors_leave_memory_on_a_graph_that_gets_no_more_queries() {
        let dir = temp_dir("memory-query-age-");
        let cfg = parse_config(
            &json!({
                "database_url": dir.database_url(),
                "embeddings": {
                    "enabled": true,
                    "mode": "openai",
                    "base_url": "http://127.0.0.1:9/v1",
                    "model": "mock-embed-v1"
                }
            }),
            &Env::new(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let graphs = Arc::new(GraphServices::new(
            Arc::new(Graphs::new(dir.store().clone())),
            ServiceDeps::new(cfg, Arc::new(dir.storage())),
        ));
        let svc = graphs
            .get("default")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let now = Instant::now();
        let (_tx, answer) = watch::channel(Some(Ok(Arc::from([1.0]))));
        for (id, expires) in [(1, now), (2, now + MAX_AGE)] {
            svc.queries
                .queries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(
                    [id; 32],
                    Query {
                        answer: answer.clone(),
                        call: Weak::new(),
                        expires,
                        used: now,
                    },
                );
        }

        let (stop, stopped) = watch::channel(false);
        let background =
            Arc::clone(graphs.embeddings()).spawn_background_loop(Arc::clone(&graphs), stopped);
        let kept = || -> Vec<Key> {
            let queries = svc
                .queries
                .queries
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            queries.keys().copied().collect()
        };
        for _ in 0..500 {
            if kept().len() < 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(kept(), [[2; 32]]);
        stop.send_replace(true);
        background.await.unwrap_or_else(|e| panic!("{e}"));
    }
}
