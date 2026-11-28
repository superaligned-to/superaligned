use bfm_core::log;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

use bfm_core::access::{GraphName, Origin};
use bfm_store::port::StorageLike;

use bfm_service::config::ingest::BUFFER_MAX_MINUTES;
use bfm_service::fault::Fault;

use crate::buffer::Role;

use super::observe::ObserveRequest;
use super::queue::join_all;
use super::{Worker, refused};

pub const IDLE_FLUSH_INTERVAL: Duration = Duration::from_secs(60);

pub(super) const MAX_FLUSH_PER_TICK: usize = 8;

pub(super) const WORKERS: usize = 4;

pub(crate) type Writers = HashMap<String, (GraphName, Origin, ObserveRequest)>;

impl<S: StorageLike + 'static> Worker<S> {
    pub(crate) fn remember_writer(
        &self,
        key: &str,
        graph: &GraphName,
        origin: &Origin,
        req: &ObserveRequest,
    ) {
        let flush = ObserveRequest {
            role: Role::User,
            content: String::new(),
            flush: true,
            turn_id: None,
            ..req.clone()
        };
        self.writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_owned(), (graph.clone(), origin.clone(), flush));
    }

    /// Extracts every buffer older than `buffer_max_minutes` through the
    /// explicit flush path, flushing at most `MAX_FLUSH_PER_TICK` per call;
    /// returns how many it flushed. A batch that fails goes back to the ingest
    /// queue with a backoff and returns to the buffer when it is due. A buffer
    /// whose origin token no longer holds `write` is dropped and its items
    /// fail for good.
    pub async fn flush_idle(&self, now_ms: f64) -> usize {
        if self.ingest_policy().is_err() {
            return 0;
        }
        let max_ms = BUFFER_MAX_MINUTES * 60_000.0;
        let writers: Vec<(String, (GraphName, Origin, ObserveRequest))> = self
            .writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut due = Vec::new();
        for (key, (graph, origin, req)) in writers {
            let opened = self.buffer.lock().snapshot(&key).map(|e| e.opened_at_ms);
            let Some(opened) = opened else {
                self.writers
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&key);
                continue;
            };
            if now_ms - opened < max_ms {
                continue;
            }
            if due.len() >= MAX_FLUSH_PER_TICK {
                break;
            }
            due.push((key, graph, origin, req));
        }
        let mut flushed = 0;
        for chunk in due.chunks(WORKERS) {
            let runs = chunk.iter().map(|(key, graph, origin, req)| {
                Box::pin(async move {
                    match self.flush(key, graph, origin, req).await {
                        Ok(_) => true,
                        Err(err) => {
                            log::warn(
                                "service",
                                "idle flush failed",
                                &[
                                    ("sessionKey", Value::String(req.session_key.to_string())),
                                    ("error", Value::String(err.to_string())),
                                ],
                            );
                            false
                        }
                    }
                })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>>
            });
            flushed += join_all(runs.collect())
                .await
                .into_iter()
                .filter(|ok| *ok)
                .count();
        }
        flushed
    }

    async fn flush(
        &self,
        key: &str,
        graph: &GraphName,
        origin: &Origin,
        req: &ObserveRequest,
    ) -> Result<usize, Fault> {
        let acting = match self.acting(origin).await {
            Ok(acting) => acting,
            Err(fault) => {
                if refused(&fault) {
                    self.refuse_held(key, &fault).await;
                }
                return Err(fault);
            }
        };
        match acting.permit(graph) {
            Ok(p) => self.observe(p, req).await,
            Err(denied) => {
                let fault = Fault::from(denied);
                self.refuse_held(key, &fault).await;
                Err(fault)
            }
        }
    }
}
