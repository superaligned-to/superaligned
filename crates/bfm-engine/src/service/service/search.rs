use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use crate::core::graph::types::Node;
use crate::core::search::bm25::{Bm25Index, ScoredHit};
use crate::core::search::nodes::{is_visible, next_visibility_change_ms, text_of};
use crate::core::search::port::{SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery};
use crate::core::source::{MapSource, MemorySource};
use crate::core::temporal::is_indexable;
use crate::store::port::{StorageLike, StoreError};

use super::read::check_deadline;
use super::{MemoryService, NodeView};
use crate::service::fault::Fault;

pub(crate) struct CachedNodeBm25 {
    revision: i64,
    built_at_ms: f64,
    next_boundary_ms: Option<f64>,
    index: Bm25Index,
    nodes: HashMap<String, Node>,
}

#[derive(Clone, Debug)]
pub struct Ranked {
    pub node: Node,
    pub score: f64,
    pub lexical_rank: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Ranking {
    pub hits: Vec<Ranked>,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn search_lexical(
        &self,
        p: crate::core::access::Permit<'_, crate::core::access::Read>,
        view: NodeView,
        text: &str,
        limit: usize,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Ranking, Fault> {
        self.check_graph(p)?;
        check_deadline(deadline)?;
        if limit == 0 {
            return Ok(Ranking::default());
        }
        if view.revision.is_none()
            && view.as_of_ms.is_none()
            && let Some(revision) = self.storage.graph_revision().await?
        {
            let cached = self.live_node_bm25(revision, deadline).await?;
            check_deadline(deadline)?;
            let hits = rank_from_index(&cached.index, &cached.nodes, text, limit);
            return Ok(Ranking { hits });
        }
        let nodes = self.visible_nodes(view, deadline).await?;
        let hits: Vec<Ranked> = lexical_arm(&nodes, text, limit, deadline)?
            .into_iter()
            .enumerate()
            .map(|(i, (node, score))| Ranked {
                node,
                score,
                lexical_rank: Some(i + 1),
            })
            .collect();
        Ok(Ranking { hits })
    }

    async fn live_node_bm25(
        &self,
        revision: i64,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Arc<CachedNodeBm25>, Fault> {
        let at = (self.clock.wall_ms)();
        {
            let guard = self
                .node_bm25
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(cached) = guard.as_ref()
                && cached.revision == revision
                && at >= cached.built_at_ms
                && cached.next_boundary_ms.is_none_or(|b| at < b)
            {
                return Ok(Arc::clone(cached));
            }
        }
        let nodes = self.storage.nodes_at(None).await?;
        let mut next_boundary_ms: Option<f64> = None;
        let mut visible = Vec::with_capacity(nodes.len());
        for (idx, node) in nodes.into_iter().enumerate() {
            if idx & 255 == 0 {
                check_deadline(deadline)?;
            }
            if let Some(change) = next_visibility_change_ms(&node, at) {
                next_boundary_ms = Some(match next_boundary_ms {
                    Some(cur) => cur.min(change),
                    None => change,
                });
            }
            if is_visible(&node, at) {
                visible.push(node);
            }
        }
        let mut docs: Vec<(&str, Cow<'_, str>)> = Vec::new();
        for (idx, node) in visible.iter().enumerate() {
            if idx & 255 == 0 {
                check_deadline(deadline)?;
            }
            if let Some(body) = text_of(node) {
                docs.push((node.id.as_str(), body));
            }
        }
        let mut index = Bm25Index::new();
        index.replace(&docs);
        let by_id: HashMap<String, Node> = visible.into_iter().map(|n| (n.id.clone(), n)).collect();
        let built = Arc::new(CachedNodeBm25 {
            revision,
            built_at_ms: at,
            next_boundary_ms,
            index,
            nodes: by_id,
        });
        let mut guard = self
            .node_bm25
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_none_or(|cur| cur.revision <= revision) {
            *guard = Some(Arc::clone(&built));
        }
        Ok(built)
    }
}

fn rank_from_index(
    index: &Bm25Index,
    by_id: &HashMap<String, Node>,
    text: &str,
    limit: usize,
) -> Vec<Ranked> {
    index
        .search(text, i64::try_from(limit).unwrap_or(i64::MAX))
        .into_iter()
        .filter_map(|(id, score)| by_id.get(&id).map(|node| (node.clone(), score)))
        .enumerate()
        .map(|(i, (node, score))| Ranked {
            node,
            score,
            lexical_rank: Some(i + 1),
        })
        .collect()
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

pub async fn snapshot<S: StorageLike>(storage: &S, ns: &str) -> Result<MapSource, StoreError> {
    let mut src = MapSource::new();
    for file in storage.read_all_memories(Some(ns)).await? {
        src.push(file);
    }
    Ok(src)
}

#[must_use]
pub(super) fn bm25_of(source: &MapSource, ns: &str) -> Bm25Index {
    let part = source.memories(ns);
    let docs: Vec<(&str, &str)> = part
        .iter()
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
    lexical: Option<Lexical>,
}

struct Lexical {
    key: String,
    text: String,
    limit: i64,
    hits: Vec<ScoredHit>,
}

impl<'a> ArmedSearch<'a> {
    #[must_use]
    pub fn new(source: &'a MapSource) -> Self {
        Self {
            source,
            indexes: BTreeMap::new(),
            lexical: None,
        }
    }

    #[must_use]
    pub fn with_lexical(mut self, key: &str, text: &str, limit: i64, hits: Vec<ScoredHit>) -> Self {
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

    fn rebuild(&mut self, ns: &str) -> usize {
        let index = bm25_of(self.source, ns);
        let size = index.size();
        self.indexes.insert(ns.to_owned(), Arc::new(index));
        size
    }
}

impl SearchBackend for ArmedSearch<'_> {
    fn search(&mut self, query: &SearchQuery) -> SearchOutcome {
        self.search_where(query, None)
    }

    fn search_where(
        &mut self,
        query: &SearchQuery,
        allow: Option<&dyn Fn(&str) -> bool>,
    ) -> SearchOutcome {
        if query.namespace.trim().is_empty() {
            return SearchOutcome::Err {
                error: "a namespace is required".to_owned(),
            };
        }
        if query.limit <= 0 {
            return SearchOutcome::Ok(SearchOk {
                lexical: Vec::new(),
            });
        }
        let key = query.namespace.clone();
        if !self.indexes.contains_key(&key) {
            self.rebuild(&key);
        }
        let Some(index) = self.indexes.get(&key) else {
            return SearchOutcome::Err {
                error: "lexical search failed: index missing after a rebuild".to_owned(),
            };
        };
        if allow.is_none()
            && let Some(l) = self.lexical.take()
            && l.key == key
            && l.text == query.text
            && l.limit == query.limit
        {
            let lexical = l
                .hits
                .into_iter()
                .map(|hit| SearchHit::with_relevance(hit.id, hit.score, hit.relevance))
                .collect();
            return SearchOutcome::Ok(SearchOk { lexical });
        }
        let lexical = index
            .search_scored_with_options(&query.text, query.limit, allow, query.raw_terms)
            .into_iter()
            .map(|hit| SearchHit::with_relevance(hit.id, hit.score, hit.relevance))
            .collect();
        SearchOutcome::Ok(SearchOk { lexical })
    }

    fn reindex(&mut self, namespace: &str) -> usize {
        self.rebuild(namespace)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn armed(source: &MapSource) -> (ArmedSearch<'_>, String) {
        let key = "ns".to_owned();
        let mut index = Bm25Index::new();
        index.replace(&[("m1", "amber renderer deploys to fly")]);
        (
            ArmedSearch::new(source).primed(key.clone(), Arc::new(index)),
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

    fn precomputed(id: &str, score: f64) -> ScoredHit {
        ScoredHit {
            id: id.to_owned(),
            score,
            bm25: score,
            coverage: 1.0,
            relevance: 1.0,
        }
    }

    #[test]
    fn precomputed_lexical_hits_answer_the_matching_query() {
        let source = MapSource::new();
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 5, vec![precomputed("pre", 1.0)]);
        assert_eq!(lexical_ids(&mut search, "amber", 5), ["pre"]);
    }

    #[test]
    fn a_different_query_searches_the_index_instead() {
        let source = MapSource::new();
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 5, vec![precomputed("pre", 1.0)]);
        assert_eq!(lexical_ids(&mut search, "renderer", 5), ["m1"]);
        let (search, key) = armed(&source);
        let mut search = search.with_lexical(&key, "amber", 3, vec![precomputed("pre", 1.0)]);
        assert_eq!(lexical_ids(&mut search, "amber", 5), ["m1"]);
    }

    struct MockNodeStorage {
        state: std::sync::Mutex<(i64, Vec<Node>)>,
        nodes_at_calls: std::sync::atomic::AtomicUsize,
    }

    impl MockNodeStorage {
        fn new(revision: i64, nodes: Vec<Node>) -> Self {
            Self {
                state: std::sync::Mutex::new((revision, nodes)),
                nodes_at_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn push_node(&self, node: Node) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.0 += 1;
            guard.1.push(node);
        }

        fn calls(&self) -> usize {
            self.nodes_at_calls
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl StorageLike for MockNodeStorage {
        async fn ensure_directories(&self) -> Result<(), StoreError> {
            Ok(())
        }

        async fn aliases(
            &self,
            _namespace: &str,
        ) -> Result<Vec<crate::core::entity_alias::AliasEntry>, StoreError> {
            Ok(Vec::new())
        }

        async fn idem_get(&self, _fp: &str) -> Result<Option<String>, StoreError> {
            Ok(None)
        }

        async fn idem_put(&self, _fp: &str, _body: &str) -> Result<(), StoreError> {
            Ok(())
        }

        fn with_lock<'a, T: Send + 'a>(
            &'a self,
            _key: &'a str,
            work: crate::store::port::LockedWork<'a, T>,
        ) -> crate::store::port::LockedWork<'a, T> {
            work
        }

        async fn write_memory(
            &self,
            _write: crate::core::types::MemoryWrite,
        ) -> Result<std::path::PathBuf, StoreError> {
            Ok(std::path::PathBuf::new())
        }

        async fn get_memory_by_id(
            &self,
            _id: &str,
            _namespace: Option<&str>,
        ) -> Result<Option<crate::core::types::MemoryFile>, StoreError> {
            Ok(None)
        }

        async fn read_all_memories(
            &self,
            _namespace: Option<&str>,
        ) -> Result<Vec<crate::core::types::MemoryFile>, StoreError> {
            Ok(Vec::new())
        }

        async fn update_memory(
            &self,
            _id: &str,
            _patch: &crate::store::port::MemoryPatch,
            _clear: &[&str],
        ) -> Result<Option<crate::core::types::MemoryFile>, StoreError> {
            Ok(None)
        }

        async fn record_access(&self, _id: &str, _at_iso: &str) -> Result<(), StoreError> {
            Ok(())
        }

        async fn record_recurrence(&self, _id: &str, _at_iso: &str) -> Result<(), StoreError> {
            Ok(())
        }

        async fn graph_revision(&self) -> Result<Option<i64>, StoreError> {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(Some(guard.0))
        }

        async fn nodes_at(&self, _rev: Option<i64>) -> Result<Vec<Node>, StoreError> {
            self.nodes_at_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(guard.1.clone())
        }
    }

    fn text_node(
        id: &str,
        content: &str,
        valid_at: Option<&str>,
        invalid_at: Option<&str>,
    ) -> Node {
        Node {
            id: id.to_owned(),
            kind: "fact".to_owned(),
            content: Some(content.to_owned()),
            valid_at: valid_at.map(str::to_owned),
            invalid_at: invalid_at.map(str::to_owned),
            ..Node::default()
        }
    }

    #[tokio::test]
    async fn live_lexical_search_caches_by_revision_and_invalidates_on_change() {
        use crate::core::access::{Access, GraphName, Read};
        use crate::core::compat::Env;
        use crate::service::config::parse_config;
        use crate::service::service::{Clock, ServiceDeps};

        let storage = Arc::new(MockNodeStorage::new(
            1,
            vec![
                text_node("n1", "amber renderer deploys to fly", None, None),
                text_node(
                    "n2",
                    "amber canary rolls out tomorrow",
                    Some("2026-06-05T00:00:00.000Z"),
                    None,
                ),
            ],
        ));
        let now_ms = Arc::new(std::sync::atomic::AtomicU64::new(
            crate::core::temporal::parse_instant("2026-06-01T00:00:00.000Z")
                .unwrap_or_else(|| panic!("valid instant")) as u64,
        ));
        let clock_ms = Arc::clone(&now_ms);
        let cfg =
            parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
        deps.clock = Clock {
            now: Arc::new(|| "2026-06-01T00:00:00.000Z".to_owned()),
            wall_ms: Arc::new(move || clock_ms.load(std::sync::atomic::Ordering::SeqCst) as f64),
            mono_ms: Arc::new(|| 0.0),
        };
        let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full("test");
        let graph = GraphName::parse("default").unwrap_or_else(|| panic!("graph"));
        let permit = || -> crate::core::access::Permit<'_, Read> {
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))
        };

        let first = svc
            .search_lexical(permit(), NodeView::default(), "amber", 10, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(storage.calls(), 1);
        let first_ids: Vec<&str> = first.hits.iter().map(|h| h.node.id.as_str()).collect();
        assert_eq!(first_ids, ["n1"]);

        let second = svc
            .search_lexical(permit(), NodeView::default(), "amber", 10, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(storage.calls(), 1);
        let second_ids: Vec<&str> = second.hits.iter().map(|h| h.node.id.as_str()).collect();
        assert_eq!(second_ids, first_ids);

        let fresh = svc
            .search_lexical(
                permit(),
                NodeView {
                    revision: Some(1),
                    as_of_ms: None,
                },
                "amber",
                10,
                None,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(storage.calls(), 2);
        let fresh_pairs: Vec<(&str, f64)> = fresh
            .hits
            .iter()
            .map(|h| (h.node.id.as_str(), h.score))
            .collect();
        let cached_pairs: Vec<(&str, f64)> = second
            .hits
            .iter()
            .map(|h| (h.node.id.as_str(), h.score))
            .collect();
        assert_eq!(cached_pairs, fresh_pairs);

        storage.push_node(text_node(
            "n3",
            "amber scheduler handles retries",
            None,
            None,
        ));
        let after_write = svc
            .search_lexical(permit(), NodeView::default(), "amber", 10, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(storage.calls(), 3);
        let mut after_ids: Vec<&str> = after_write
            .hits
            .iter()
            .map(|h| h.node.id.as_str())
            .collect();
        after_ids.sort_unstable();
        assert_eq!(after_ids, ["n1", "n3"]);

        let later = crate::core::temporal::parse_instant("2026-06-06T00:00:00.000Z")
            .unwrap_or_else(|| panic!("valid instant")) as u64;
        now_ms.store(later, std::sync::atomic::Ordering::SeqCst);
        let after_boundary = svc
            .search_lexical(permit(), NodeView::default(), "amber", 10, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(storage.calls(), 4);
        let mut boundary_ids: Vec<&str> = after_boundary
            .hits
            .iter()
            .map(|h| h.node.id.as_str())
            .collect();
        boundary_ids.sort_unstable();
        assert_eq!(boundary_ids, ["n1", "n2", "n3"]);
    }
}
