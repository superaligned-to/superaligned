use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use memory_core::js_text::js_trim;
use memory_core::namespaces::{namespace_set, namespace_set_key};
use memory_core::search::bm25::Bm25Index;
use memory_core::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use memory_core::source::{MapSource, MemorySource};
use memory_core::temporal::is_indexable;
use memory_store::port::{StorageLike, StoreError};

use crate::costs::with_cost_stage;
use crate::embeddings::{EmbedOpts, EmbeddingSpace, Embeddings};
use crate::persist::{VectorFuture, VectorIndex};
use crate::sources;
use crate::vector_store::{VectorStore, search_sidecars, vector_store_for};

pub struct ReadSetVectors {
    data_dir: PathBuf,
    read: Vec<String>,
    space: EmbeddingSpace,
    write: Arc<VectorStore>,
}

impl ReadSetVectors {
    #[must_use]
    pub fn new(
        data_dir: &Path,
        read: &[String],
        space: EmbeddingSpace,
        write: Arc<VectorStore>,
    ) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            read: read.to_vec(),
            space,
            write,
        }
    }
}

impl VectorIndex for ReadSetVectors {
    fn search<'a>(
        &'a self,
        vector: &'a [f64],
        limit: usize,
    ) -> VectorFuture<'a, Vec<(String, f64)>> {
        if self.read.len() == 1 {
            return VectorIndex::search(self.write.as_ref(), vector, limit);
        }
        Box::pin(async move {
            let hits =
                search_sidecars(&self.data_dir, &self.read, &self.space, vector, limit).await?;
            Ok(hits.into_iter().map(|h| (h.id, h.score)).collect())
        })
    }

    fn upsert<'a>(&'a self, entries: &'a [(String, String, Vec<f64>)]) -> VectorFuture<'a, ()> {
        VectorIndex::upsert(self.write.as_ref(), entries)
    }
}

pub fn read_set_vectors(
    data_dir: &Path,
    write_ns: &str,
    read: &[String],
    embeddings: &dyn Embeddings,
) -> Result<ReadSetVectors, String> {
    let space = embeddings.space().map_err(|e| e.to_string())?;
    let write = vector_store_for(data_dir, write_ns, &space);
    Ok(ReadSetVectors::new(data_dir, read, space, write))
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

pub const EXCEEDED: &str = "query embedding exceeded semantic budget";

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
        with_cost_stage("embed: search", embeddings.embed(&texts, opts))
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
    set: &[String],
    query: &[f64],
    limit: i64,
) -> VectorHalf {
    let space = embeddings.space().map_err(|e| e.to_string())?;
    let hits = search_sidecars(data_dir, set, &space, query, limit.max(0) as usize).await?;
    Ok(hits
        .into_iter()
        .map(|h| SearchHit {
            id: h.id,
            score: h.score,
        })
        .collect())
}

pub async fn vector_half(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
    set: &[String],
    text: &str,
    limit: i64,
    semantic_deadline: Option<tokio::time::Instant>,
) -> VectorHalf {
    let query = embed_query(embeddings, text, semantic_deadline).await?;
    search_half(data_dir, embeddings, set, &query, limit).await
}

pub async fn vector_halves(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
    set: &[String],
    turn_set: &[String],
    text: &str,
    limit: i64,
    semantic_deadline: Option<tokio::time::Instant>,
) -> (VectorHalf, VectorHalf) {
    let query = match embed_query(embeddings, text, semantic_deadline).await {
        Ok(q) => q,
        Err(e) => return (Err(e.clone()), Err(e)),
    };
    let facts = search_half(data_dir, embeddings, set, &query, limit).await;
    let turns = search_half(data_dir, embeddings, turn_set, &query, limit).await;
    (facts, turns)
}

#[must_use]
pub fn bm25_of(source: &MapSource, set: &[String]) -> Bm25Index {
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
        if js_trim(&query.namespace).is_empty() {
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

pub struct NoSearch;

impl SearchBackend for NoSearch {
    fn search(&mut self, _query: &SearchQuery) -> SearchOutcome {
        SearchOutcome::Err {
            error: "search is not available here".to_owned(),
        }
    }

    fn reindex(&mut self, _namespace: &str) -> usize {
        0
    }
}

pub async fn arm_one(
    data_dir: &Path,
    embeddings: Option<&dyn Embeddings>,
    namespace: &str,
    namespaces: Option<&[String]>,
    text: &str,
    limit: i64,
    semantic_deadline: Option<tokio::time::Instant>,
) -> HashMap<String, VectorHalf> {
    let mut out = HashMap::new();
    let Some(embeddings) = embeddings else {
        return out;
    };
    if limit <= 0 || namespace.trim().is_empty() {
        return out;
    }
    let set = match namespaces {
        Some(list) => namespace_set(list),
        None => namespace_set(&[namespace.to_owned()]),
    };
    out.insert(
        text.to_owned(),
        vector_half(data_dir, embeddings, &set, text, limit, semantic_deadline).await,
    );
    out
}

pub async fn arm_with_turns(
    data_dir: &Path,
    embeddings: &dyn Embeddings,
    namespace: &str,
    namespaces: &[String],
    text: &str,
    limit: i64,
    semantic_deadline: Option<tokio::time::Instant>,
) -> (HashMap<String, VectorHalf>, VectorHalf) {
    let set = namespace_set(namespaces);
    let turn_set: Vec<String> = set.iter().map(|ns| sources::vector_namespace(ns)).collect();
    if limit <= 0 || namespace.trim().is_empty() {
        return (HashMap::new(), Err("no query".to_owned()));
    }
    let (facts, turns) = vector_halves(
        data_dir,
        embeddings,
        &set,
        &turn_set,
        text,
        limit,
        semantic_deadline,
    )
    .await;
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
