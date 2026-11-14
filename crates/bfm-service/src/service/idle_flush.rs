use bfm_core::js_json::JsonValue;
use bfm_core::log;
use std::collections::HashMap;
use std::time::Duration;

use bfm_core::access::{AccessContext, Capabilities};
use bfm_store::port::StorageLike;

use crate::buffer::Role;

use super::MemoryService;
use super::observe::ObserveRequest;
use super::queue::join_all;

pub const IDLE_FLUSH_INTERVAL: Duration = Duration::from_secs(60);

pub const MAX_FLUSH_PER_TICK: usize = 8;

#[derive(Clone)]
pub(crate) struct SavedAccess {
    pub(super) token_id: String,
    pub(super) read_namespaces: Vec<String>,
    pub(super) write_namespace: String,
    pub(super) capabilities: Capabilities,
}

impl SavedAccess {
    pub(super) fn context(&self) -> AccessContext<'_> {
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

    /// Extracts every buffer older than `buffer_max_minutes` through the
    /// explicit flush path, flushing at most `MAX_FLUSH_PER_TICK` per call;
    /// returns how many it flushed. A batch that fails goes back to the ingest
    /// queue with a backoff and returns to the buffer when it is due.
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
        let mut due = Vec::new();
        for (key, (access, req)) in writers {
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
            due.push((access, req));
        }
        let mut flushed = 0;
        let workers = (self.cfg.ingest_queue_workers as usize).max(1);
        for chunk in due.chunks(workers) {
            let runs = chunk.iter().map(|(access, req)| {
                Box::pin(async move {
                    match self.observe(&access.context(), req).await {
                        Ok(_) => true,
                        Err(err) => {
                            log::warn(
                                "service",
                                "idle flush failed",
                                &[
                                    ("sessionKey", JsonValue::String(req.session_key.to_string())),
                                    ("error", JsonValue::String(err.to_string())),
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
}
