//! The concrete vector store: a thin handle over the database vector tables,
//! one row per (space, owner), where an owner is a node or a source turn.
//!
//! Re-embedding the corpus on boot cannot meet a five-second cold start, makes
//! the embedding API a hard startup dependency, and re-bills every restart, so
//! vectors persist beside the memories. A space other than the configured one
//! is not merged in and not compared against (cosine between two models'
//! vectors is a number that means nothing); searching it is refused until the
//! corpus is embedded again.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use bfm_core::content_hash::compute_hash;
use bfm_core::namespaces::{NAMESPACE, decode_namespace};
use bfm_store::port::{StateStore as _, StoreError};
use bfm_store::postgres::PostgresStateStore;
use bfm_store::postgres_vectors::PgVectors;
use bfm_store::registry::vector_store_at;
use bfm_store::vectors::{AnyVectorStore, Owner, SpaceHeader as DbSpace, VectorError, VectorRow};
use serde::{Deserialize, Serialize};

use crate::embeddings::{EmbeddingSpace, EmbeddingSpaceError};
use crate::persist::VectorIndex;

pub const SIDECAR: &str = "vectors.jsonl";
pub const SIDECAR_VERSION: i64 = 2;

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

/// The name a sidecar files `owner`'s vectors under: the one pool for node
/// vectors, and the turn pool beside it.
#[must_use]
pub fn sidecar_name(owner: Owner) -> String {
    match owner {
        Owner::Node => NAMESPACE.to_owned(),
        Owner::Turn => format!("sources:{NAMESPACE}"),
    }
}

/// The reader of [`sidecar_name`]; `None` for a name no vector is filed under.
#[must_use]
pub fn sidecar_owner(name: &str) -> Option<Owner> {
    [Owner::Node, Owner::Turn]
        .into_iter()
        .find(|owner| sidecar_name(*owner) == name)
}

#[must_use]
pub fn parse_sidecar(owner: Owner, raw: &str) -> Option<(DbSpace, Vec<VectorRow>)> {
    let mut lines = raw.split('\n').filter(|l| !l.trim().is_empty());
    let h: SidecarHeader = serde_json::from_str(lines.next()?).ok()?;
    if h.version != SIDECAR_VERSION || h.space.id.is_empty() {
        return None;
    }
    let dims = h.space.dimensions as usize;
    let mut by_id: std::collections::BTreeMap<String, VectorRow> = Default::default();
    for l in lines {
        let Ok(r) = serde_json::from_str::<SidecarRow>(l) else {
            continue;
        };
        if r.v.len() != dims {
            continue;
        }
        by_id.insert(
            r.id.clone(),
            VectorRow {
                owner,
                space_id: h.space.id.clone(),
                hash: Some(r.hash).filter(|hash| !hash.is_empty()),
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
    Some((space, by_id.into_values().collect()))
}

/// Moves sidecars a PostgreSQL install kept in its state table, before the
/// vectors had tables of their own, into those tables once: an owner kind the
/// tables already hold is left alone, as is a sidecar that names a node the
/// store no longer has, and an imported sidecar is removed so it cannot come
/// back after its rows are forgotten.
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
        let Some(owner) = sidecar_owner(&decode_namespace(enc)) else {
            continue;
        };
        if held.iter().any(|(h, _)| *h == owner) {
            continue;
        }
        let Some(raw) = state.read(&key).await? else {
            continue;
        };
        let Some((space, rows)) = parse_sidecar(owner, &raw) else {
            continue;
        };
        match vectors.upsert(&space, rows).await {
            Ok(()) => {}
            Err(VectorError::NoNode(_)) => continue,
            Err(e) => return Err(e.into()),
        }
        state.remove(&key).await?;
        n += 1;
    }
    Ok(n)
}

pub(crate) fn to_f32(v: &[f64]) -> Vec<f32> {
    v.iter().map(|x| *x as f32).collect()
}

pub(crate) fn db_space(s: &EmbeddingSpace) -> DbSpace {
    DbSpace {
        id: s.id.clone(),
        model: s.model.clone(),
        dimensions: s.dimensions,
        revision: s.revision.clone(),
    }
}

pub(crate) fn no_store(at: &Path) -> String {
    format!("no vector store is bound for {}", at.display())
}

/// The store for one owner kind and space, shared for the life of the process.
type StoreKey = (PathBuf, Owner, String);

fn shared_stores() -> &'static Mutex<HashMap<StoreKey, Arc<VectorStore>>> {
    static STORES: OnceLock<Mutex<HashMap<StoreKey, Arc<VectorStore>>>> = OnceLock::new();
    STORES.get_or_init(|| Mutex::new(HashMap::new()))
}

#[must_use]
pub fn vector_store_for(data_dir: &Path, owner: Owner, space: &EmbeddingSpace) -> Arc<VectorStore> {
    let key = (data_dir.to_path_buf(), owner, space.id.clone());
    let mut held = match shared_stores().lock() {
        Ok(held) => held,
        Err(poisoned) => poisoned.into_inner(),
    };
    Arc::clone(
        held.entry(key)
            .or_insert_with(|| Arc::new(VectorStore::open(data_dir, owner, space))),
    )
}

/// Evicts cached [`VectorStore`] handles rooted at or beneath `data_dir`.
pub fn evict_vector_stores(data_dir: &Path) {
    let mut held = match shared_stores().lock() {
        Ok(held) => held,
        Err(poisoned) => poisoned.into_inner(),
    };
    held.retain(|(path, _, _), _| path != data_dir && !path.starts_with(data_dir));
}

#[derive(Debug)]
pub struct VectorStore {
    at: PathBuf,
    owner: Owner,
    space: EmbeddingSpace,
    stale: Mutex<Option<EmbeddingSpace>>,
}

impl VectorStore {
    /// A fresh instance, not the process-shared one.
    #[must_use]
    pub fn open(data_dir: &Path, owner: Owner, space: &EmbeddingSpace) -> Self {
        Self {
            at: data_dir.to_path_buf(),
            owner,
            space: space.clone(),
            stale: Mutex::new(None),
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

    /// The space the stored vectors were written in, when it differs from the
    /// configured one: every stored vector is unusable until the corpus is
    /// embedded again.
    pub fn superseded_space(&self) -> Option<EmbeddingSpace> {
        self.stale.lock().ok().and_then(|stale| stale.clone())
    }

    pub async fn needs_reembedding(&self) -> bool {
        if let Some(db) = self.db() {
            let _ = self.db_status(&db).await;
        } else if let Ok(mut slot) = self.stale.lock() {
            *slot = None;
        }
        self.superseded_space().is_some()
    }

    fn db(&self) -> Option<Arc<AnyVectorStore>> {
        vector_store_at(&self.at)
    }

    /// The configured space has no rows for this owner kind and another
    /// space does.
    async fn db_status(&self, db: &AnyVectorStore) -> Result<(), String> {
        let st = db
            .space_status(self.owner, &self.space.id)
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
        if let Ok(mut slot) = self.stale.lock() {
            *slot = stale;
        }
        Ok(())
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
        let ids: Vec<String> = items.iter().map(|(id, _)| id.clone()).collect();
        db.lookup(self.owner, &self.space.id, &ids)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.memory_id.clone(), r))
            .collect()
    }

    /// Content whose vector is absent, unhashed, or was made from other
    /// content, so a caller embeds only what it must. A caller-supplied vector
    /// carries `hash: None` and is treated as unverified here so it cannot
    /// satisfy or poison embedder/dedup recall.
    pub async fn missing(&self, items: &[(String, String)]) -> Vec<(String, String, String)> {
        let known = match self.db() {
            Some(db) => self.db_rows(&db, items).await,
            None => HashMap::new(),
        };
        items
            .iter()
            .filter_map(|(id, content)| {
                let hash = compute_hash(content);
                match known.get(id) {
                    Some(r) if r.hash.as_deref() == Some(hash.as_str()) => None,
                    _ => Some((id.clone(), content.clone(), hash)),
                }
            })
            .collect()
    }

    /// Vectors for content the caller holds, keyed by id; a miss means it was
    /// never embedded, has no hash (caller-supplied), or was embedded from
    /// other content.
    pub async fn vectors_for(&self, items: &[(String, String)]) -> HashMap<String, Vec<f64>> {
        let Some(db) = self.db() else {
            return HashMap::new();
        };
        let known = self.db_rows(&db, items).await;
        items
            .iter()
            .filter_map(|(id, content)| {
                let r = known.get(id)?;
                if r.hash.as_deref() != Some(compute_hash(content).as_str()) {
                    return None;
                }
                Some((id.clone(), r.v.iter().map(|x| f64::from(*x)).collect()))
            })
            .collect()
    }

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
        let Some(db) = self.db() else {
            return Err(EmbeddingSpaceError {
                message: no_store(&self.at),
            });
        };
        let rows = entries
            .iter()
            .map(|(id, content, v)| VectorRow {
                owner: self.owner,
                space_id: self.space.id.clone(),
                hash: Some(compute_hash(content)),
                memory_id: id.clone(),
                v: to_f32(v),
            })
            .collect();
        db.upsert(&db_space(&self.space), rows)
            .await
            .map_err(|e| EmbeddingSpaceError {
                message: e.to_string(),
            })?;
        if let Ok(mut stale) = self.stale.lock() {
            *stale = None;
        }
        Ok(())
    }

    /// The ranked search, refusing a stale or mismatched space rather than
    /// answering with scores that rank by nothing.
    pub async fn search(&self, query: &[f64], limit: usize) -> Result<Vec<ScoredId>, String> {
        let Some(db) = self.db() else {
            return Err(no_store(&self.at));
        };
        if limit == 0 || query.is_empty() {
            return Ok(Vec::new());
        }
        self.db_status(&db).await?;
        self.refuse(query)?;
        let hits = db
            .search(self.owner, &self.space.id, &to_f32(query), limit)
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

    pub async fn forget(&self, id: &str) {
        if let Some(db) = self.db() {
            let _ = db.forget(self.owner, id).await;
        }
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
    use crate::test_support::{seed_nodes, temp_dir};

    fn space() -> EmbeddingSpace {
        make_space("fixture-model", 3.0, None).unwrap_or_else(|error| panic!("{error}"))
    }

    fn row(id: &str, content: &str, vector: Vec<f64>) -> (String, String, Vec<f64>) {
        (id.to_owned(), content.to_owned(), vector)
    }

    fn ids(hits: &[ScoredId]) -> Vec<&str> {
        hits.iter().map(|h| h.id.as_str()).collect()
    }

    #[tokio::test]
    async fn an_unbound_root_has_no_vector_store() {
        let dir =
            std::env::temp_dir().join(format!("memory-vectors-unbound-{}", uuid::Uuid::new_v4()));
        let store = vector_store_for(&dir, Owner::Node, &space());
        assert!(
            store
                .upsert(&[row("m1", "a memory", vec![1.0, 0.0, 0.0])])
                .await
                .is_err()
        );
        assert!(store.search(&[1.0, 0.0, 0.0], 1).await.is_err());
    }

    #[tokio::test]
    async fn a_space_other_than_the_stored_one_refuses_to_search_and_reembeds() {
        let dir = temp_dir("memory-vectors-space-");
        seed_nodes(&dir.storage(), &["m1", "m2"]).await;
        let store = vector_store_for(dir.path(), Owner::Node, &space());
        store
            .upsert(&[row("m1", "a memory", vec![1.0, 0.0, 0.0])])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        let other =
            make_space("fixture-model", 3.0, Some("r2")).unwrap_or_else(|error| panic!("{error}"));
        let other_store = vector_store_for(dir.path(), Owner::Node, &other);
        assert!(other_store.needs_reembedding().await);
        assert!(other_store.search(&[1.0, 0.0, 0.0], 1).await.is_err());
        other_store
            .upsert(&[row("m2", "another", vec![0.0, 1.0, 0.0])])
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(!other_store.needs_reembedding().await);
    }

    #[tokio::test]
    async fn vectors_live_in_the_bound_database_by_owner_and_forget_drops_an_id() {
        let dir = temp_dir("memory-vectors-db-");
        seed_nodes(&dir.storage(), &["m1", "m2"]).await;
        let store = vector_store_for(dir.path(), Owner::Node, &space());
        store
            .upsert(&[
                row("m1", "a memory", vec![1.0, 0.0, 0.0]),
                row("m2", "another", vec![0.0, 1.0, 0.0]),
            ])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let turns = vector_store_for(dir.path(), Owner::Turn, &space());
        turns
            .upsert(&[row("turn-3", "said elsewhere", vec![0.9, 0.1, 0.0])])
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let items = [
            ("m1".to_owned(), "a memory".to_owned()),
            ("m2".to_owned(), "another, reworded".to_owned()),
            ("m9".to_owned(), "never embedded".to_owned()),
        ];
        let missing: Vec<String> = store
            .missing(&items)
            .await
            .into_iter()
            .map(|m| m.0)
            .collect();
        assert_eq!(missing, ["m2", "m9"]);
        let known = store.vectors_for(&items).await;
        assert_eq!(known.get("m1"), Some(&vec![1.0, 0.0, 0.0]));
        assert_eq!(known.len(), 1, "a vector made from other content is not it");

        let hits = store.search(&[1.0, 0.0, 0.0], 5).await.unwrap_or_default();
        assert_eq!(ids(&hits), ["m1", "m2"]);
        let said = turns.search(&[1.0, 0.0, 0.0], 5).await.unwrap_or_default();
        assert_eq!(ids(&said), ["turn-3"]);
        assert!(store.search(&[1.0, 0.0], 5).await.is_err());

        store.forget("m1").await;
        let hits = store.search(&[1.0, 0.0, 0.0], 5).await.unwrap_or_default();
        assert_eq!(ids(&hits), ["m2"]);
    }

    #[test]
    fn a_sidecar_is_filed_under_the_owner_it_holds_vectors_for() {
        assert_eq!(sidecar_name(Owner::Node), "default");
        assert_eq!(sidecar_name(Owner::Turn), "sources:default");
        assert_eq!(sidecar_owner("default"), Some(Owner::Node));
        assert_eq!(sidecar_owner("sources:default"), Some(Owner::Turn));
        assert_eq!(sidecar_owner("team"), None);
    }

    #[test]
    fn evict_vector_stores_drops_only_target_graph_root() {
        let dir = temp_dir("memory-vectors-evict-");
        let graph_dir = dir.path().join("graphs").join("alpha");
        let default_vs = vector_store_for(dir.path(), Owner::Node, &space());
        let graph_vs = vector_store_for(&graph_dir, Owner::Node, &space());

        evict_vector_stores(&graph_dir);

        assert!(Arc::ptr_eq(
            &default_vs,
            &vector_store_for(dir.path(), Owner::Node, &space())
        ));
        assert!(!Arc::ptr_eq(
            &graph_vs,
            &vector_store_for(&graph_dir, Owner::Node, &space())
        ));
    }

    #[tokio::test]
    async fn unhashed_rows_are_treated_as_unverified_by_missing_and_vectors_for() {
        let dir = temp_dir("memory-vectors-unhashed-");
        seed_nodes(&dir.storage(), &["m1"]).await;
        let sp = space();
        let db = vector_store_at(dir.path()).unwrap_or_else(|| panic!("bound"));
        db.upsert(
            &DbSpace {
                id: sp.id.clone(),
                model: sp.model.clone(),
                dimensions: sp.dimensions,
                revision: sp.revision.clone(),
            },
            vec![VectorRow {
                owner: Owner::Node,
                space_id: sp.id.clone(),
                hash: None,
                memory_id: "m1".to_owned(),
                v: vec![1.0, 0.0, 0.0],
            }],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        let store = vector_store_for(dir.path(), Owner::Node, &sp);
        let items = [("m1".to_owned(), "a memory".to_owned())];
        let missing = store.missing(&items).await;
        assert_eq!(
            missing.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(),
            vec!["m1"],
            "hash: None row must be treated as missing/unverified"
        );
        let vecs = store.vectors_for(&items).await;
        assert!(
            !vecs.contains_key("m1"),
            "hash: None row must not be returned by vectors_for"
        );
        let hits = store
            .search(&[1.0, 0.0, 0.0], 5)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ids(&hits), ["m1"]);
    }
}
