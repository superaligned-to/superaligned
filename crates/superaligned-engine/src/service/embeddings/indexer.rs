use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::core::search::vector::encode_f16_le;
use crate::service::config::EmbeddingsConfig;
use crate::service::service::GraphServices;
use crate::store::port::{EmbeddingStamp, MemoryEmbeddingRow, StorageLike, StoreError};

use super::client::EmbeddingClient;

pub const DEFAULT_BACKFILL_BATCH_SIZE: usize = 32;
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(30);
const FULL_SCAN_INTERVAL: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 600 });
const LATENCY_WINDOW: usize = 128;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingsStatus {
    pub enabled: bool,
    pub mode: String,
    pub ready: bool,
    pub model: String,
    pub dims: usize,
    pub embedded: u64,
    pub total: u64,
    pub pending: u64,
    pub errors: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub timeout_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_p50_ms: Option<f64>,
}

#[derive(Clone)]
struct Indexed {
    upto: EmbeddingStamp,
    full_at: Instant,
}

pub struct EmbeddingRuntime {
    cfg: EmbeddingsConfig,
    client: Option<Arc<EmbeddingClient>>,
    notify: Arc<Notify>,
    woken: Mutex<HashSet<String>>,
    indexed: Mutex<HashMap<String, Indexed>>,
    errors: AtomicU64,
    last_error: Mutex<Option<String>>,
    latencies_ms: Mutex<VecDeque<f64>>,
    graph_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl EmbeddingRuntime {
    #[must_use]
    pub fn disabled() -> Self {
        Self::new(EmbeddingsConfig::default())
    }

    #[must_use]
    pub fn new(cfg: EmbeddingsConfig) -> Self {
        let mut init_err = None;
        let client = if cfg.is_active() {
            match EmbeddingClient::from_config(&cfg) {
                Ok(c) => Some(Arc::new(c)),
                Err(err) => {
                    init_err = Some(err);
                    None
                }
            }
        } else {
            None
        };
        let errors = if init_err.is_some() { 1 } else { 0 };
        Self {
            cfg,
            client,
            notify: Arc::new(Notify::new()),
            woken: Mutex::new(HashSet::new()),
            indexed: Mutex::new(HashMap::new()),
            errors: AtomicU64::new(errors),
            last_error: Mutex::new(init_err),
            latencies_ms: Mutex::new(VecDeque::with_capacity(LATENCY_WINDOW)),
            graph_locks: Mutex::new(HashMap::new()),
        }
    }

    fn graph_lock(&self, graph: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .graph_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            locks
                .entry(graph.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    #[must_use]
    pub fn config(&self) -> &EmbeddingsConfig {
        &self.cfg
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.cfg.is_active() && self.client.is_some()
    }

    #[must_use]
    pub fn min_cosine(&self) -> f64 {
        self.cfg.min_cosine
    }

    #[must_use]
    pub fn model_identity(&self) -> String {
        self.cfg.model_identity()
    }

    pub fn notify_work(&self, graph: &str) {
        if self.is_enabled() {
            self.woken().insert(graph.to_owned());
            self.notify.notify_one();
        }
    }

    fn woken(&self) -> MutexGuard<'_, HashSet<String>> {
        self.woken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn indexed(&self) -> MutexGuard<'_, HashMap<String, Indexed>> {
        self.indexed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn known(&self, graph: &str, stamp: Option<&EmbeddingStamp>) -> Option<Indexed> {
        let stamp = stamp?;
        self.indexed()
            .get(graph)
            .filter(|i| {
                i.full_at.elapsed() < FULL_SCAN_INTERVAL
                    && i.upto.identity == stamp.identity
                    && i.upto.revision <= stamp.revision
                    && i.upto.vectors == stamp.vectors
            })
            .cloned()
    }

    fn mark_indexed(&self, graph: &str, upto: EmbeddingStamp, full_at: Instant) {
        self.indexed()
            .insert(graph.to_owned(), Indexed { upto, full_at });
    }

    pub fn record_error(&self, err: impl Into<String>) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(err.into());
    }

    fn record_latency_ms(&self, ms: f64) {
        let mut window = self
            .latencies_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if window.len() >= LATENCY_WINDOW {
            window.pop_front();
        }
        window.push_back(ms);
    }

    #[must_use]
    pub fn query_p50_ms(&self) -> Option<f64> {
        let window = self
            .latencies_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if window.is_empty() {
            return None;
        }
        let mut sorted: Vec<f64> = window.iter().copied().collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mid = sorted.len() / 2;
        Some((sorted[mid] * 100.0).round() / 100.0)
    }

    pub async fn embed_query(&self, text: &str) -> Result<Vec<f32>, String> {
        let Some(client) = &self.client else {
            return Err("embeddings are disabled".to_owned());
        };
        let started = Instant::now();
        match client.embed_query(text).await {
            Ok(vec) => {
                self.record_latency_ms(started.elapsed().as_secs_f64() * 1000.0);
                Ok(vec)
            }
            Err(err) => {
                self.record_error(err.clone());
                Err(err)
            }
        }
    }

    pub async fn backfill_once<S: StorageLike>(
        &self,
        graph: &str,
        storage: &S,
        batch_size: usize,
    ) -> Result<usize, String> {
        let Some(client) = &self.client else {
            return Ok(0);
        };
        let started = Instant::now();
        let stamp = storage.embedding_stamp().await.map_err(|e| e.to_string())?;
        let known = self.known(graph, stamp.as_ref());
        if let Some(i) = &known
            && Some(&i.upto) == stamp.as_ref()
        {
            return Ok(0);
        }
        let synced = storage
            .sync_vector_column(batch_size)
            .await
            .map_err(|e| e.to_string())?;
        let model_id = self.model_identity();
        let changed_after = known.as_ref().map(|i| i.upto.revision);
        let pending = storage
            .list_pending_embeddings(&model_id, changed_after, batch_size)
            .await
            .map_err(|e| e.to_string())?;
        let listed_all = synced == 0 && pending.len() < batch_size;
        let full_at = known.as_ref().map_or(started, |i| i.full_at);
        if pending.is_empty() {
            if let Some(upto) = stamp.filter(|_| listed_all) {
                self.mark_indexed(graph, upto, full_at);
            }
            return Ok(synced);
        }
        let texts: Vec<String> = pending.iter().map(|row| row.content.clone()).collect();
        let vectors = match client.embed_batch(&texts).await {
            Ok(v) => v,
            Err(err) => {
                self.record_error(err.clone());
                return Err(err);
            }
        };
        let rows: Vec<MemoryEmbeddingRow> = pending
            .into_iter()
            .zip(vectors)
            .filter_map(|(item, vec)| {
                Some(MemoryEmbeddingRow {
                    node_id: item.node_id,
                    content_hash: item.content_hash,
                    model_id: model_id.clone(),
                    dims: vec.len(),
                    vec: encode_f16_le(&vec)?,
                })
            })
            .collect();
        if rows.is_empty() {
            return Ok(synced);
        }
        let lock = self.graph_lock(graph);
        let _guard = lock.lock().await;
        let written = storage
            .upsert_memory_embeddings(&rows)
            .await
            .map_err(|e| e.to_string())?;
        let revision = if listed_all && rows.len() == texts.len() {
            stamp.as_ref().map(|s| s.revision)
        } else {
            changed_after
        };
        if let Some((stamp, revision)) = stamp.zip(revision) {
            let upto = EmbeddingStamp {
                revision,
                vectors: stamp.vectors + 1,
                ..stamp
            };
            self.mark_indexed(graph, upto, full_at);
        }
        Ok(written + synced)
    }

    pub async fn clear_graph<S: StorageLike>(
        &self,
        graph: &str,
        storage: &S,
    ) -> Result<u64, StoreError> {
        let lock = self.graph_lock(graph);
        let _guard = lock.lock().await;
        storage.clear_memory_embeddings().await
    }

    pub async fn status_for<S: StorageLike>(&self, storage: &S) -> EmbeddingsStatus {
        let enabled = self.is_enabled();
        let model = self.model_identity();
        let stats = if enabled && !model.is_empty() {
            storage.embedding_stats(&model).await.unwrap_or_default()
        } else {
            crate::store::port::EmbeddingStoreStats::default()
        };
        EmbeddingsStatus {
            enabled,
            mode: self.cfg.mode.as_str().to_owned(),
            ready: enabled && (stats.total_live == 0 || stats.embedded_for_model > 0),
            model,
            dims: stats.dims,
            embedded: stats.embedded_for_model,
            total: stats.total_live,
            pending: stats.pending_for_model,
            errors: self.errors.load(Ordering::Relaxed),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            timeout_ms: self.cfg.effective_timeout_ms(),
            query_p50_ms: self.query_p50_ms(),
        }
    }

    pub fn spawn_background_loop(
        self: Arc<Self>,
        graphs: Arc<GraphServices>,
        mut stop: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut sweep_at = Instant::now();
            let mut unfinished: HashSet<String> = HashSet::new();
            loop {
                if *stop.borrow() {
                    break;
                }
                graphs.evict().await;
                for (_, svc) in graphs.held_services() {
                    svc.queries.forget_old();
                }
                let sweep = Instant::now() >= sweep_at;
                if sweep {
                    sweep_at = Instant::now() + IDLE_POLL_INTERVAL;
                }
                let mut due = std::mem::take(&mut *self.woken());
                due.extend(unfinished.drain());
                if let Ok(list) = graphs.graphs().list().await {
                    let held = graphs.held_services();
                    for g in list {
                        if *stop.borrow() {
                            return;
                        }
                        if g.ontology_ref.is_metamodel() || !(sweep || due.contains(&g.name)) {
                            continue;
                        }
                        let Some((_, svc)) = held.iter().find(|(name, _)| *name == g.name) else {
                            continue;
                        };
                        if let Ok(n) = self
                            .backfill_once(&g.name, svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
                            .await
                            && n > 0
                        {
                            unfinished.insert(g.name);
                        }
                    }
                }
                let wait = if unfinished.is_empty() {
                    sweep_at.saturating_duration_since(Instant::now())
                } else {
                    ACTIVE_POLL_INTERVAL
                };
                tokio::select! {
                    _ = stop.changed() => {
                        if *stop.borrow() {
                            break;
                        }
                    }
                    _ = self.notify.notified() => {}
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        })
    }
}
