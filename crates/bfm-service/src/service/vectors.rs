//! Vector search over the graph: snapshots, arming, the search backend, and
//! vectors the caller computed itself.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use bfm_core::graph::types::Node;
use bfm_core::namespaces::{namespace_set, namespace_set_key};
use bfm_core::search::bm25::Bm25Index;
use bfm_core::search::community::{
    CommunityHitMeta, CommunityMap, CommunityMode, apply_community_retrieval,
};
use bfm_core::search::hybrid::fuse;
use bfm_core::search::nodes::text_of;
use bfm_core::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use bfm_core::source::{MapSource, MemorySource};
use bfm_core::temporal::is_indexable;
use bfm_store::port::{StorageLike, StoreError};
use bfm_store::registry::vector_store_at;
use bfm_store::vectors::{AnyVectorStore, Owner, VectorError, VectorRow, check_vector};

use super::read::check_deadline;
use super::write::ensure_screened;
use super::{MemoryService, NodeView};
use crate::config::EmbeddingDriver;
use crate::embeddings::vector_store::{
    ScoredId, VectorStore, db_space, no_store, to_f32, vector_store_for,
};
use crate::embeddings::{EmbedOpts, EmbeddingSpace, Embeddings, space_id};
use crate::fault::{Fault, ServiceCode};
use crate::sanitize::{NeverStoreRule, screen_content};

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

/// What a vector arm searches with.
#[derive(Clone, Copy, Debug)]
pub enum Probe<'a> {
    /// A text the configured embedding driver turns into a query vector.
    Text(&'a str),
    /// A vector the caller computed, in a space they name.
    Embedding { space: &'a str, vector: &'a [f64] },
}

/// Community retrieval options for search and query endpoints.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityRetrieval {
    pub run_id: String,
    pub level: i32,
    pub mode: CommunityMode,
    pub weight: Option<f64>,
}

/// Inputs for a hybrid lexical + vector search merged with reciprocal-rank fusion.
#[derive(Clone, Copy, Debug)]
pub struct HybridQuery<'a> {
    pub text: &'a str,
    pub probe: Probe<'a>,
    pub lexical_weight: f64,
    pub vector_weight: f64,
    pub community: Option<&'a CommunityRetrieval>,
}

/// One ranked node. The ranks say which arm found it.
#[derive(Clone, Debug)]
pub struct Ranked {
    pub node: Node,
    pub score: f64,
    pub lexical_rank: Option<usize>,
    pub vector_rank: Option<usize>,
    pub community: Option<CommunityHitMeta>,
}

#[derive(Clone, Debug, Default)]
pub struct Ranking {
    pub hits: Vec<Ranked>,
    /// The space the vector arm searched, when one did.
    pub space: Option<String>,
    /// Why the vector arm returned nothing while the lexical arm answered.
    pub degraded_reason: Option<String>,
}

/// Most vectors read before the visibility filter drops retracted and
/// out-of-window nodes.
const MAX_FETCH: usize = 4000;

fn no_driver() -> Fault {
    Fault::bad_request(
        "vector search by text needs an embedding driver, and embedding_driver is \"none\"; \
         send a `vector` and its `space` instead",
    )
}

fn overfetch(limit: usize) -> usize {
    if limit == 0 {
        return 0;
    }
    limit.saturating_mul(8).clamp(256, MAX_FETCH).max(limit)
}

fn seed_width_for(limit: usize, community: Option<&CommunityRetrieval>) -> usize {
    match community {
        Some(cr)
            if !matches!(cr.mode, CommunityMode::Expand)
                && cr.weight.is_some_and(|w| w.is_finite() && w > 0.0) =>
        {
            limit.saturating_mul(4).clamp(limit, 1000)
        }
        _ => limit,
    }
}

fn finalize_ranked(
    seed_ranked: Vec<Ranked>,
    visible_nodes: &[Node],
    community: Option<&CommunityRetrieval>,
    map: Option<&CommunityMap>,
    limit: usize,
) -> Vec<Ranked> {
    let (Some(cr), Some(map)) = (community, map) else {
        return seed_ranked;
    };
    let seed_hits: Vec<SearchHit> = seed_ranked
        .iter()
        .map(|r| SearchHit {
            id: r.node.id.clone(),
            score: r.score,
        })
        .collect();
    let seed_ranks: HashMap<String, (Option<usize>, Option<usize>)> = seed_ranked
        .into_iter()
        .map(|r| (r.node.id, (r.lexical_rank, r.vector_rank)))
        .collect();
    let visible_ids: HashSet<&str> = visible_nodes.iter().map(|n| n.id.as_str()).collect();
    let node_by_id: HashMap<&str, &Node> =
        visible_nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let scored = apply_community_retrieval(&seed_hits, &visible_ids, map, &cr.mode, cr.weight, limit);
    scored
        .into_iter()
        .filter_map(|hit| {
            let node = (*node_by_id.get(hit.id.as_str())?).clone();
            let (lexical_rank, vector_rank) = seed_ranks
                .get(&hit.id)
                .copied()
                .unwrap_or((None, None));
            let meta = hit.community_id.map(|community_id| CommunityHitMeta {
                run_id: cr.run_id.clone(),
                level: cr.level,
                community_id,
                expanded: hit.expanded,
                seed_node_id: hit.seed_node_id,
            });
            Some(Ranked {
                node,
                score: hit.score,
                lexical_rank,
                vector_rank,
                community: meta,
            })
        })
        .collect()
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) async fn prepare_community(
        &self,
        community: Option<&CommunityRetrieval>,
        mut nodes: Vec<Node>,
    ) -> Result<(Vec<Node>, Option<CommunityMap>), Fault> {
        let Some(cr) = community else {
            return Ok((nodes, None));
        };
        if let Some(w) = cr.weight
            && (!w.is_finite() || w < 0.0)
        {
            return Err(Fault::range(
                "community.weight must be a finite non-negative number",
            ));
        }
        let map = self.load_community_map(&cr.run_id, cr.level).await?;
        if let CommunityMode::Filter(allowed) = &cr.mode {
            nodes.retain(|n| {
                map.community_of(&n.id)
                    .is_some_and(|cid| allowed.contains(&cid))
            });
        }
        Ok((nodes, Some(map)))
    }

    /// BM25 over the text of the nodes visible at `view`, best first.
    ///
    /// # Errors
    ///
    /// The store's failure, when it cannot read the revision, or unavailable
    /// when `deadline` expires.
    pub async fn search_lexical(
        &self,
        p: bfm_core::access::Permit<'_, bfm_core::access::Read>,
        view: NodeView,
        text: &str,
        limit: usize,
        community: Option<&CommunityRetrieval>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Ranking, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(text, &policy.never_store))?;
        check_deadline(deadline)?;
        let nodes = self.visible_nodes(view, deadline).await?;
        let (nodes, map) = self.prepare_community(community, nodes).await?;
        if limit == 0 {
            return Ok(Ranking::default());
        }
        let seed_limit = seed_width_for(limit, community);
        let seeds: Vec<Ranked> = lexical_arm(&nodes, text, seed_limit, deadline)?
            .into_iter()
            .enumerate()
            .map(|(i, (node, score))| Ranked {
                node,
                score,
                lexical_rank: Some(i + 1),
                vector_rank: None,
                community: None,
            })
            .collect();
        Ok(Ranking {
            hits: finalize_ranked(seeds, &nodes, community, map.as_ref(), limit),
            ..Ranking::default()
        })
    }

    /// The visible nodes nearest `probe`, best first.
    ///
    /// # Errors
    ///
    /// Bad request when a text probe has no embedding driver behind it, and
    /// unavailable when the driver fails or runs out of `deadline`.
    pub async fn search_vector(
        &self,
        p: bfm_core::access::Permit<'_, bfm_core::access::Read>,
        view: NodeView,
        probe: Probe<'_>,
        limit: usize,
        community: Option<&CommunityRetrieval>,
        deadline: tokio::time::Instant,
    ) -> Result<Ranking, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        screen_probe(probe, &policy.never_store)?;
        if let Probe::Text(_) = probe
            && self.embeddings.is_none()
        {
            return Err(no_driver());
        }
        let (nodes_res, probe_res) = tokio::join!(
            self.visible_nodes(view, Some(deadline)),
            self.resolve_probe(probe, deadline)
        );
        let nodes = nodes_res?;
        let (nodes, map) = self.prepare_community(community, nodes).await?;
        let (space, query, space_required) = probe_res.map_err(|failure| match failure {
            ArmFailure::Embed(reason) => Fault::unavailable(reason),
            ArmFailure::Fault(fault) => fault,
        })?;
        let seed_limit = seed_width_for(limit, community);
        let hits = self
            .filter_nearest(p, &nodes, &space, &query, space_required, seed_limit)
            .await?;
        let seeds: Vec<Ranked> = hits
            .into_iter()
            .enumerate()
            .map(|(i, (node, score))| Ranked {
                node,
                score,
                lexical_rank: None,
                vector_rank: Some(i + 1),
                community: None,
            })
            .collect();
        Ok(Ranking {
            hits: finalize_ranked(seeds, &nodes, community, map.as_ref(), limit),
            space: Some(space),
            degraded_reason: None,
        })
    }

    /// Lexical and vector arms merged by reciprocal-rank fusion. A provider
    /// failure on a text probe leaves the lexical answer and says why; a
    /// missing driver is an error, since nothing would ever be hybrid.
    ///
    /// # Errors
    ///
    /// As [`Self::search_vector`], apart from a provider failure.
    pub async fn search_hybrid(
        &self,
        p: bfm_core::access::Permit<'_, bfm_core::access::Read>,
        view: NodeView,
        query: HybridQuery<'_>,
        limit: usize,
        deadline: tokio::time::Instant,
    ) -> Result<Ranking, Fault> {
        self.check_graph(p)?;
        let policy = self.ingest_policy()?;
        ensure_screened(screen_content(query.text, &policy.never_store))?;
        screen_probe(query.probe, &policy.never_store)?;
        if let Probe::Text(_) = query.probe
            && self.embeddings.is_none()
        {
            return Err(no_driver());
        }
        let (nodes_res, probe_res) = tokio::join!(
            self.visible_nodes(view, Some(deadline)),
            self.resolve_probe(query.probe, deadline)
        );
        let nodes = nodes_res?;
        let (nodes, map) = self.prepare_community(query.community, nodes).await?;
        let width = limit.saturating_mul(4).clamp(limit, 1000);
        let lexical = lexical_arm(&nodes, query.text, width, Some(deadline))?;
        let (space, vector, degraded_reason) = match probe_res {
            Ok((space, vec, space_required)) => {
                let hits = self
                    .filter_nearest(p, &nodes, &space, &vec, space_required, width)
                    .await?;
                (Some(space), hits, None)
            }
            Err(ArmFailure::Embed(reason)) => (None, Vec::new(), Some(reason)),
            Err(ArmFailure::Fault(fault)) => return Err(fault),
        };
        let rank = |arm: &[(Node, f64)]| -> Vec<SearchHit> {
            arm.iter()
                .map(|(n, score)| SearchHit {
                    id: n.id.clone(),
                    score: *score,
                })
                .collect()
        };
        let fuse_limit = seed_width_for(limit, query.community);
        let fused = fuse(
            &rank(&lexical),
            &rank(&vector),
            query.lexical_weight,
            query.vector_weight,
            fuse_limit,
        );
        let mut by_id: HashMap<String, Node> = lexical
            .into_iter()
            .chain(vector)
            .map(|(n, _)| (n.id.clone(), n))
            .collect();
        let seeds: Vec<Ranked> = fused
            .into_iter()
            .filter_map(|f| {
                by_id.remove(&f.id).map(|node| Ranked {
                    node,
                    score: f.score,
                    lexical_rank: f.lexical_rank,
                    vector_rank: f.vector_rank,
                    community: None,
                })
            })
            .collect();
        Ok(Ranking {
            hits: finalize_ranked(seeds, &nodes, query.community, map.as_ref(), limit),
            space,
            degraded_reason,
        })
    }

    async fn resolve_probe(
        &self,
        probe: Probe<'_>,
        deadline: tokio::time::Instant,
    ) -> Result<(String, Vec<f64>, bool), ArmFailure> {
        match probe {
            Probe::Embedding { space, vector } => Ok((space.to_owned(), vector.to_vec(), true)),
            Probe::Text(text) => {
                let embeddings = self
                    .embeddings
                    .as_deref()
                    .ok_or_else(|| ArmFailure::Fault(no_driver()))?;
                let query = embed_query(embeddings, text, Some(deadline))
                    .await
                    .map_err(|reason| {
                        if tokio::time::Instant::now() >= deadline || reason == EXCEEDED {
                            ArmFailure::Fault(Fault::unavailable(EXCEEDED))
                        } else {
                            ArmFailure::Embed(reason)
                        }
                    })?;
                let space = embeddings
                    .space()
                    .map_err(|e| ArmFailure::Embed(e.to_string()))?;
                Ok((space.id, query, false))
            }
        }
    }

    async fn filter_nearest(
        &self,
        p: bfm_core::access::Permit<'_, bfm_core::access::Read>,
        visible: &[Node],
        space: &str,
        query: &[f64],
        space_required: bool,
        limit: usize,
    ) -> Result<Vec<(Node, f64)>, Fault> {
        if !space_required && self.vectors()?.space(space).await?.is_none() {
            return Ok(Vec::new());
        }
        let scored = self.nearest(p, space, query, overfetch(limit)).await?;
        let mut by_id: HashMap<&str, &Node> = visible.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut out = Vec::new();
        for hit in scored {
            if out.len() == limit {
                break;
            }
            if let Some(node) = by_id.remove(hit.id.as_str()) {
                out.push((node.clone(), hit.score));
            }
        }
        Ok(out)
    }
}

enum ArmFailure {
    Embed(String),
    Fault(Fault),
}

fn lexical_arm(
    nodes: &[Node],
    text: &str,
    limit: usize,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<(Node, f64)>, Fault> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut docs: Vec<(&str, Cow<'_, str>)> = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        if idx & 255 == 0 {
            check_deadline(deadline)?;
        }
        if let Some(body) = text_of(node) {
            docs.push((node.id.as_str(), body));
        }
    }
    let mut index = Bm25Index::new();
    index.replace(&docs);
    let by_id: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    Ok(index
        .search(text, i64::try_from(limit).unwrap_or(i64::MAX))
        .into_iter()
        .filter_map(|(id, score)| by_id.get(id.as_str()).map(|n| ((*n).clone(), score)))
        .collect())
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
                let ceil_ms =
                    u64::try_from(remaining.as_nanos().saturating_add(999_999) / 1_000_000)
                        .unwrap_or(u64::MAX)
                        .max(1);
                EmbedOpts {
                    // Let timeout_at(deadline, ...) win cleanly instead of a sub-ms HTTP race.
                    timeout_ms: Some(ceil_ms.saturating_add(1)),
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

fn screen_probe(probe: Probe<'_>, rules: &[NeverStoreRule]) -> Result<(), Fault> {
    match probe {
        Probe::Text(text) => ensure_screened(screen_content(text, rules)),
        Probe::Embedding { space, .. } => ensure_screened(screen_content(space, rules)),
    }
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
