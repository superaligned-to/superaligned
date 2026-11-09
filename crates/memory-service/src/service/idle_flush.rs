use std::collections::HashMap;
use std::time::Duration;

use memory_core::access::{AccessContext, Capabilities};
use memory_store::port::StorageLike;

use crate::buffer::Role;

use super::MemoryService;
use super::observe::ObserveRequest;

pub const IDLE_FLUSH_INTERVAL: Duration = Duration::from_secs(60);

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
    /// explicit flush path; returns how many it flushed.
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
            match self.observe(&access.context(), &req).await {
                Ok(_) => flushed += 1,
                Err(err) => eprintln!(
                    "memory: idle flush failed sessionKey={} error={err}",
                    req.session_key
                ),
            }
        }
        flushed
    }
}
