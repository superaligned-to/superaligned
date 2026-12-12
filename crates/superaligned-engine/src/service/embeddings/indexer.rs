use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::core::search::vector::{VectorIndex, encode_f16_le};
use crate::service::config::EmbeddingsConfig;
use crate::service::service::GraphServices;
use crate::store::port::{EmbeddingWatermark, MemoryEmbeddingRow, StorageLike, StoreError};

use super::client::EmbeddingClient;

pub const DEFAULT_BACKFILL_BATCH_SIZE: usize = 32;
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(50);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(30);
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
    pub ram_bytes: u64,
    pub timeout_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_p50_ms: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct GraphLoadedState {
    watermark: EmbeddingWatermark,
    clear_epoch: u64,
}

pub struct EmbeddingRuntime {
    cfg: EmbeddingsConfig,
    client: Option<Arc<EmbeddingClient>>,
    notify: Arc<Notify>,
    errors: AtomicU64,
    last_error: Mutex<Option<String>>,
    latencies_ms: Mutex<VecDeque<f64>>,
    indexes: RwLock<HashMap<String, Arc<RwLock<VectorIndex>>>>,
    loaded: Mutex<HashMap<String, GraphLoadedState>>,
    clear_epochs: Mutex<HashMap<String, u64>>,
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
            errors: AtomicU64::new(errors),
            last_error: Mutex::new(init_err),
            latencies_ms: Mutex::new(VecDeque::with_capacity(LATENCY_WINDOW)),
            indexes: RwLock::new(HashMap::new()),
            loaded: Mutex::new(HashMap::new()),
            clear_epochs: Mutex::new(HashMap::new()),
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

    fn clear_epoch_of(&self, graph: &str) -> u64 {
        self.clear_epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(graph)
            .copied()
            .unwrap_or(0)
    }

    fn bump_clear_epoch(&self, graph: &str) -> u64 {
        let mut epochs = self
            .clear_epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let slot = epochs.entry(graph.to_owned()).or_insert(0);
        *slot = slot.saturating_add(1);
        *slot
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

    pub fn notify_work(&self) {
        if self.is_enabled() {
            self.notify.notify_one();
        }
    }

    #[must_use]
    pub fn index_for(&self, graph: &str) -> Arc<RwLock<VectorIndex>> {
        if let Some(existing) = self
            .indexes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(graph)
        {
            return Arc::clone(existing);
        }
        let mut map = self.indexes.write().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(graph.to_owned()).or_insert_with(|| {
                Arc::new(RwLock::new(VectorIndex::new(self.model_identity(), 0)))
            }),
        )
    }

    pub fn remove_id(&self, graph: &str, id: &str) {
        if let Some(index) = self
            .indexes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(graph)
        {
            index
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(id);
        }
    }

    pub fn clear_memory_index(&self, graph: &str) {
        self.bump_clear_epoch(graph);
        if let Some(index) = self
            .indexes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(graph)
        {
            index
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .reset_model(self.model_identity(), 0);
        }
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(graph);
    }

    pub fn drop_memory_index(&self, graph: &str) {
        self.bump_clear_epoch(graph);
        self.indexes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(graph);
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(graph);
    }

    pub fn retain_indexes(&self, keep: impl Fn(&str) -> bool) {
        self.indexes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|g, _| keep(g));
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|g, _| keep(g));
        self.graph_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|g, lock| keep(g) || Arc::strong_count(lock) > 1);
    }

    pub fn invalidate_loaded(&self, graph: &str) {
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(graph);
    }

    #[must_use]
    pub fn has_graph_index(&self, graph: &str) -> bool {
        self.indexes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(graph)
    }

    pub fn total_ram_bytes(&self) -> u64 {
        self.indexes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|idx| {
                idx.read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .byte_size()
            })
            .sum()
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

    pub async fn ensure_loaded<S: StorageLike>(
        &self,
        graph: &str,
        storage: &S,
    ) -> Result<usize, StoreError> {
        if !self.is_enabled() {
            return Ok(0);
        }
        let lock = self.graph_lock(graph);
        let _guard = lock.lock().await;
        let model_id = self.model_identity();
        let watermark = storage.embedding_watermark(&model_id).await?;
        let epoch_before = self.clear_epoch_of(graph);
        let cached_matches = self
            .loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(graph)
            .is_some_and(|state| state.watermark == watermark && state.clear_epoch == epoch_before)
            && self.has_graph_index(graph);
        if cached_matches {
            return Ok(self
                .index_for(graph)
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .len());
        }
        let rows = storage.load_memory_embeddings(&model_id).await?;
        if self.clear_epoch_of(graph) != epoch_before {
            return Ok(0);
        }
        let index = self.index_for(graph);
        let mut guard = index.write().unwrap_or_else(PoisonError::into_inner);
        guard.reset_model(&model_id, 0);
        let mut count = 0usize;
        for row in &rows {
            if guard.upsert_bytes(&row.node_id, &row.model_id, row.dims, &row.vec) {
                count += 1;
            }
        }
        drop(guard);
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                graph.to_owned(),
                GraphLoadedState {
                    watermark,
                    clear_epoch: epoch_before,
                },
            );
        Ok(count)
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
        self.ensure_loaded(graph, storage)
            .await
            .map_err(|e| e.to_string())?;
        let epoch_before = self.clear_epoch_of(graph);
        let model_id = self.model_identity();
        let pending = storage
            .list_pending_embeddings(&model_id, batch_size)
            .await
            .map_err(|e| e.to_string())?;
        if pending.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = pending.iter().map(|row| row.content.clone()).collect();
        let vectors = match client.embed_batch(&texts).await {
            Ok(v) => v,
            Err(err) => {
                self.record_error(err.clone());
                return Err(err);
            }
        };
        let mut rows = Vec::with_capacity(pending.len());
        for (item, vec) in pending.into_iter().zip(vectors) {
            let dims = vec.len();
            let Some(bytes) = encode_f16_le(&vec) else {
                continue;
            };
            rows.push(MemoryEmbeddingRow {
                node_id: item.node_id,
                content_hash: item.content_hash,
                model_id: model_id.clone(),
                dims,
                vec: bytes,
            });
        }
        if rows.is_empty() {
            return Ok(0);
        }
        let lock = self.graph_lock(graph);
        let _guard = lock.lock().await;
        if self.clear_epoch_of(graph) != epoch_before {
            return Ok(0);
        }
        let written = storage
            .upsert_memory_embeddings(&rows)
            .await
            .map_err(|e| e.to_string())?;
        let watermark = storage
            .embedding_watermark(&model_id)
            .await
            .map_err(|e| e.to_string())?;
        let index = self.index_for(graph);
        let mut guard = index.write().unwrap_or_else(PoisonError::into_inner);
        for row in &rows {
            guard.upsert_bytes(&row.node_id, &row.model_id, row.dims, &row.vec);
        }
        drop(guard);
        self.loaded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                graph.to_owned(),
                GraphLoadedState {
                    watermark,
                    clear_epoch: epoch_before,
                },
            );
        Ok(written)
    }

    pub async fn clear_graph<S: StorageLike>(
        &self,
        graph: &str,
        storage: &S,
    ) -> Result<u64, StoreError> {
        let lock = self.graph_lock(graph);
        let _guard = lock.lock().await;
        let removed = storage.clear_memory_embeddings().await?;
        self.clear_memory_index(graph);
        Ok(removed)
    }

    pub async fn status_for<S: StorageLike>(&self, graph: &str, storage: &S) -> EmbeddingsStatus {
        let enabled = self.is_enabled();
        let model = self.model_identity();
        let stats = if enabled && !model.is_empty() {
            storage.embedding_stats(&model).await.unwrap_or_default()
        } else {
            crate::store::port::EmbeddingStoreStats::default()
        };
        let (dims, loaded_count, ram_bytes) = if let Some(idx) = self
            .indexes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(graph)
        {
            let guard = idx.read().unwrap_or_else(PoisonError::into_inner);
            (guard.dims(), guard.len(), guard.byte_size())
        } else {
            (0, 0, 0)
        };
        let ready =
            enabled && (stats.total_live == 0 || loaded_count > 0 || stats.embedded_for_model > 0);
        EmbeddingsStatus {
            enabled,
            mode: self.cfg.mode.as_str().to_owned(),
            ready,
            model,
            dims,
            embedded: stats.embedded_for_model,
            total: stats.total_live,
            pending: stats.pending_for_model,
            errors: self.errors.load(Ordering::Relaxed),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            ram_bytes,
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
            loop {
                if *stop.borrow() {
                    break;
                }
                graphs.evict().await;
                let mut did_work = false;
                if let Ok(list) = graphs.graphs().list().await {
                    let held = graphs.held_services();
                    for g in list {
                        if *stop.borrow() {
                            return;
                        }
                        if g.ontology_ref.is_metamodel() {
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
                            did_work = true;
                        }
                    }
                }
                let wait = if did_work {
                    ACTIVE_POLL_INTERVAL
                } else {
                    IDLE_POLL_INTERVAL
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
