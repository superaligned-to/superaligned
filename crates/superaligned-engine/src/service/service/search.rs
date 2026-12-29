use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::graph::types::Node;
use crate::core::search::bm25::Bm25Index;
use crate::core::search::nodes::{is_visible, next_visibility_change_ms, text_of};
use crate::core::search::port::{
    Credit, SearchBackend, SearchHit, SearchOk, SearchOutcome, SearchQuery,
};
use crate::core::source::{MapSource, MemorySource};
use crate::core::temporal::is_indexable;
use crate::store::port::{StorageLike, StoreError};

use super::read::check_deadline;
use super::task_context::{TASK_SLOT_EVERY, combine_query_with_task};
use super::{MemoryService, NodeView};
use crate::service::fault::Fault;

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchTaskContext<'a> {
    pub use_task_context: bool,
    pub session_key: Option<&'a str>,
    pub workspace: Option<&'a str>,
}

const INDEX_IDLE: Duration = Duration::from_secs(15 * 60);

type BuildOutcome = Result<Arc<CachedNodeBm25>, Fault>;

pub(crate) struct NodeBm25Cache {
    state: std::sync::Mutex<NodeBm25State>,
}

#[derive(Default)]
struct NodeBm25State {
    generation: u64,
    cached: Option<Arc<CachedNodeBm25>>,
    in_flight: Option<tokio::sync::watch::Receiver<Option<BuildOutcome>>>,
    used: Option<Instant>,
}

impl NodeBm25Cache {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(NodeBm25State::default()),
        })
    }

    pub(crate) fn invalidate(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        state.cached = None;
        state.in_flight = None;
    }

    pub(crate) fn forget_old(&self, now: Instant) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.in_flight.is_none()
            && state
                .used
                .is_some_and(|at| now.saturating_duration_since(at) >= INDEX_IDLE)
        {
            state.cached = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn is_held(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cached
            .is_some()
    }
}

struct InFlightGuard {
    cache: Arc<NodeBm25Cache>,
    generation: u64,
    armed: bool,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut state = self
                .cache
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.generation == self.generation {
                state.in_flight = None;
            }
        }
    }
}

pub(crate) struct CachedNodeBm25 {
    revision: i64,
    built_at_ms: f64,
    next_boundary_ms: Option<f64>,
    boundaries: HashMap<String, f64>,
    index: Arc<Bm25Index>,
    nodes: Arc<HashMap<String, Node>>,
}

impl CachedNodeBm25 {
    fn is_fresh(&self, revision: i64, at_ms: f64) -> bool {
        self.revision >= revision
            && at_ms >= self.built_at_ms
            && self.next_boundary_ms.is_none_or(|b| at_ms < b)
    }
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

fn interleave_task_hits(own: Ranking, task: Ranking, limit: usize) -> Ranking {
    let mut own = own.hits.into_iter();
    let mut task = task.hits.into_iter();
    let mut seen: HashSet<String> = HashSet::new();
    let mut hits: Vec<Ranked> = Vec::new();
    while hits.len() < limit {
        let task_turn = (hits.len() + 1).is_multiple_of(TASK_SLOT_EVERY);
        let mut unseen = |hit: &Ranked| seen.insert(hit.node.id.clone());
        let next = if task_turn {
            task.find(&mut unseen).or_else(|| own.find(&mut unseen))
        } else {
            own.find(&mut unseen).or_else(|| task.find(&mut unseen))
        };
        let Some(mut hit) = next else {
            break;
        };
        if let Some(last) = hits.last() {
            hit.score = hit.score.min(last.score);
        }
        hit.lexical_rank = Some(hits.len() + 1);
        hits.push(hit);
    }
    Ranking { hits }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn search_lexical_with_task_context(
        &self,
        p: crate::core::access::Permit<'_, crate::core::access::Read>,
        view: NodeView,
        text: &str,
        limit: usize,
        deadline: Option<tokio::time::Instant>,
        task_ctx: SearchTaskContext<'_>,
    ) -> Result<Ranking, Fault> {
        self.check_graph(p)?;
        let own = self.search_lexical(p, view, text, limit, deadline).await?;
        if !task_ctx.use_task_context {
            return Ok(own);
        }
        let now_ms = (self.clock.wall_ms)();
        let actor = p.actor().origin().principal;
        let Some(combined) = self
            .task_context
            .prompt_for(&actor, task_ctx.session_key, task_ctx.workspace, now_ms)
            .map(|task| combine_query_with_task(text, &task))
            .filter(|combined| combined != text)
        else {
            return Ok(own);
        };
        let task = self
            .search_lexical(p, view, &combined, limit, deadline)
            .await?;
        Ok(interleave_task_hits(own, task, limit))
    }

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
        loop {
            check_deadline(deadline)?;
            let at = (self.clock.wall_ms)();
            let (mut rx, is_owner) = {
                let mut state = self
                    .node_bm25
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.used = Some(Instant::now());
                if let Some(cached) = state.cached.as_ref()
                    && cached.is_fresh(revision, at)
                {
                    return Ok(Arc::clone(cached));
                }
                if let Some(existing) = state.in_flight.as_ref() {
                    (existing.clone(), false)
                } else {
                    let generation = state.generation;
                    let prev = state.cached.take();
                    let (tx, rx) = tokio::sync::watch::channel(None);
                    state.in_flight = Some(rx.clone());
                    let cache = Arc::clone(&self.node_bm25);
                    let storage = Arc::clone(&self.storage);
                    tokio::spawn(async move {
                        let mut guard = InFlightGuard {
                            cache: Arc::clone(&cache),
                            generation,
                            armed: true,
                        };
                        let (outcome, restore) =
                            build_or_patch_node_bm25(storage, prev, revision, at).await;
                        {
                            let mut state = cache
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if state.generation == generation {
                                match &outcome {
                                    Ok(built) => {
                                        if state
                                            .cached
                                            .as_ref()
                                            .is_none_or(|cur| cur.revision <= built.revision)
                                        {
                                            state.cached = Some(Arc::clone(built));
                                        }
                                    }
                                    Err(_) => {
                                        if state.cached.is_none()
                                            && let Some(prev) = restore
                                        {
                                            state.cached = Some(prev);
                                        }
                                    }
                                }
                                state.in_flight = None;
                            }
                        }
                        guard.armed = false;
                        let _ = tx.send(Some(outcome));
                    });
                    (rx, true)
                }
            };
            let built = wait_for_flight(&mut rx, deadline).await?;
            if is_owner {
                return Ok(built);
            }
            let now = (self.clock.wall_ms)();
            if built.is_fresh(revision, now) {
                return Ok(built);
            }
        }
    }
}

async fn wait_for_flight(
    rx: &mut tokio::sync::watch::Receiver<Option<BuildOutcome>>,
    deadline: Option<tokio::time::Instant>,
) -> BuildOutcome {
    let wait = async {
        loop {
            if let Some(res) = rx.borrow_and_update().clone() {
                return res;
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone().unwrap_or_else(|| {
                    Err(Fault::internal("node bm25 build terminated unexpectedly"))
                });
            }
        }
    };
    match deadline {
        Some(limit) => tokio::time::timeout_at(limit, wait)
            .await
            .map_err(|_| Fault::unavailable("query exceeded timeout_ms"))?,
        None => wait.await,
    }
}

async fn build_or_patch_node_bm25<S: StorageLike + 'static>(
    storage: Arc<S>,
    prev: Option<Arc<CachedNodeBm25>>,
    revision: i64,
    at: f64,
) -> (BuildOutcome, Option<Arc<CachedNodeBm25>>) {
    if let Some(cached) = prev
        && at >= cached.built_at_ms
        && cached.next_boundary_ms.is_none_or(|b| at < b)
        && revision >= cached.revision
    {
        match storage.node_changes(cached.revision, revision).await {
            Ok(Some(changed_ids)) => {
                return patch_node_bm25(&*storage, cached, &changed_ids, revision, at).await;
            }
            Ok(None) => drop(cached),
            Err(err) => return (Err(Fault::from(err)), Some(cached)),
        }
    }
    (rebuild_node_bm25(&*storage, revision, at).await, None)
}

async fn rebuild_node_bm25<S: StorageLike>(storage: &S, revision: i64, at: f64) -> BuildOutcome {
    let nodes = storage.nodes_at(None).await?;
    tokio::task::spawn_blocking(move || {
        let mut boundaries: HashMap<String, f64> = HashMap::new();
        let mut visible: HashMap<String, Node> = HashMap::with_capacity(nodes.len());
        for node in nodes {
            if let Some(change) = next_visibility_change_ms(&node, at) {
                boundaries.insert(node.id.clone(), change);
            }
            if is_visible(&node, at) {
                visible.insert(node.id.clone(), node);
            }
        }
        let next_boundary_ms = boundaries.values().copied().reduce(f64::min);
        let index = build_bm25(&visible);
        Arc::new(CachedNodeBm25 {
            revision,
            built_at_ms: at,
            next_boundary_ms,
            boundaries,
            index: Arc::new(index),
            nodes: Arc::new(visible),
        })
    })
    .await
    .map_err(|e| Fault::internal(e.to_string()))
}

async fn patch_node_bm25<S: StorageLike>(
    storage: &S,
    cached: Arc<CachedNodeBm25>,
    changed_ids: &[String],
    revision: i64,
    at: f64,
) -> (BuildOutcome, Option<Arc<CachedNodeBm25>>) {
    let mut unique_ids: Vec<String> = Vec::with_capacity(changed_ids.len());
    let mut seen: HashSet<&str> = HashSet::with_capacity(changed_ids.len());
    for id in changed_ids {
        if seen.insert(id.as_str()) {
            unique_ids.push(id.clone());
        }
    }
    if unique_ids.is_empty() {
        let updated = match Arc::try_unwrap(cached) {
            Ok(mut owned) => {
                owned.revision = revision;
                owned.built_at_ms = at;
                owned
            }
            Err(shared) => CachedNodeBm25 {
                revision,
                built_at_ms: at,
                next_boundary_ms: shared.next_boundary_ms,
                boundaries: shared.boundaries.clone(),
                index: Arc::clone(&shared.index),
                nodes: Arc::clone(&shared.nodes),
            },
        };
        return (Ok(Arc::new(updated)), None);
    }
    let fresh = match storage.nodes_by_ids(&unique_ids).await {
        Ok(nodes) => nodes,
        Err(err) => return (Err(Fault::from(err)), Some(cached)),
    };
    let patched = tokio::task::spawn_blocking(move || {
        let mut owned = match Arc::try_unwrap(cached) {
            Ok(owned) => owned,
            Err(shared) => CachedNodeBm25 {
                revision: shared.revision,
                built_at_ms: shared.built_at_ms,
                next_boundary_ms: shared.next_boundary_ms,
                boundaries: shared.boundaries.clone(),
                index: Arc::new((*shared.index).clone()),
                nodes: Arc::new((*shared.nodes).clone()),
            },
        };
        let index = Arc::make_mut(&mut owned.index);
        let nodes = Arc::make_mut(&mut owned.nodes);
        for id in &unique_ids {
            owned.boundaries.remove(id);
            if let Some(old) = nodes.remove(id)
                && let Some(old_text) = text_of(&old)
            {
                index.remove(id, &old_text);
            }
        }
        for node in fresh {
            if let Some(old) = nodes.remove(&node.id)
                && let Some(old_text) = text_of(&old)
            {
                index.remove(&node.id, &old_text);
            }
            owned.boundaries.remove(&node.id);
            if let Some(change) = next_visibility_change_ms(&node, at) {
                owned.boundaries.insert(node.id.clone(), change);
            }
            if is_visible(&node, at) {
                if let Some(body) = text_of(&node) {
                    index.add(&node.id, &body);
                }
                nodes.insert(node.id.clone(), node);
            }
        }
        if index.dead() > index.size() / 4 {
            *index = build_bm25(nodes);
        }
        owned.revision = revision;
        owned.built_at_ms = at;
        owned.next_boundary_ms = owned.boundaries.values().copied().reduce(f64::min);
        Arc::new(owned)
    })
    .await
    .map_err(|e| Fault::internal(e.to_string()));
    (patched, None)
}

fn build_bm25(nodes: &HashMap<String, Node>) -> Bm25Index {
    let docs: Vec<(&str, Cow<'_, str>)> = nodes
        .values()
        .filter_map(|node| text_of(node).map(|body| (node.id.as_str(), body)))
        .collect();
    let mut index = Bm25Index::new();
    index.replace(&docs);
    index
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
}

impl<'a> ArmedSearch<'a> {
    #[must_use]
    pub fn new(source: &'a MapSource) -> Self {
        Self {
            source,
            indexes: BTreeMap::new(),
        }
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

    fn search_where<'c>(
        &mut self,
        query: &SearchQuery,
        credit: Option<&dyn Fn(&str) -> Credit<'c>>,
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
        let lexical = index
            .search_scored_with_options(&query.text, query.limit, credit, query.raw_terms)
            .into_iter()
            .map(SearchHit::from)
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

    #[test]
    fn task_hits_take_every_fifth_place_and_pages_stay_stable() {
        let ranking = |prefix: &str, count: usize, top: f64| Ranking {
            hits: (0..count)
                .map(|i| Ranked {
                    node: text_node(&format!("{prefix}{i}"), "text", None, None),
                    score: top - i as f64,
                    lexical_rank: Some(i + 1),
                })
                .collect(),
        };
        let ids = |limit: usize| -> Vec<String> {
            let merged =
                interleave_task_hits(ranking("own", 20, 30.0), ranking("task", 20, 90.0), limit);
            assert!(merged.hits.windows(2).all(|w| w[0].score >= w[1].score));
            merged.hits.into_iter().map(|h| h.node.id).collect()
        };
        assert_eq!(
            ids(11),
            [
                "own0", "own1", "own2", "own3", "task0", "own4", "own5", "own6", "own7", "task1",
                "own8"
            ]
        );
        assert_eq!(ids(11)[..6], ids(6));
        let empty = interleave_task_hits(Ranking::default(), ranking("task", 2, 9.0), 5);
        assert_eq!(empty.hits.len(), 2);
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

    struct TrackedState {
        revision: i64,
        nodes: BTreeMap<String, Node>,
        changes: Vec<(i64, Vec<String>)>,
    }

    struct TrackedNodeStorage {
        state: std::sync::Mutex<TrackedState>,
        live_nodes_at_calls: std::sync::atomic::AtomicUsize,
        nodes_by_ids_calls: std::sync::atomic::AtomicUsize,
        gate: Option<(Arc<tokio::sync::Notify>, tokio::sync::watch::Sender<bool>)>,
    }

    impl TrackedNodeStorage {
        fn new(revision: i64, nodes: Vec<Node>) -> Self {
            let map = nodes.into_iter().map(|n| (n.id.clone(), n)).collect();
            Self {
                state: std::sync::Mutex::new(TrackedState {
                    revision,
                    nodes: map,
                    changes: Vec::new(),
                }),
                live_nodes_at_calls: std::sync::atomic::AtomicUsize::new(0),
                nodes_by_ids_calls: std::sync::atomic::AtomicUsize::new(0),
                gate: None,
            }
        }

        fn gated(
            revision: i64,
            nodes: Vec<Node>,
        ) -> (
            Arc<Self>,
            Arc<tokio::sync::Notify>,
            tokio::sync::watch::Sender<bool>,
        ) {
            let entered = Arc::new(tokio::sync::Notify::new());
            let (tx, _rx) = tokio::sync::watch::channel(false);
            let mut s = Self::new(revision, nodes);
            s.gate = Some((Arc::clone(&entered), tx.clone()));
            (Arc::new(s), entered, tx)
        }

        fn revision(&self) -> i64 {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .revision
        }

        fn put_node(&self, node: Node) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.revision += 1;
            let rev = guard.revision;
            let id = node.id.clone();
            guard.nodes.insert(id.clone(), node);
            guard.changes.push((rev, vec![id]));
        }

        fn remove_node(&self, id: &str) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.revision += 1;
            let rev = guard.revision;
            guard.nodes.remove(id);
            guard.changes.push((rev, vec![id.to_owned()]));
        }

        fn bump_empty_revision(&self) {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.revision += 1;
            let rev = guard.revision;
            guard.changes.push((rev, Vec::new()));
        }

        fn live_nodes_at_calls(&self) -> usize {
            self.live_nodes_at_calls
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn nodes_by_ids_calls(&self) -> usize {
            self.nodes_by_ids_calls
                .load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl StorageLike for TrackedNodeStorage {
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
            Ok(Some(self.revision()))
        }

        async fn nodes_at(&self, rev: Option<i64>) -> Result<Vec<Node>, StoreError> {
            if rev.is_none() {
                self.live_nodes_at_calls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if let Some((entered, tx)) = &self.gate {
                    entered.notify_waiters();
                    let mut rx = tx.subscribe();
                    let _ = rx.wait_for(|open| *open).await;
                }
            }
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(guard.nodes.values().cloned().collect())
        }

        async fn node_changes(
            &self,
            from_rev: i64,
            to_rev: i64,
        ) -> Result<Option<Vec<String>>, StoreError> {
            if from_rev < 0 || to_rev < from_rev {
                return Ok(None);
            }
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut ids: Vec<String> = Vec::new();
            for (rev, changed) in &guard.changes {
                if *rev > from_rev && *rev <= to_rev {
                    ids.extend(changed.iter().cloned());
                }
            }
            ids.sort();
            ids.dedup();
            Ok(Some(ids))
        }

        async fn nodes_by_ids(&self, ids: &[String]) -> Result<Vec<Node>, StoreError> {
            self.nodes_by_ids_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Ok(ids
                .iter()
                .filter_map(|id| guard.nodes.get(id).cloned())
                .collect())
        }
    }

    fn ranking_pairs(r: &Ranking) -> Vec<(String, f64)> {
        r.hits
            .iter()
            .map(|h| (h.node.id.clone(), h.score))
            .collect()
    }

    #[tokio::test]
    async fn live_lexical_search_patches_incrementally_and_matches_full_rebuild() {
        use crate::core::access::{Access, GraphName, Read};
        use crate::core::compat::Env;
        use crate::service::config::parse_config;
        use crate::service::service::{Clock, ServiceDeps};

        let storage = Arc::new(TrackedNodeStorage::new(
            1,
            vec![
                text_node("n1", "amber renderer deploys to fly", None, None),
                text_node("n2", "amber router balances traffic", None, None),
                text_node(
                    "n3",
                    "amber canary rolls out next week",
                    Some("2026-06-10T00:00:00.000Z"),
                    None,
                ),
                text_node(
                    "n4",
                    "amber legacy proxy expires soon",
                    None,
                    Some("2026-06-08T00:00:00.000Z"),
                ),
                text_node("n5", "cobalt ledger runs migrations", None, None),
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

        let assert_matches_rebuild = |query: &str| {
            let svc = &svc;
            let storage = &storage;
            let access = &access;
            let graph = &graph;
            let q = query.to_owned();
            async move {
                let live = svc
                    .search_lexical(
                        access.permit(graph).unwrap_or_else(|e| panic!("{e}")),
                        NodeView::default(),
                        &q,
                        20,
                        None,
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                let fresh = svc
                    .search_lexical(
                        access.permit(graph).unwrap_or_else(|e| panic!("{e}")),
                        NodeView {
                            revision: Some(storage.revision()),
                            as_of_ms: None,
                        },
                        &q,
                        20,
                        None,
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                assert_eq!(ranking_pairs(&live), ranking_pairs(&fresh), "query={q}");
                live
            }
        };

        let initial = assert_matches_rebuild("amber").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert_eq!(storage.nodes_by_ids_calls(), 0);
        assert_eq!(initial.hits.len(), 3);

        storage.put_node(text_node(
            "n6",
            "amber scheduler retries failed jobs",
            None,
            None,
        ));
        let after_write = assert_matches_rebuild("amber").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert_eq!(storage.nodes_by_ids_calls(), 1);
        assert!(after_write.hits.iter().any(|h| h.node.id == "n6"));

        storage.bump_empty_revision();
        assert_matches_rebuild("amber").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert_eq!(storage.nodes_by_ids_calls(), 1);

        storage.put_node(text_node(
            "n1",
            "amber renderer switched to kubernetes",
            None,
            None,
        ));
        let after_update = assert_matches_rebuild("kubernetes").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert_eq!(
            after_update
                .hits
                .iter()
                .map(|h| h.node.id.as_str())
                .collect::<Vec<_>>(),
            ["n1"]
        );
        assert!(assert_matches_rebuild("fly").await.hits.is_empty());

        let mut retracted = text_node(
            "n2",
            "amber router balances traffic",
            None,
            Some("2026-05-01T00:00:00.000Z"),
        );
        retracted
            .properties
            .insert("status".to_owned(), serde_json::json!("superseded"));
        storage.put_node(retracted);
        let after_retract = assert_matches_rebuild("amber router").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert!(!after_retract.hits.iter().any(|h| h.node.id == "n2"));

        storage.remove_node("n6");
        let after_delete = assert_matches_rebuild("scheduler").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert!(after_delete.hits.is_empty());

        storage.put_node(text_node(
            "n7",
            "amber early release window opens",
            Some("2026-06-04T00:00:00.000Z"),
            None,
        ));
        let before_n7 = assert_matches_rebuild("release window").await;
        assert_eq!(storage.live_nodes_at_calls(), 1);
        assert!(before_n7.hits.is_empty());

        let day5 = crate::core::temporal::parse_instant("2026-06-05T00:00:00.000Z")
            .unwrap_or_else(|| panic!("valid instant")) as u64;
        now_ms.store(day5, std::sync::atomic::Ordering::SeqCst);
        let after_n7_boundary = assert_matches_rebuild("release window").await;
        assert_eq!(storage.live_nodes_at_calls(), 2);
        assert_eq!(
            after_n7_boundary
                .hits
                .iter()
                .map(|h| h.node.id.as_str())
                .collect::<Vec<_>>(),
            ["n7"]
        );

        let day9 = crate::core::temporal::parse_instant("2026-06-09T00:00:00.000Z")
            .unwrap_or_else(|| panic!("valid instant")) as u64;
        now_ms.store(day9, std::sync::atomic::Ordering::SeqCst);
        let after_n4_expiry = assert_matches_rebuild("legacy proxy").await;
        assert_eq!(storage.live_nodes_at_calls(), 3);
        assert!(after_n4_expiry.hits.is_empty());

        for step in 0..6 {
            storage.put_node(text_node(
                "n1",
                &format!("amber renderer revision {step}"),
                None,
                None,
            ));
            let _ = svc
                .search_lexical(permit(), NodeView::default(), "amber", 20, None)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(storage.live_nodes_at_calls(), 3);
        assert_matches_rebuild("amber").await;
        let dead = svc
            .node_bm25
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cached
            .as_ref()
            .map_or(usize::MAX, |c| c.index.dead());
        let size = svc
            .node_bm25
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cached
            .as_ref()
            .map_or(0, |c| c.index.size());
        assert!(dead <= size / 4, "dead={dead} size={size}");
    }

    #[tokio::test]
    async fn caller_timeout_keeps_single_flight_build_warming_the_cache() {
        use std::time::Duration;

        use crate::core::access::{Access, GraphName, Read};
        use crate::core::compat::Env;
        use crate::service::config::parse_config;
        use crate::service::fault::ServiceCode;
        use crate::service::service::{Clock, ServiceDeps};

        let (storage, entered, release) = TrackedNodeStorage::gated(
            1,
            vec![
                text_node("n1", "amber guidelines guardrails", None, None),
                text_node("n2", "cobalt storage pool", None, None),
            ],
        );
        let cfg =
            parse_config(&serde_json::json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        let svc = Arc::new(MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}")));
        let access = Arc::new(Access::full("test"));
        let graph = GraphName::parse("default").unwrap_or_else(|| panic!("graph"));
        let permit = || -> crate::core::access::Permit<'_, Read> {
            access.permit(&graph).unwrap_or_else(|e| panic!("{e}"))
        };

        let svc_waiter = Arc::clone(&svc);
        let access_waiter = Arc::clone(&access);
        let graph_waiter = graph.clone();

        let short_deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        let timed_out_task = tokio::spawn({
            let svc = Arc::clone(&svc);
            let access = Arc::clone(&access);
            let graph = graph.clone();
            async move {
                svc.search_lexical(
                    access.permit(&graph).unwrap_or_else(|e| panic!("{e}")),
                    NodeView::default(),
                    "guidelines",
                    10,
                    Some(short_deadline),
                )
                .await
            }
        });

        entered.notified().await;

        let shared_caller = tokio::spawn(async move {
            svc_waiter
                .search_lexical(
                    access_waiter
                        .permit(&graph_waiter)
                        .unwrap_or_else(|e| panic!("{e}")),
                    NodeView::default(),
                    "guidelines",
                    10,
                    None,
                )
                .await
        });

        let timed_out = timed_out_task
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .err()
            .unwrap_or_else(|| panic!("expected caller timeout"));
        assert!(
            matches!(timed_out, Fault::Service(ref err) if err.code == ServiceCode::Unavailable),
            "expected Unavailable timeout, got {timed_out:?}"
        );

        release.send_replace(true);

        let shared = shared_caller
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            shared
                .hits
                .iter()
                .map(|h| h.node.id.as_str())
                .collect::<Vec<_>>(),
            ["n1"]
        );
        assert_eq!(storage.live_nodes_at_calls(), 1);

        let cached_hit = svc
            .search_lexical(permit(), NodeView::default(), "guidelines", 10, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cached_hit
                .hits
                .iter()
                .map(|h| h.node.id.as_str())
                .collect::<Vec<_>>(),
            ["n1"]
        );
        assert_eq!(storage.live_nodes_at_calls(), 1);

        svc.node_bm25.invalidate();
        release.send_replace(false);
        let short_deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        let timed_out_solo = svc
            .search_lexical(
                permit(),
                NodeView::default(),
                "guidelines",
                10,
                Some(short_deadline),
            )
            .await
            .err()
            .unwrap_or_else(|| panic!("expected solo caller timeout"));
        assert!(
            matches!(timed_out_solo, Fault::Service(ref err) if err.code == ServiceCode::Unavailable),
            "expected Unavailable timeout, got {timed_out_solo:?}"
        );

        release.send_replace(true);
        let warmed = svc
            .search_lexical(permit(), NodeView::default(), "guidelines", 10, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            warmed
                .hits
                .iter()
                .map(|h| h.node.id.as_str())
                .collect::<Vec<_>>(),
            ["n1"]
        );
        assert_eq!(storage.live_nodes_at_calls(), 2);
    }
}
