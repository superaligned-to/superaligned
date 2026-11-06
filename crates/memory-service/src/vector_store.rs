//! The concrete vector store: one JSONL sidecar per namespace, keyed by
//! content hash (ported from `apps/server/src/vector-store.ts`).
//!
//! Re-embedding the corpus on boot cannot meet a five-second cold start, makes
//! the embedding API a hard startup dependency, and re-bills every restart, so
//! vectors persist beside the memories. The header records the embedding
//! space; a sidecar from another space is not merged in and not compared
//! against (cosine between two models' vectors is a number that means
//! nothing). Writes append the rows that changed rather than rewriting the
//! file; a load deduplicates by hash with the last row winning, and the file
//! is rewritten whole only when the append log outgrows the live rows it
//! repeats.
//!
//! A root bound with a database vector store (PostgreSQL, SQLite) keeps its
//! vectors there instead, one row per (namespace, space, hash), and the
//! sidecar is never read or written; the filesystem keeps the sidecar byte for
//! byte. Instances are cached per (file, space) for the life of the process
//! and re-check the file's stamp before answering, so a sidecar another
//! process appended to is visible without paying the parse when nothing
//! changed.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use memory_core::content_hash::compute_hash;
use memory_core::namespaces::{decode_namespace, encode_namespace};
use memory_store::port::{StateStore as _, StoreError};
use memory_store::postgres::PostgresStateStore;
use memory_store::postgres_vectors::PgVectors;
use memory_store::registry::{
    append_state_file, read_state, state_resource, vector_store_at, with_state_lock,
    write_state_file,
};
use memory_store::vectors::{AnyVectorStore, SpaceHeader as DbSpace, VectorRow};
use serde::{Deserialize, Serialize};

use crate::embeddings::{EmbeddingSpace, EmbeddingSpaceError, cosine};
use crate::persist::VectorIndex;

pub const SIDECAR: &str = "vectors.jsonl";
pub const SIDECAR_VERSION: i64 = 2;

/// Below this many rows on disk, a rewrite is cheap enough to skip the ratio
/// test.
const COMPACT_MIN_ROWS: usize = 512;
/// Rewrite once the append log is half again the size of the live corpus.
const COMPACT_GROWTH: f64 = 0.5;

/// The header's `space` member: the wire shape of an embedding space, with the
/// optional revision omitted when absent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpaceHeader {
    pub id: String,
    pub model: String,
    /// Integer dimensionality; JavaScript prints `3`, not `3.0`, and the
    /// header bytes are the frozen format.
    pub dimensions: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

impl SpaceHeader {
    #[must_use]
    pub fn of(space: &EmbeddingSpace) -> Self {
        Self {
            id: space.id.clone(),
            model: space.model.clone(),
            dimensions: space.dimensions,
            revision: space.revision.clone(),
        }
    }

    #[must_use]
    pub fn to_space(&self) -> EmbeddingSpace {
        EmbeddingSpace {
            id: self.id.clone(),
            model: self.model.clone(),
            dimensions: self.dimensions,
            revision: self.revision.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidecarHeader {
    pub version: i64,
    pub space: SpaceHeader,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SidecarRow {
    pub hash: String,
    pub id: String,
    /// The vector, serialized in JavaScript's number shape: an integral value
    /// prints without a trailing `.0` (`[1,0,0]`, not `[1.0,0.0,0.0]`), which
    /// is what keeps the sidecar bytes the frozen format.
    #[serde(serialize_with = "serialize_js_vec")]
    pub v: Vec<f64>,
}

fn serialize_js_vec<S: serde::Serializer>(value: &[f64], serializer: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeSeq as _;
    let mut seq = serializer.serialize_seq(Some(value.len()))?;
    for number in value {
        if number.fract() == 0.0 && number.abs() < 9.007_199_254_740_992e15 {
            seq.serialize_element(&(*number as i64))?;
        } else {
            seq.serialize_element(number)?;
        }
    }
    seq.end()
}

/// One scored id, ranked.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoredId {
    pub id: String,
    pub score: f64,
}

#[must_use]
pub fn parse_sidecar(ns: &str, raw: &str) -> Option<(DbSpace, Vec<VectorRow>)> {
    let mut lines = raw.split('\n').filter(|l| !l.trim().is_empty());
    let h: SidecarHeader = serde_json::from_str(lines.next()?).ok()?;
    if h.version != SIDECAR_VERSION || h.space.id.is_empty() {
        return None;
    }
    let dims = h.space.dimensions as usize;
    let mut by_hash: std::collections::BTreeMap<String, VectorRow> = Default::default();
    for l in lines {
        let Ok(r) = serde_json::from_str::<SidecarRow>(l) else {
            continue;
        };
        if r.v.len() != dims {
            continue;
        }
        by_hash.insert(
            r.hash.clone(),
            VectorRow {
                namespace: ns.to_owned(),
                space_id: h.space.id.clone(),
                hash: r.hash,
                memory_id: r.id,
                v: r.v.iter().map(|x| *x as f32).collect(),
            },
        );
    }
    let space = DbSpace {
        id: h.space.id,
        model: h.space.model,
        dimensions: h.space.dimensions,
        revision: h.space.revision,
    };
    Some((space, by_hash.into_values().collect()))
}

/// Moves sidecars a PostgreSQL install kept in its state table, before the
/// vectors had tables of their own, into those tables once: a namespace the
/// tables already hold is left alone, and an imported sidecar is removed so it
/// cannot come back after the namespace's rows are forgotten.
pub async fn import_pg_sidecars(
    state: &PostgresStateStore,
    vectors: &PgVectors,
) -> Result<usize, StoreError> {
    let held = vectors.layout().await?;
    let mut n = 0;
    for key in state.list("").await? {
        let Some(enc) = key.strip_suffix(&format!("/{SIDECAR}")) else {
            continue;
        };
        if enc.contains('/') {
            continue;
        }
        let ns = decode_namespace(enc);
        if held.iter().any(|(h, _)| *h == ns) {
            continue;
        }
        let Some(raw) = state.read(&key).await? else {
            continue;
        };
        let Some((space, rows)) = parse_sidecar(&ns, &raw) else {
            continue;
        };
        vectors.upsert(&space, rows).await?;
        state.remove(&key).await?;
        n += 1;
    }
    Ok(n)
}

#[must_use]
pub fn sidecar_path(data_dir: &Path, namespace: &str) -> PathBuf {
    data_dir.join(encode_namespace(namespace)).join(SIDECAR)
}

fn by_score_then_id(left: &ScoredId, right: &ScoredId) -> std::cmp::Ordering {
    right
        .score
        .partial_cmp(&left.score)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| left.id.cmp(&right.id))
}

fn to_f32(v: &[f64]) -> Vec<f32> {
    v.iter().map(|x| *x as f32).collect()
}

fn db_space(s: &EmbeddingSpace) -> DbSpace {
    DbSpace {
        id: s.id.clone(),
        model: s.model.clone(),
        dimensions: s.dimensions,
        revision: s.revision.clone(),
    }
}

async fn db_search(
    db: &AnyVectorStore,
    namespaces: &[String],
    space_id: &str,
    query: &[f64],
    limit: usize,
) -> Result<Vec<ScoredId>, String> {
    let hits = db
        .search(namespaces, space_id, &to_f32(query), limit)
        .await
        .map_err(|e| e.to_string())?;
    Ok(hits
        .into_iter()
        .map(|h| ScoredId {
            id: h.memory_id,
            score: h.score,
        })
        .collect())
}

/// One ranked list over several namespaces' sidecars. Cosine shares a space
/// across sidecars, so merging by score is sound where merging BM25 is not.
/// A database store answers it in one query.
pub async fn search_sidecars(
    data_dir: &Path,
    namespaces: &[String],
    space: &EmbeddingSpace,
    query: &[f64],
    limit: usize,
) -> Result<Vec<ScoredId>, String> {
    if let Some(db) = vector_store_at(data_dir) {
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        for ns in namespaces {
            vector_store_for(data_dir, ns, space)
                .guard(&db, query)
                .await?;
        }
        return db_search(&db, namespaces, &space.id, query, limit).await;
    }
    let mut scored: Vec<ScoredId> = Vec::new();
    for namespace in namespaces {
        scored.extend(
            vector_store_for(data_dir, namespace, space)
                .search(query, usize::MAX)
                .await?,
        );
    }
    scored.sort_by(by_score_then_id);
    scored.truncate(limit);
    Ok(scored)
}

/// The store for one sidecar, shared for the life of the process.
#[must_use]
pub fn vector_store_for(
    data_dir: &Path,
    namespace: &str,
    space: &EmbeddingSpace,
) -> Arc<VectorStore> {
    static STORES: OnceLock<Mutex<HashMap<String, Arc<VectorStore>>>> = OnceLock::new();
    let file = sidecar_path(data_dir, namespace);
    let key = format!("{}\u{0}{}", file.display(), space.id);
    let stores = STORES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut held = match stores.lock() {
        Ok(held) => held,
        Err(poisoned) => poisoned.into_inner(),
    };
    Arc::clone(held.entry(key).or_insert_with(|| {
        Arc::new(VectorStore {
            file,
            ns: namespace.to_owned(),
            space: space.clone(),
            state: Mutex::new(State::default()),
        })
    }))
}

#[derive(Debug, Default)]
struct State {
    by_hash: HashMap<String, SidecarRow>,
    loaded: bool,
    stale_space: Option<EmbeddingSpace>,
    disk_rows: usize,
    stamp: String,
}

#[derive(Debug)]
pub struct VectorStore {
    file: PathBuf,
    ns: String,
    space: EmbeddingSpace,
    state: Mutex<State>,
}

impl VectorStore {
    /// A fresh instance over a sidecar, not the process-shared one: the lane
    /// (and a caller that wants to observe a foreign append) loads from disk.
    #[must_use]
    pub fn open(data_dir: &Path, namespace: &str, space: &EmbeddingSpace) -> Self {
        Self {
            file: sidecar_path(data_dir, namespace),
            ns: namespace.to_owned(),
            space: space.clone(),
            state: Mutex::new(State::default()),
        }
    }

    #[must_use]
    pub fn space(&self) -> &EmbeddingSpace {
        &self.space
    }

    #[must_use]
    pub fn dimensions(&self) -> u32 {
        self.space.dimensions
    }

    /// The space a sidecar on disk was written in, when it differs from the
    /// configured one: every stored vector is unusable until the corpus is
    /// embedded again.
    pub fn superseded_space(&self) -> Option<EmbeddingSpace> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.stale_space.clone())
    }

    pub async fn needs_reembedding(&self) -> bool {
        self.ensure_loaded().await;
        self.superseded_space().is_some()
    }

    fn db(&self) -> Option<Arc<AnyVectorStore>> {
        vector_store_at(&self.file)
    }

    /// The database twin of a stale header: the configured space has no rows
    /// in this namespace and another space does.
    async fn db_status(&self, db: &AnyVectorStore) -> Result<(), String> {
        let st = db
            .space_status(&self.ns, &self.space.id)
            .await
            .map_err(|e| e.to_string())?;
        let stale = if st.configured_present {
            None
        } else {
            st.other_spaces.first().map(|s| EmbeddingSpace {
                id: s.id.clone(),
                model: s.model.clone(),
                dimensions: s.dimensions,
                revision: s.revision.clone(),
            })
        };
        if let Ok(mut state) = self.state.lock() {
            state.stale_space = stale;
        }
        Ok(())
    }

    async fn guard(&self, db: &AnyVectorStore, query: &[f64]) -> Result<(), String> {
        self.db_status(db).await?;
        self.refuse(query)
    }

    fn refuse(&self, query: &[f64]) -> Result<(), String> {
        if let Some(stale) = self.superseded_space() {
            return Err(format!(
                "refusing to search: stored vectors are {} and the configured space is {}. \
                 Re-embed the corpus, or point the config back at the previous model and \
                 dimensionality.",
                stale.id, self.space.id
            ));
        }
        if query.len() != self.space.dimensions as usize {
            return Err(format!(
                "refusing to search: the query vector has {} dimensions and the space {} is {}",
                query.len(),
                self.space.id,
                self.space.dimensions
            ));
        }
        Ok(())
    }

    async fn db_rows(
        &self,
        db: &AnyVectorStore,
        items: &[(String, String)],
    ) -> HashMap<String, VectorRow> {
        let hashes: Vec<String> = items.iter().map(|(_, c)| compute_hash(c)).collect();
        db.lookup(&self.ns, &self.space.id, &hashes)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.hash.clone(), r))
            .collect()
    }

    /// A cheap identity for the file's current contents: size and modification
    /// time on the filesystem, the store's revision counter on PostgreSQL.
    async fn stamp_of(&self) -> String {
        let (store, _key) = state_resource(&self.file);
        if store.kind() == memory_store::port::StateStoreKind::Postgres {
            return store.revision().await.unwrap_or_default();
        }
        match tokio::fs::metadata(&self.file).await {
            Ok(metadata) => format!(
                "{}:{}",
                metadata.len(),
                metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|elapsed| elapsed.as_millis())
                    .unwrap_or(0)
            ),
            Err(_) => "missing".to_owned(),
        }
    }

    /// `load`: replace the in-memory map from the file. The stamp is taken
    /// before the read, so a write that lands mid-read leaves a newer stamp
    /// behind and the next read reloads.
    pub async fn load(&self) {
        if let Some(db) = self.db() {
            let _ = self.db_status(&db).await;
            return;
        }
        let stamp = self.stamp_of().await;
        let raw = read_state(&self.file).await.ok().flatten();
        let mut rows: HashMap<String, SidecarRow> = HashMap::new();
        let mut stale_space = None;
        let mut disk_rows = 0usize;
        if let Some(raw) = raw {
            let mut lines = raw.split('\n').filter(|line| !line.trim().is_empty());
            if let Some(first) = lines.next()
                && let Ok(header) = serde_json::from_str::<SidecarHeader>(first)
                && header.version == SIDECAR_VERSION
                && !header.space.id.is_empty()
            {
                if header.space.id != self.space.id {
                    stale_space = Some(header.space.to_space());
                } else {
                    for line in lines {
                        disk_rows += 1;
                        if let Ok(row) = serde_json::from_str::<SidecarRow>(line)
                            && row.v.len() == self.space.dimensions as usize
                        {
                            // A later row for a hash is the newer vector.
                            rows.insert(row.hash.clone(), row);
                        }
                    }
                }
            }
        }
        if let Ok(mut state) = self.state.lock() {
            state.by_hash = rows;
            state.loaded = true;
            state.stale_space = stale_space;
            state.disk_rows = disk_rows;
            state.stamp = stamp;
        }
    }

    async fn ensure_loaded(&self) {
        if let Some(db) = self.db() {
            let _ = self.db_status(&db).await;
            return;
        }
        let loaded = self.state.lock().map(|state| state.loaded).unwrap_or(false);
        if !loaded {
            self.load().await;
            return;
        }
        if self.stamp_of().await != self.stamp() {
            self.load().await;
        }
    }

    fn stamp(&self) -> String {
        self.state
            .lock()
            .map(|state| state.stamp.clone())
            .unwrap_or_default()
    }

    /// Content whose vector is absent or stale, so a caller embeds only what
    /// it must.
    pub async fn missing(&self, items: &[(String, String)]) -> Vec<(String, String, String)> {
        if let Some(db) = self.db() {
            let known = self.db_rows(&db, items).await;
            return items
                .iter()
                .filter_map(|(id, content)| {
                    let hash = compute_hash(content);
                    match known.get(&hash) {
                        Some(r) if r.memory_id == *id => None,
                        _ => Some((id.clone(), content.clone(), hash)),
                    }
                })
                .collect();
        }
        self.ensure_loaded().await;
        let mut out = Vec::new();
        for (id, content) in items {
            let hash = compute_hash(content);
            let known = self
                .state
                .lock()
                .ok()
                .and_then(|state| state.by_hash.get(&hash).cloned());
            match known {
                Some(row) if row.id == *id => {}
                _ => out.push((id.clone(), content.clone(), hash)),
            }
        }
        out
    }

    /// Vectors for content the caller holds, keyed by id; a miss means it was
    /// never embedded.
    pub async fn vectors_for(&self, items: &[(String, String)]) -> HashMap<String, Vec<f64>> {
        if let Some(db) = self.db() {
            let known = self.db_rows(&db, items).await;
            return items
                .iter()
                .filter_map(|(id, content)| {
                    let r = known.get(&compute_hash(content))?;
                    Some((id.clone(), r.v.iter().map(|x| f64::from(*x)).collect()))
                })
                .collect();
        }
        self.ensure_loaded().await;
        let mut out = HashMap::new();
        for (id, content) in items {
            let hash = compute_hash(content);
            if let Some(row) = self
                .state
                .lock()
                .ok()
                .and_then(|state| state.by_hash.get(&hash).cloned())
            {
                out.insert(id.clone(), row.v);
            }
        }
        out
    }

    /// `upsert`: append the changed rows, compact when the log outgrows the
    /// live corpus.
    pub async fn upsert(
        &self,
        entries: &[(String, String, Vec<f64>)],
    ) -> Result<(), EmbeddingSpaceError> {
        for (id, _content, vector) in entries {
            if vector.len() != self.space.dimensions as usize {
                return Err(EmbeddingSpaceError {
                    message: format!(
                        "vector for {id} has {} dimensions and the space {} is {}",
                        vector.len(),
                        self.space.id,
                        self.space.dimensions
                    ),
                });
            }
        }
        if let Some(db) = self.db() {
            let rows = entries
                .iter()
                .map(|(id, content, v)| VectorRow {
                    namespace: self.ns.clone(),
                    space_id: self.space.id.clone(),
                    hash: compute_hash(content),
                    memory_id: id.clone(),
                    v: to_f32(v),
                })
                .collect();
            db.upsert(&db_space(&self.space), rows)
                .await
                .map_err(|e| EmbeddingSpaceError {
                    message: e.to_string(),
                })?;
            if let Ok(mut state) = self.state.lock() {
                state.stale_space = None;
            }
            return Ok(());
        }
        let target = self.file.clone();
        let store = self;
        with_state_lock(&target, || async {
            // Load before merging: the first upsert of a process must not be
            // wiped by the load that follows it, and a sidecar another process
            // wrote must be seen before this one appends to it.
            store.ensure_loaded().await;
            let mut appended: Vec<SidecarRow> = Vec::new();
            for (id, content, vector) in entries {
                let row = SidecarRow {
                    hash: compute_hash(content),
                    id: id.clone(),
                    v: vector.clone(),
                };
                if let Ok(mut state) = store.state.lock() {
                    state.by_hash.insert(row.hash.clone(), row.clone());
                }
                appended.push(row);
            }
            if appended.is_empty() {
                return;
            }
            if store.superseded_space().is_some() {
                // The space on disk is not ours: rewrite the header before any
                // of our rows belong in it.
                store.flush().await;
                return;
            }
            let missing = read_state(&store.file).await.ok().flatten().is_none();
            let header = if missing {
                let header = SidecarHeader {
                    version: SIDECAR_VERSION,
                    space: SpaceHeader::of(&store.space),
                };
                format!("{}\n", serde_json::to_string(&header).unwrap_or_default())
            } else {
                String::new()
            };
            let body: String = appended
                .iter()
                .map(|row| format!("{}\n", serde_json::to_string(row).unwrap_or_default()))
                .collect();
            let _ = append_state_file(&store.file, &format!("{header}{body}")).await;
            let stamp = store.stamp_of().await;
            if let Ok(mut state) = store.state.lock() {
                state.disk_rows += appended.len();
                state.stamp = stamp;
            }
            let (disk_rows, live) = store
                .state
                .lock()
                .map(|state| (state.disk_rows, state.by_hash.len()))
                .unwrap_or((0, 0));
            if disk_rows > COMPACT_MIN_ROWS
                && f64::from(u32::try_from(disk_rows).unwrap_or(u32::MAX))
                    > live as f64 * (1.0 + COMPACT_GROWTH)
            {
                store.flush().await;
            }
        })
        .await;
        Ok(())
    }

    /// Rewrites the sidecar whole: the header plus one row per live hash.
    pub async fn flush(&self) {
        if self.db().is_some() {
            return;
        }
        let rows: Vec<SidecarRow> = self
            .state
            .lock()
            .map(|state| state.by_hash.values().cloned().collect())
            .unwrap_or_default();
        let header = SidecarHeader {
            version: SIDECAR_VERSION,
            space: SpaceHeader::of(&self.space),
        };
        let mut body = Vec::with_capacity(rows.len() + 1);
        body.push(serde_json::to_string(&header).unwrap_or_default());
        for row in &rows {
            body.push(serde_json::to_string(row).unwrap_or_default());
        }
        let _ = write_state_file(&self.file, &format!("{}\n", body.join("\n"))).await;
        let stamp = self.stamp_of().await;
        if let Ok(mut state) = self.state.lock() {
            state.stale_space = None;
            state.disk_rows = state.by_hash.len();
            state.stamp = stamp;
        }
    }

    /// The ranked search, refusing a stale or mismatched space rather than
    /// answering with scores that rank by nothing.
    pub async fn search(&self, query: &[f64], limit: usize) -> Result<Vec<ScoredId>, String> {
        if let Some(db) = self.db() {
            if limit == 0 || query.is_empty() {
                return Ok(Vec::new());
            }
            self.guard(&db, query).await?;
            return db_search(
                &db,
                std::slice::from_ref(&self.ns),
                &self.space.id,
                query,
                limit,
            )
            .await;
        }
        self.ensure_loaded().await;
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        self.refuse(query)?;
        let mut scored: Vec<ScoredId> = self
            .state
            .lock()
            .map(|state| {
                state
                    .by_hash
                    .values()
                    .map(|row| ScoredId {
                        id: row.id.clone(),
                        score: cosine(query, &row.v),
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Ties break on id so repeated identical queries return identical
        // order.
        scored.sort_by(by_score_then_id);
        scored.truncate(limit);
        Ok(scored)
    }

    /// `forget`: drop every row of one id and rewrite the sidecar.
    pub async fn forget(&self, id: &str) {
        if let Some(db) = self.db() {
            let _ = db.forget(&self.ns, id).await;
            return;
        }
        let target = self.file.clone();
        let store = self;
        with_state_lock(&target, || async {
            store.ensure_loaded().await;
            if let Ok(mut state) = store.state.lock() {
                state.by_hash.retain(|_hash, row| row.id != id);
            }
            store.flush().await;
        })
        .await;
    }
}

/// The seam `persistFacts` reads: the boxed-future adapter over the async
/// store.
impl VectorIndex for VectorStore {
    fn search<'a>(
        &'a self,
        vector: &'a [f64],
        limit: usize,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<(String, f64)>, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            VectorStore::search(self, vector, limit)
                .await
                .map(|scored| scored.into_iter().map(|hit| (hit.id, hit.score)).collect())
        })
    }

    fn upsert<'a>(
        &'a self,
        entries: &'a [(String, String, Vec<f64>)],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            VectorStore::upsert(self, entries)
                .await
                .map_err(|error| error.message)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embeddings::make_space;
    use crate::test_support::temp_dir;

    fn space() -> EmbeddingSpace {
        make_space("fixture-model", 3.0, None).unwrap_or_else(|error| panic!("{error}"))
    }

    fn row(id: &str, content: &str, vector: Vec<f64>) -> (String, String, Vec<f64>) {
        (id.to_owned(), content.to_owned(), vector)
    }

    #[tokio::test]
    async fn an_upsert_appends_and_a_reload_reads_the_same_vectors() {
        let dir = temp_dir("memory-vectors-");
        let store = vector_store_for(dir.path(), "team", &space());
        store
            .upsert(&[row("m1", "a memory", vec![1.0, 0.0, 0.0])])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let fresh = VectorStore::open(dir.path(), "team", &space());
        fresh.load().await;
        let hits = fresh.search(&[1.0, 0.0, 0.0], 1).await;
        match hits {
            Ok(hits) => assert_eq!(hits.len(), 1),
            Err(error) => panic!("{error}"),
        }
        // A ranked search always answers; the orthogonal query scores near
        // zero but still names the only row.
        let hits = fresh.search(&[0.0, 1.0, 0.0], 1).await.unwrap_or_default();
        match hits.first() {
            Some(hit) => assert!(hit.score.abs() < 1e-9, "orthogonal cosine: {}", hit.score),
            None => panic!("a ranked search answers with the stored rows"),
        }
    }

    #[tokio::test]
    async fn a_sidecar_from_another_space_refuses_to_search_and_reembeds() {
        let dir = temp_dir("memory-vectors-space-");
        let store = vector_store_for(dir.path(), "team", &space());
        store
            .upsert(&[row("m1", "a memory", vec![1.0, 0.0, 0.0])])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let other =
            make_space("fixture-model", 3.0, Some("r2")).unwrap_or_else(|error| panic!("{error}"));
        let other_store = vector_store_for(dir.path(), "team", &other);
        assert!(other_store.needs_reembedding().await);
        assert!(other_store.search(&[1.0, 0.0, 0.0], 1).await.is_err());
        // The first upsert in the new space rewrites the header.
        other_store
            .upsert(&[row("m2", "another", vec![0.0, 1.0, 0.0])])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(!other_store.needs_reembedding().await);
    }

    #[tokio::test]
    async fn forget_drops_every_row_of_one_id() {
        let dir = temp_dir("memory-vectors-forget-");
        let store = vector_store_for(dir.path(), "team", &space());
        store
            .upsert(&[
                row("m1", "a memory", vec![1.0, 0.0, 0.0]),
                row("m2", "another", vec![0.0, 1.0, 0.0]),
            ])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        store.forget("m1").await;
        let raw = std::fs::read_to_string(sidecar_path(dir.path(), "team"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(raw.contains("\"m2\""));
        assert!(!raw.contains("\"m1\""));
    }

    #[tokio::test]
    async fn a_database_root_keeps_vectors_out_of_the_sidecar() {
        use memory_store::registry::{AnyStateStore, bind_state_store};
        use memory_store::sqlite::{DEFAULT_FILE, open_sqlite};

        let dir = temp_dir("memory-vectors-db-");
        let db = open_sqlite(&dir.path().join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
        let binding = bind_state_store(
            dir.path(),
            AnyStateStore::Sqlite(db.state()),
            Some(AnyVectorStore::Sqlite(db.vectors())),
            None,
        );
        let store = vector_store_for(dir.path(), "team", &space());
        store
            .upsert(&[
                row("m1", "a memory", vec![1.0, 0.0, 0.0]),
                row("m2", "another", vec![0.0, 1.0, 0.0]),
            ])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        vector_store_for(dir.path(), "other", &space())
            .upsert(&[row("m3", "elsewhere", vec![0.9, 0.1, 0.0])])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(!sidecar_path(dir.path(), "team").exists());

        let items = [
            ("m1".to_owned(), "a memory".to_owned()),
            ("mX".to_owned(), "another".to_owned()),
            ("m9".to_owned(), "never embedded".to_owned()),
        ];
        let missing: Vec<String> = store
            .missing(&items)
            .await
            .into_iter()
            .map(|m| m.0)
            .collect();
        assert_eq!(missing, ["mX", "m9"]);
        assert_eq!(
            store.vectors_for(&items).await.get("m1"),
            Some(&vec![1.0, 0.0, 0.0])
        );

        let hits = store.search(&[1.0, 0.0, 0.0], 5).await.unwrap_or_default();
        assert_eq!(
            hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            ["m1", "m2"]
        );
        let set = ["team".to_owned(), "other".to_owned()];
        let both = search_sidecars(dir.path(), &set, &space(), &[1.0, 0.0, 0.0], 2)
            .await
            .unwrap_or_default();
        assert_eq!(
            both.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            ["m1", "m3"]
        );
        assert!(store.search(&[1.0, 0.0], 5).await.is_err());

        let other = make_space("fixture-model", 3.0, Some("r2")).unwrap_or_else(|e| panic!("{e}"));
        let moved = VectorStore::open(dir.path(), "team", &other);
        assert!(moved.needs_reembedding().await);
        assert!(moved.search(&[1.0, 0.0, 0.0], 1).await.is_err());
        assert!(
            search_sidecars(dir.path(), &set, &other, &[1.0, 0.0, 0.0], 2)
                .await
                .is_err()
        );

        store.forget("m1").await;
        let hits = store.search(&[1.0, 0.0, 0.0], 5).await.unwrap_or_default();
        assert_eq!(
            hits.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
            ["m2"]
        );
        drop(binding);
    }
}
