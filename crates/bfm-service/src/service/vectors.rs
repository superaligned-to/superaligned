//! Vector search over the graph: snapshots, arming, the search backend, and
//! vectors the caller computed itself.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use bfm_core::namespaces::{namespace_set, namespace_set_key};
use bfm_core::search::bm25::Bm25Index;
use bfm_core::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use bfm_core::source::{MapSource, MemorySource};
use bfm_core::temporal::is_indexable;
use bfm_store::port::{StorageLike, StoreError};
use bfm_store::registry::vector_store_at;
use bfm_store::vectors::{AnyVectorStore, Owner, VectorError, VectorRow, check_vector};

use super::MemoryService;
use crate::config::EmbeddingDriver;
use crate::embeddings::vector_store::{
    ScoredId, VectorStore, db_space, no_store, to_f32, vector_store_for,
};
use crate::embeddings::{EmbedOpts, EmbeddingSpace, Embeddings, space_id};
use crate::fault::{Fault, ServiceCode};

/// The node vectors of the configured embedding space.
pub fn node_vectors(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
) -> Result<Arc<VectorStore>, String> {
    let space = embeddings.space().map_err(|e| e.to_string())?;
    Ok(vector_store_for(data_dir, Owner::Node, &space))
}

impl<S: StorageLike + 'static> MemoryService<S> {
    fn vectors(&self) -> Result<Arc<AnyVectorStore>, Fault> {
        vector_store_at(&self.data_dir).ok_or_else(|| Fault::internal(no_store(&self.data_dir)))
    }

    /// Stores `vector` as node `id`'s vector in `space`, replacing the one the
    /// node holds there. The first write to name a space creates it, and no
    /// embedding provider is involved.
    ///
    /// # Errors
    ///
    /// Bad request for a space over `vector_max_dimensions` and for a vector
    /// the space cannot rank, both before anything reaches the store;
    /// conflict when the space exists with another model, dimensionality or
    /// revision; not found when no node has `id`.
    fn targets_configured_space(&self, space: &EmbeddingSpace) -> bool {
        if let Some(emb) = &self.embeddings
            && let Ok(configured) = emb.space()
            && configured.id == space.id
        {
            return true;
        }
        if self.cfg.embedding_driver != EmbeddingDriver::None {
            if let Some(dims) = self.cfg.embedding_dimensions {
                if space_id(&self.cfg.embedding_model, f64::from(dims), None)
                    .is_ok_and(|id| id == space.id)
                {
                    return true;
                }
            } else if space_id(&self.cfg.embedding_model, f64::from(space.dimensions), None)
                .is_ok_and(|id| id == space.id)
                || space_id(
                    &self.cfg.embedding_model,
                    f64::from(space.dimensions),
                    space.revision.as_deref(),
                )
                .is_ok_and(|id| id == space.id)
            {
                return true;
            }
        }
        false
    }

    pub async fn put_vector(
        &self,
        _p: bfm_core::access::Permit<'_, bfm_core::access::Write>,
        id: &str,
        space: &EmbeddingSpace,
        vector: &[f64],
    ) -> Result<(), Fault> {
        if self.targets_configured_space(space) {
            return Err(Fault::service(
                ServiceCode::Conflict,
                format!(
                    "cannot write caller-supplied vectors into the configured embedding space {}",
                    space.id
                ),
            ));
        }
        let cap = self.cfg.vector_max_dimensions;
        if space.dimensions > cap {
            return Err(Fault::bad_request(format!(
                "the space {} has {} dimensions and vector_max_dimensions is {cap}",
                space.id, space.dimensions
            )));
        }
        let row = VectorRow {
            owner: Owner::Node,
            space_id: space.id.clone(),
            hash: None,
            memory_id: id.to_owned(),
            v: to_f32(vector),
        };
        self.vectors()?
            .upsert(&db_space(space), vec![row])
            .await
            .map_err(|err| match err {
                VectorError::Invalid(msg) => Fault::bad_request(msg),
                VectorError::Space(msg) => Fault::service(ServiceCode::Conflict, msg),
                VectorError::NoNode(msg) => Fault::not_found(msg),
                VectorError::Store(err) => err.into(),
            })
    }

    /// The nodes nearest `query` in the space `space_id`, best first, over the
    /// vectors stored there whoever made them.
    ///
    /// # Errors
    ///
    /// Not found when no write has named the space; bad request for a query
    /// the space cannot rank.
    pub async fn nearest(
        &self,
        _p: bfm_core::access::Permit<'_, bfm_core::access::Read>,
        space_id: &str,
        query: &[f64],
        limit: usize,
    ) -> Result<Vec<ScoredId>, Fault> {
        let db = self.vectors()?;
        let space = db
            .space(space_id)
            .await?
            .ok_or_else(|| Fault::not_found(format!("no such vector space: {space_id}")))?;
        let query = to_f32(query);
        check_vector(&query, space.dimensions)
            .map_err(|why| Fault::bad_request(format!("the query vector {why}")))?;
        let hits = db.search(Owner::Node, space_id, &query, limit).await?;
        Ok(hits
            .into_iter()
            .map(|h| ScoredId {
                id: h.memory_id,
                score: h.score,
            })
            .collect())
    }
}

pub async fn snapshot<S: StorageLike>(
    storage: &S,
    namespaces: &[String],
) -> Result<MapSource, StoreError> {
    let mut src = MapSource::new();
    for ns in namespaces {
        for file in storage.read_all_memories(Some(ns)).await? {
            src.push(file);
        }
    }
    Ok(src)
}

pub type VectorHalf = Result<Vec<SearchHit>, String>;

pub(super) const EXCEEDED: &str = "query embedding exceeded semantic budget";

async fn embed_query(
    embeddings: &dyn Embeddings,
    text: &str,
    semantic_deadline: Option<tokio::time::Instant>,
) -> Result<Vec<f64>, String> {
    let embed = async {
        let opts = match semantic_deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(EXCEEDED.to_owned());
                }
                EmbedOpts {
                    timeout_ms: Some((remaining.as_millis() as u64).max(1)),
                    max_retries: Some(0),
                    ..EmbedOpts::default()
                }
            }
            None => EmbedOpts::default(),
        };
        let texts = [text.to_owned()];
        embeddings
            .embed(&texts, opts)
            .await
            .map_err(|e| e.to_string())
    };
    // Bound the entire provider future, including custom providers and metering,
    // rather than relying on an HTTP timeout that starts after setup.
    let vectors = match semantic_deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, embed)
            .await
            .map_err(|_| EXCEEDED.to_owned())??,
        None => embed.await?,
    };
    vectors
        .into_iter()
        .next()
        .ok_or_else(|| "no query vector".to_owned())
}

async fn search_half(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
    owner: Owner,
    query: &[f64],
    limit: i64,
) -> VectorHalf {
    let space = embeddings.space().map_err(|e| e.to_string())?;
    let hits = vector_store_for(data_dir, owner, &space)
        .search(query, limit.max(0) as usize)
        .await?;
    Ok(hits
        .into_iter()
        .map(|h| SearchHit {
            id: h.id,
            score: h.score,
        })
        .collect())
}

#[must_use]
pub(super) fn bm25_of(source: &MapSource, set: &[String]) -> Bm25Index {
    let parts: Vec<_> = set.iter().map(|ns| source.memories(ns)).collect();
    let docs: Vec<(&str, &str)> = parts
        .iter()
        .flat_map(|part| part.iter())
        .filter(|memory| is_indexable(&memory.frontmatter))
        .map(|memory| {
            (
                memory.frontmatter.id().unwrap_or_default(),
                memory.content.as_str(),
            )
        })
        .collect();
    let mut index = Bm25Index::new();
    index.replace(&docs);
    index
}

pub struct ArmedSearch<'a> {
    source: &'a MapSource,
    indexes: BTreeMap<String, Arc<Bm25Index>>,
    vectors: HashMap<String, VectorHalf>,
    lexical: Option<Lexical>,
}

struct Lexical {
    key: String,
    text: String,
    limit: i64,
    hits: Vec<(String, f64)>,
}

impl<'a> ArmedSearch<'a> {
    #[must_use]
    pub fn new(source: &'a MapSource, vectors: HashMap<String, VectorHalf>) -> Self {
        Self {
            source,
            indexes: BTreeMap::new(),
            vectors,
            lexical: None,
        }
    }

    /// Hits already computed for exactly this set, text and width, so the
    /// lexical half can run while the query embeds.
    #[must_use]
    pub fn with_lexical(
        mut self,
        key: &str,
        text: &str,
        limit: i64,
        hits: Vec<(String, f64)>,
    ) -> Self {
        self.lexical = Some(Lexical {
            key: key.to_owned(),
            text: text.to_owned(),
            limit,
            hits,
        });
        self
    }

    #[must_use]
    pub fn primed(mut self, key: String, index: Arc<Bm25Index>) -> Self {
        self.indexes.insert(key, index);
        self
    }

    fn rebuild(&mut self, set: &[String]) -> usize {
        let index = bm25_of(self.source, set);
        let size = index.size();
        self.indexes.insert(namespace_set_key(set), Arc::new(index));
        size
    }
}

impl SearchBackend for ArmedSearch<'_> {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome {
        if query.namespace.trim().is_empty() {
            return SearchOutcome::Err {
                error: "a namespace is required".to_owned(),
            };
        }
        if query.limit <= 0 {
            return SearchOutcome::Ok(SearchOk {
                lexical: Vec::new(),
                vector: Vec::new(),
                degraded: false,
                degraded_reason: None,
            });
        }
        let set = match &query.namespaces {
            Some(list) => namespace_set(list),
            None => namespace_set(std::slice::from_ref(&query.namespace)),
        };
        let key = namespace_set_key(&set);
        if !self.indexes.contains_key(&key) {
            self.rebuild(&set);
        }
        let Some(index) = self.indexes.get(&key) else {
            return SearchOutcome::Err {
                error: "lexical search failed: index missing after a rebuild".to_owned(),
            };
        };
        let hits = match self.lexical.take() {
            Some(l) if l.key == key && l.text == query.text && l.limit == query.limit => l.hits,
            _ => index.search(&query.text, query.limit),
        };
        let lexical = hits
            .into_iter()
            .map(|(id, score)| SearchHit { id, score })
            .collect();
        let mut ok = SearchOk {
            lexical,
            vector: Vec::new(),
            degraded: false,
            degraded_reason: None,
        };
        match self.vectors.get(&query.text) {
            Some(Ok(hits)) => ok.vector = hits.clone(),
            Some(Err(reason)) => {
                ok.degraded = true;
                ok.degraded_reason = Some(reason.clone());
            }
            None => {}
        }
        SearchOutcome::Ok(ok)
    }

    fn reindex(&mut self, namespace: &str) -> usize {
        let keys: Vec<String> = self.indexes.keys().cloned().collect();
        for key in keys {
            if key != namespace && key.split('\u{0}').any(|part| part == namespace) {
                self.indexes.remove(&key);
            }
        }
        self.rebuild(&[namespace.to_owned()])
    }
}

pub async fn arm_one(
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    text: &str,
    limit: i64,
    semantic_deadline: Option<tokio::time::Instant>,
) -> HashMap<String, VectorHalf> {
    let mut out = HashMap::new();
    let Some(embeddings) = embeddings else {
        return out;
    };
    if limit <= 0 {
        return out;
    }
    let half = match embed_query(embeddings, text, semantic_deadline).await {
        Ok(query) => search_half(data_dir, embeddings, Owner::Node, &query, limit).await,
        Err(e) => Err(e),
    };
    out.insert(text.to_owned(), half);
    out
}

pub(super) async fn arm_with_turns(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
    text: &str,
    limit: i64,
    semantic_deadline: Option<tokio::time::Instant>,
) -> (HashMap<String, VectorHalf>, VectorHalf) {
    if limit <= 0 {
        return (HashMap::new(), Err("no query".to_owned()));
    }
    let query = match embed_query(embeddings, text, semantic_deadline).await {
        Ok(q) => q,
        Err(e) => return (HashMap::from([(text.to_owned(), Err(e.clone()))]), Err(e)),
    };
    let facts = search_half(data_dir, embeddings, Owner::Node, &query, limit).await;
    let turns = search_half(data_dir, embeddings, Owner::Turn, &query, limit).await;
    (HashMap::from([(text.to_owned(), facts)]), turns)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed(source: &MapSource) -> (ArmedSearch<'_>, String) {
        let key = namespace_set_key(&namespace_set(&["ns".to_owned()]));
        let mut index = Bm25Index::new();
        index.replace(&[("m1", "amber renderer deploys to fly")]);
        (
            ArmedSearch::new(source, HashMap::new()).primed(key.clone(), Arc::new(index)),
            key,
        )
    }

    fn lexical_ids(search: &mut ArmedSearch<'_>, text: &str, limit: i64) -> Vec<String> {
        let q = SearchQuery::new(text, "ns", limit);
        match search.search(&q) {
            SearchOutcome::Ok(ok) => ok.lexical.into_iter().map(|h| h.id).collect(),
            SearchOutcome::Err { error } => panic!("{error}"),
        }
    }

    #[test]
    fn precomputed_lexical_hits_answer_the_matching_query() {
        let source = MapSource::new();
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 5, vec![("pre".to_owned(), 1.0)]);
        assert_eq!(lexical_ids(&mut search, "amber", 5), ["pre"]);
    }

    #[test]
    fn a_different_query_searches_the_index_instead() {
        let source = MapSource::new();
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 5, vec![("pre".to_owned(), 1.0)]);
        assert_eq!(lexical_ids(&mut search, "renderer", 5), ["m1"]);
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 3, vec![("pre".to_owned(), 1.0)]);
        assert_eq!(lexical_ids(&mut search, "amber", 5), ["m1"]);
    }
}
