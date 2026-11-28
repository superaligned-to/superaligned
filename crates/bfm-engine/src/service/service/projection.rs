//! The read projection kept warm per graph: entity index, aliases and graph facts.
//!
//! Each graph holds its projections behind its own lock and refresh flag, so a
//! build in one graph never waits on another, and every graph of a process
//! draws on one memory [`Budget`]. A projection holds the current revision
//! only: a valid-time `asOf` filters the facts it holds, and a read as of an
//! earlier revision is answered from SQL, never from a projection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, Weak};

use crate::core::entity_alias::AliasTable;
use crate::core::entity_index::EntityIndex;
use crate::core::graph::build::{GraphFacts, graph_facts};
use crate::core::graph::live::LiveGraph;
use crate::core::graph::store::{live_facts, source_facts};
use crate::core::graph::traverse::GraphView;
use crate::core::namespaces::{namespace_set, namespace_set_key};
use crate::core::search::bm25::Bm25Index;
use crate::core::source::{MapSource, MemorySource};
use crate::core::types::MemoryFile;
use crate::core::vocab::Vocabulary;
use crate::store::port::StorageLike;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::service::entity_alias::read_alias_table_for_namespaces;
use crate::service::fault::Fault;

use crate::core::temporal::is_indexable;

use super::vectors::{bm25_of, snapshot};

const HELD_MAX: usize = 8;
const RECORD_BYTES: usize = 2048;
const CONTENT_FACTOR: usize = 3;
const NODE_BYTES: usize = 256;
const EDGE_BYTES: usize = 384;

pub struct Projection {
    pub rev: Option<String>,
    pub key: String,
    pub read: Vec<String>,
    pub snap: MapSource,
    pub versions: Option<HashMap<String, String>>,
    pub aliases: AliasTable,
    pub bm25: Arc<Bm25Index>,
    pub facts: Vec<GraphFacts>,
    pub live: LiveGraph,
    /// The memory this projection counts for against the [`Budget`]: an
    /// estimate from its record, content, node and edge counts.
    pub bytes: u64,
    entities: OnceLock<EntityIndex>,
}

impl Projection {
    #[must_use]
    pub fn graph(&self) -> &GraphView {
        self.live.view()
    }

    #[must_use]
    pub fn entity_index(&self) -> &EntityIndex {
        self.entities.get_or_init(|| {
            let resolve = |reference: &str| self.aliases.resolve(reference);
            let parts: Vec<_> = self.read.iter().map(|ns| self.snap.memories(ns)).collect();
            EntityIndex::build(parts.iter().flat_map(|part| part.iter()), &resolve)
        })
    }
}

#[derive(Default)]
struct Held {
    tick: u64,
    sets: HashMap<String, (u64, Arc<Projection>)>,
}

/// The projection memory every graph of one process shares. When the graphs
/// together hold more than `max` bytes, the least recently used graphs lose
/// their projections until the rest fit; the graph being read and a graph in
/// the middle of a build keep theirs.
pub struct Budget {
    max: u64,
    tick: AtomicU64,
    graphs: std::sync::Mutex<Vec<Weak<Projections>>>,
}

impl Budget {
    #[must_use]
    pub fn megabytes(max: u32) -> Self {
        Self::new(u64::from(max) * 1024 * 1024)
    }

    fn new(max: u64) -> Self {
        Self {
            max,
            tick: AtomicU64::new(0),
            graphs: std::sync::Mutex::default(),
        }
    }

    fn join(&self, graph: &Arc<Projections>) {
        let mut graphs = self.graphs.lock().unwrap_or_else(PoisonError::into_inner);
        graphs.retain(|g| g.strong_count() > 0);
        graphs.push(Arc::downgrade(graph));
    }

    fn trim(&self, cur: &Projections) {
        let graphs: Vec<Arc<Projections>> = self
            .graphs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let mut total: u64 = graphs.iter().map(|g| g.bytes.load(Ordering::Acquire)).sum();
        if total <= self.max {
            return;
        }
        let mut rest: Vec<&Arc<Projections>> = graphs
            .iter()
            .filter(|g| !std::ptr::eq(Arc::as_ptr(g), cur))
            .collect();
        rest.sort_by_key(|g| g.used.load(Ordering::Acquire));
        for g in rest {
            let Ok(mut held) = g.held.try_lock() else {
                continue;
            };
            held.sets.clear();
            total = total.saturating_sub(g.bytes.swap(0, Ordering::AcqRel));
            if total <= self.max {
                return;
            }
        }
    }
}

/// One graph's projections: its own lock, its own refresh flag, and its share
/// of the [`Budget`].
pub struct Projections {
    graph: String,
    held: Mutex<Held>,
    busy: AtomicBool,
    bytes: AtomicU64,
    used: AtomicU64,
    budget: Arc<Budget>,
    vocab: Arc<Vocabulary>,
}

impl Projections {
    #[must_use]
    pub fn new(graph: &str, vocab: Arc<Vocabulary>, budget: Arc<Budget>) -> Arc<Self> {
        let own = Arc::new(Self {
            graph: graph.to_owned(),
            held: Mutex::default(),
            busy: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            used: AtomicU64::new(0),
            budget,
            vocab,
        });
        own.budget.join(&own);
        own
    }

    pub async fn get<S: StorageLike>(
        &self,
        storage: &S,
        data_dir: &Path,
        read: &[String],
    ) -> Result<Arc<Projection>, Fault> {
        let used = self.budget.tick.fetch_add(1, Ordering::AcqRel);
        self.used.store(used, Ordering::Release);
        self.fetch(storage, data_dir, read).await
    }

    async fn fetch<S: StorageLike>(
        &self,
        storage: &S,
        data_dir: &Path,
        read: &[String],
    ) -> Result<Arc<Projection>, Fault> {
        let p = {
            let mut held = self.held.lock().await;
            let p = self.load(&mut held, storage, data_dir, read).await;
            let bytes = held.sets.values().map(|(_, p)| p.bytes).sum();
            self.bytes.store(bytes, Ordering::Release);
            p
        }?;
        self.budget.trim(self);
        Ok(p)
    }

    async fn load<S: StorageLike>(
        &self,
        held: &mut Held,
        storage: &S,
        data_dir: &Path,
        read: &[String],
    ) -> Result<Arc<Projection>, Fault> {
        let set = namespace_set(read);
        let key = namespace_set_key(&set);
        held.tick += 1;
        let tick = held.tick;
        let rev = storage.memory_revision().await?;
        let aliases = read_alias_table_for_namespaces(data_dir, read).await?;
        if let Some((used, p)) = held.sets.get_mut(&key)
            && rev.is_some()
            && p.rev == rev
            && p.aliases == aliases
        {
            *used = tick;
            return Ok(p.clone());
        }
        let prev = held.sets.remove(&key).map(|(_, p)| p);
        let changes = prev.as_ref().and_then(|p| {
            let (from, to) = (p.rev.as_deref()?, rev.as_deref()?);
            (p.aliases == aliases)
                .then(|| storage.memory_changes(from, to))
                .flatten()
        });
        let built = std::time::Instant::now();
        let kind = if matches!((&prev, &changes), (Some(_), Some(_))) {
            "delta"
        } else {
            "full"
        };
        let mut p = match (prev, changes) {
            (Some(prev), Some(ids)) => {
                let mut p = patched(storage, read, prev, &ids, self.vocab.clone()).await?;
                p.rev = rev;
                p
            }
            (prev, _) => {
                let (snap, versions, facts) = refreshed(storage, read, prev).await?;
                let vocab = self.vocab.clone();
                let (snap, aliases, bm25, facts, live) =
                    tokio::task::spawn_blocking(move || build(snap, aliases, facts, &set, &vocab))
                        .await
                        .map_err(|e| Fault::internal(e.to_string()))?;
                Projection {
                    rev,
                    key: key.clone(),
                    read: read.to_vec(),
                    snap,
                    versions,
                    aliases,
                    bm25: Arc::new(bm25),
                    facts,
                    live,
                    bytes: 0,
                    entities: OnceLock::new(),
                }
            }
        };
        p.bytes = weigh(&p);
        let p = Arc::new(p);
        let graph = self.graph.as_str();
        let labels = [("graph", graph), ("kind", kind)];
        crate::core::metrics::add("bfm_projection_builds_total", &labels, 1.0);
        crate::core::metrics::observe(
            "bfm_projection_build_duration_seconds",
            &labels,
            built.elapsed().as_secs_f64(),
        );
        let n: usize = read.iter().map(|ns| p.snap.memories(ns).len()).sum();
        crate::core::metrics::set("bfm_memories", &[("graph", graph)], n as f64);
        let warm = p.clone();
        tokio::task::spawn_blocking(move || {
            let _ = warm.entity_index();
        })
        .await
        .map_err(|e| Fault::internal(e.to_string()))?;
        if p.rev.is_none() {
            held.sets.remove(&key);
            return Ok(p);
        }
        if !held.sets.contains_key(&key)
            && held.sets.len() >= HELD_MAX
            && let Some(old) = held
                .sets
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
        {
            held.sets.remove(&old);
        }
        held.sets.insert(key, (tick, p.clone()));
        Ok(p)
    }

    pub fn spawn_refresh<S: StorageLike + 'static>(
        self: &Arc<Self>,
        storage: Arc<S>,
        data_dir: PathBuf,
        namespace: String,
    ) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let held = self.clone();
        tokio::spawn(async move {
            let _ = held.refresh(&*storage, &data_dir, &namespace).await;
            held.busy.store(false, Ordering::Release);
        });
    }

    pub async fn refresh<S: StorageLike>(
        &self,
        storage: &S,
        data_dir: &Path,
        namespace: &str,
    ) -> Result<(), Fault> {
        let reads: Vec<Vec<String>> = self
            .held
            .lock()
            .await
            .sets
            .values()
            .filter(|(_, p)| p.read.iter().any(|ns| ns == namespace))
            .map(|(_, p)| p.read.clone())
            .collect();
        for read in reads {
            self.fetch(storage, data_dir, &read).await?;
        }
        Ok(())
    }

    pub(crate) async fn evict_namespace(&self, namespace: &str) {
        self.held
            .lock()
            .await
            .sets
            .retain(|_, (_, p)| !p.read.iter().any(|ns| ns == namespace));
    }
}

fn weigh(p: &Projection) -> u64 {
    let records: usize = p
        .read
        .iter()
        .map(|ns| {
            let held = p.snap.memories(ns);
            let content: usize = held.iter().map(|f| f.content.len()).sum();
            held.len() * RECORD_BYTES + content * CONTENT_FACTOR
        })
        .sum();
    let view = p.graph();
    let edges: usize = view.adjacency.values().map(Vec::len).sum();
    (records + view.nodes.len() * NODE_BYTES + edges * EDGE_BYTES) as u64
}

fn namespace_of(file: &MemoryFile) -> &str {
    file.frontmatter
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

type Refreshed = (MapSource, Option<HashMap<String, String>>, Vec<GraphFacts>);

async fn full<S: StorageLike>(
    storage: &S,
    read: &[String],
    versions: Option<HashMap<String, String>>,
) -> Result<Refreshed, Fault> {
    let (snap, stored) = tokio::try_join!(snapshot(storage, read), storage.graph_facts(read))?;
    let facts = stored.unwrap_or_else(|| source_facts(&snap, read));
    Ok((snap, versions, facts))
}

async fn refreshed<S: StorageLike>(
    storage: &S,
    read: &[String],
    prev: Option<Arc<Projection>>,
) -> Result<Refreshed, Fault> {
    let Some(scan) = storage.memory_versions(read).await? else {
        return full(storage, read, None).await;
    };
    let now: HashMap<String, String> = scan.into_iter().collect();
    let base = prev.map(|p| match Arc::try_unwrap(p) {
        Ok(p) => (p.snap, p.versions, p.facts),
        Err(shared) => (
            shared.snap.clone(),
            shared.versions.clone(),
            shared.facts.clone(),
        ),
    });
    let Some((old, Some(seen), old_facts)) = base else {
        return full(storage, read, Some(now)).await;
    };
    let changed: Vec<String> = now
        .iter()
        .filter(|(id, v)| seen.get(*id) != Some(*v))
        .map(|(id, _)| id.clone())
        .collect();
    if changed.len() * 4 > now.len() {
        return full(storage, read, Some(now)).await;
    }
    let fresh = storage.memories_by_ids(&changed).await?;
    let fresh_facts = storage
        .graph_facts_by_ids(&changed)
        .await?
        .unwrap_or_else(|| fresh.iter().filter_map(graph_facts).collect());
    let kept = |id: &str| now.get(id).is_some_and(|v| seen.get(id) == Some(v));
    let in_read = |ns: &str| read.iter().any(|r| r == ns);
    let mut files: Vec<MemoryFile> = old
        .into_files()
        .into_iter()
        .filter(|f| f.frontmatter.id().is_some_and(kept))
        .collect();
    files.extend(fresh.into_iter().filter(|f| in_read(namespace_of(f))));
    files.sort_by(|a, b| {
        namespace_of(a)
            .cmp(namespace_of(b))
            .then_with(|| a.frontmatter.id().cmp(&b.frontmatter.id()))
    });
    let mut snap = MapSource::new();
    for f in files {
        snap.push(f);
    }
    let mut facts: Vec<GraphFacts> = old_facts.into_iter().filter(|f| kept(&f.id)).collect();
    facts.extend(fresh_facts.into_iter().filter(|f| in_read(&f.namespace)));
    Ok((snap, Some(now), facts))
}

/// Applies the ids the store says changed since `prev` was read: only those
/// records are read, and the index and graph take them as a delta.
async fn patched<S: StorageLike>(
    storage: &S,
    read: &[String],
    prev: Arc<Projection>,
    ids: &[String],
    vocab: Arc<Vocabulary>,
) -> Result<Projection, Fault> {
    let mut p = Arc::try_unwrap(prev).unwrap_or_else(|shared| Projection {
        rev: shared.rev.clone(),
        key: shared.key.clone(),
        read: shared.read.clone(),
        snap: shared.snap.clone(),
        versions: shared.versions.clone(),
        aliases: shared.aliases.clone(),
        bm25: Arc::new((*shared.bm25).clone()),
        facts: shared.facts.clone(),
        live: shared.live.clone(),
        bytes: shared.bytes,
        entities: OnceLock::new(),
    });
    if ids.is_empty() {
        return Ok(p);
    }
    p.entities = OnceLock::new();
    let in_read = |ns: &str| read.iter().any(|r| r == ns);
    let fresh: Vec<MemoryFile> = storage
        .memories_by_ids(ids)
        .await?
        .into_iter()
        .filter(|f| in_read(namespace_of(f)))
        .collect();
    let fresh_facts: Vec<GraphFacts> = storage
        .graph_facts_by_ids(ids)
        .await?
        .unwrap_or_else(|| fresh.iter().filter_map(graph_facts).collect())
        .into_iter()
        .filter(|f| in_read(&f.namespace))
        .collect();
    let ids = ids.to_vec();
    let set = namespace_set(read);
    tokio::task::spawn_blocking(move || {
        let gone: HashSet<String> = ids.iter().cloned().collect();
        let bm25 = Arc::make_mut(&mut p.bm25);
        for id in &ids {
            if bm25.contains(id)
                && let Some(old) = p.snap.get_memory_by_id(id)
            {
                bm25.remove(id, &old.content);
            }
        }
        p.snap.patch(&gone, fresh);
        for id in &ids {
            if let Some(f) = p.snap.get_memory_by_id(id)
                && is_indexable(&f.frontmatter)
            {
                bm25.add(id, &f.content);
            }
        }
        if bm25.dead() > bm25.size() / 4 {
            *bm25 = bm25_of(&p.snap, &set);
        }
        p.facts.retain(|f| !gone.contains(&f.id));
        p.facts.extend(fresh_facts);
        let now: Vec<GraphFacts> = live_facts(&p.facts, &set)
            .into_iter()
            .filter(|f| gone.contains(&f.id))
            .cloned()
            .collect();
        if !p.live.patch(&ids, now) {
            p.live = LiveGraph::build(live_facts(&p.facts, &set), &set, Some(&p.aliases), &vocab);
        }
        p
    })
    .await
    .map_err(|e| Fault::internal(e.to_string()))
}

type Built = (MapSource, AliasTable, Bm25Index, Vec<GraphFacts>, LiveGraph);

fn build(
    snap: MapSource,
    aliases: AliasTable,
    facts: Vec<GraphFacts>,
    set: &[String],
    vocab: &Vocabulary,
) -> Built {
    let (bm25, live) = std::thread::scope(|s| {
        let h = s.spawn(|| bm25_of(&snap, set));
        let live = LiveGraph::build(live_facts(&facts, set), set, Some(&aliases), vocab);
        (
            h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
            live,
        )
    });
    (snap, aliases, bm25, facts, live)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use crate::core::entity_alias::{AliasEntry, Verdict};
    use crate::core::types::{MemoryFrontmatter, MemoryWrite};
    use crate::store::port::{MemoryPatch, StorageLike, StoreError};
    use crate::store::postgres::PostgresStorage;
    use tokio::sync::{Notify, watch};

    use super::*;
    use crate::service::entity_alias::append_alias_entries;
    use crate::service::test_support::temp_dir;

    const AT: &str = "2026-06-01T00:00:00.000Z";
    const LIMIT: Duration = Duration::from_secs(30);

    fn vocab() -> Arc<Vocabulary> {
        Arc::new(
            crate::service::profile::compile(crate::service::profile::default_profile())
                .unwrap_or_else(|e| panic!("{e}")),
        )
    }

    fn mem(id: &str, ns: &str, content: &str, entity: &str) -> MemoryWrite {
        let mut fm = MemoryFrontmatter::new(id, "fact", AT, AT, "test", ns);
        fm.set("status", "active");
        fm.set("entityRef", entity);
        MemoryWrite {
            frontmatter: fm,
            content: content.to_owned(),
        }
    }

    async fn proj(p: &Projections, st: &PostgresStorage, dir: &Path) -> Arc<Projection> {
        p.get(st, dir, &["team".to_owned()])
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    fn ok<T>(r: Result<T, StoreError>) -> T {
        r.unwrap_or_else(|e| panic!("{e}"))
    }

    fn has(p: &Projection, id: &str) -> bool {
        p.snap.get_memory_by_id(id).is_some()
    }

    fn roomy() -> Arc<Budget> {
        Arc::new(Budget::new(u64::MAX))
    }

    fn graph(name: &str, budget: &Arc<Budget>) -> Arc<Projections> {
        Projections::new(name, vocab(), Arc::clone(budget))
    }

    async fn kept(g: &Projections) -> Vec<Arc<Projection>> {
        let held = g.held.lock().await;
        held.sets.values().map(|(_, p)| p.clone()).collect()
    }

    struct Gated {
        inner: PostgresStorage,
        entered: Notify,
        open: watch::Sender<bool>,
    }

    impl Gated {
        fn new(inner: PostgresStorage) -> Arc<Self> {
            Arc::new(Self {
                inner,
                entered: Notify::new(),
                open: watch::Sender::new(false),
            })
        }
    }

    impl StorageLike for Gated {
        async fn ensure_directories(&self) -> Result<(), StoreError> {
            self.inner.ensure_directories().await
        }
        async fn write_memory(&self, write: MemoryWrite) -> Result<PathBuf, StoreError> {
            self.inner.write_memory(write).await
        }
        async fn get_memory_by_id(
            &self,
            id: &str,
            namespace: Option<&str>,
        ) -> Result<Option<MemoryFile>, StoreError> {
            self.inner.get_memory_by_id(id, namespace).await
        }
        async fn read_memory_by_locator(
            &self,
            locator: &Path,
        ) -> Result<Option<MemoryFile>, StoreError> {
            self.inner.read_memory_by_locator(locator).await
        }
        async fn read_all_memories(
            &self,
            namespace: Option<&str>,
        ) -> Result<Vec<MemoryFile>, StoreError> {
            self.entered.notify_one();
            let _ = self.open.subscribe().wait_for(|open| *open).await;
            self.inner.read_all_memories(namespace).await
        }
        async fn update_memory(
            &self,
            id: &str,
            patch: &MemoryPatch,
            clear: &[&str],
        ) -> Result<Option<MemoryFile>, StoreError> {
            self.inner.update_memory(id, patch, clear).await
        }
        async fn record_access(&self, id: &str, at: &str) -> Result<(), StoreError> {
            self.inner.record_access(id, at).await
        }
        async fn record_recurrence(&self, id: &str, at: &str) -> Result<(), StoreError> {
            self.inner.record_recurrence(id, at).await
        }
        async fn remove_memory_file(&self, locator: &Path) -> Result<(), StoreError> {
            self.inner.remove_memory_file(locator).await
        }
        async fn invalidate_memory(&self, id: &str) -> Result<(), StoreError> {
            self.inner.invalidate_memory(id).await
        }
        fn invalidate_cache(&self) {
            self.inner.invalidate_cache();
        }
        async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
            self.inner.memory_revision().await
        }
    }

    #[tokio::test]
    async fn a_blocked_build_in_one_graph_does_not_delay_a_read_in_another() {
        let (a_dir, b_dir) = (
            temp_dir("memory-projection-"),
            temp_dir("memory-projection-"),
        );
        let slow = Gated::new(a_dir.storage());
        let st = b_dir.storage();
        ok(st
            .write_memory(mem("mem-0000003a", "team", "alpha", "svc"))
            .await);
        let budget = roomy();
        let (a, b) = (graph("a", &budget), graph("b", &budget));
        let build = {
            let (a, slow, dir) = (a.clone(), slow.clone(), a_dir.path().to_owned());
            tokio::spawn(async move { a.get(&*slow, &dir, &["team".to_owned()]).await })
        };
        slow.entered.notified().await;
        assert!(a.held.try_lock().is_err());
        let read = tokio::time::timeout(LIMIT, proj(&b, &st, b_dir.path()))
            .await
            .unwrap_or_else(|_| panic!("a read in one graph waited on a build in another"));
        assert!(has(&read, "mem-0000003a"));
        assert!(!build.is_finished());
        slow.open.send_replace(true);
        let built = build
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(built.bm25.size(), 0);
    }

    #[tokio::test]
    async fn past_the_budget_the_least_recently_used_graph_is_dropped_and_rebuilt_on_next_use() {
        let dirs = [(); 3].map(|()| temp_dir("memory-projection-"));
        let sts = [0, 1, 2].map(|i| dirs[i].storage());
        for (i, st) in sts.iter().enumerate() {
            ok(st
                .write_memory(mem(&format!("mem-0000004{i}"), "team", "alpha", "svc"))
                .await);
        }
        let unit = proj(&graph("probe", &roomy()), &sts[0], dirs[0].path())
            .await
            .bytes;
        let budget = Arc::new(Budget::new(unit * 5 / 2));
        let [a, b, c] = ["a", "b", "c"].map(|name| graph(name, &budget));
        let first_a = proj(&a, &sts[0], dirs[0].path()).await;
        let first_b = proj(&b, &sts[1], dirs[1].path()).await;
        assert_eq!((first_a.bytes, first_b.bytes), (unit, unit));
        assert!(Arc::ptr_eq(
            &first_a,
            &proj(&a, &sts[0], dirs[0].path()).await
        ));

        proj(&c, &sts[2], dirs[2].path()).await;
        assert!(kept(&b).await.is_empty());
        assert_eq!(b.bytes.load(Ordering::Acquire), 0);
        assert!(Arc::ptr_eq(&first_a, &kept(&a).await[0]));
        assert_eq!(kept(&c).await.len(), 1);

        let again = proj(&b, &sts[1], dirs[1].path()).await;
        assert!(!Arc::ptr_eq(&first_b, &again));
        assert!(has(&again, "mem-00000041"));
        assert!(kept(&a).await.is_empty());
        assert_eq!(kept(&c).await.len(), 1);
    }

    #[tokio::test]
    async fn a_refresh_does_not_count_as_a_use() {
        let dirs = [(); 3].map(|()| temp_dir("memory-projection-"));
        let sts = [0, 1, 2].map(|i| dirs[i].storage());
        for (i, st) in sts.iter().enumerate() {
            ok(st
                .write_memory(mem(&format!("mem-0000009{i}"), "team", "alpha", "svc"))
                .await);
        }
        let unit = proj(&graph("probe", &roomy()), &sts[0], dirs[0].path())
            .await
            .bytes;
        let budget = Arc::new(Budget::new(unit * 5 / 2));
        let [a, b, c] = ["a", "b", "c"].map(|name| graph(name, &budget));
        proj(&a, &sts[0], dirs[0].path()).await;
        proj(&b, &sts[1], dirs[1].path()).await;
        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        ok(sts[0].update_memory("mem-00000090", &patch, &[]).await);
        a.refresh(&sts[0], dirs[0].path(), "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(kept(&a).await[0].bm25.size(), 0);

        proj(&c, &sts[2], dirs[2].path()).await;
        assert!(kept(&a).await.is_empty());
        assert_eq!(kept(&b).await.len(), 1);
    }

    #[tokio::test]
    async fn the_graph_being_read_keeps_a_projection_larger_than_the_budget() {
        let (a_dir, b_dir) = (
            temp_dir("memory-projection-"),
            temp_dir("memory-projection-"),
        );
        let (st_a, st_b) = (a_dir.storage(), b_dir.storage());
        ok(st_a
            .write_memory(mem("mem-0000005a", "team", "alpha", "svc"))
            .await);
        ok(st_b
            .write_memory(mem("mem-0000005b", "team", "beta", "svc"))
            .await);
        let budget = Arc::new(Budget::new(1));
        let (a, b) = (graph("a", &budget), graph("b", &budget));
        let first = proj(&a, &st_a, a_dir.path()).await;
        assert!(first.bytes > 1);
        assert!(Arc::ptr_eq(&first, &proj(&a, &st_a, a_dir.path()).await));

        let other = proj(&b, &st_b, b_dir.path()).await;
        assert!(kept(&a).await.is_empty());
        assert!(Arc::ptr_eq(&other, &proj(&b, &st_b, b_dir.path()).await));
    }

    #[tokio::test]
    async fn a_graph_in_the_middle_of_a_build_keeps_its_projections() {
        let (a_dir, b_dir) = (
            temp_dir("memory-projection-"),
            temp_dir("memory-projection-"),
        );
        let st = a_dir.storage();
        let slow = Gated::new(b_dir.storage());
        ok(st
            .write_memory(mem("mem-0000008a", "team", "alpha", "svc"))
            .await);
        ok(slow
            .inner
            .write_memory(mem("mem-0000008b", "team", "beta", "svc"))
            .await);
        let budget = Arc::new(Budget::new(1));
        let (a, b) = (graph("a", &budget), graph("b", &budget));
        proj(&b, &slow.inner, b_dir.path()).await;
        ok(slow
            .inner
            .write_memory(mem("mem-0000008c", "team", "gamma", "svc"))
            .await);
        let build = {
            let (b, slow, dir) = (b.clone(), slow.clone(), b_dir.path().to_owned());
            tokio::spawn(async move { b.get(&*slow, &dir, &["team".to_owned()]).await })
        };
        slow.entered.notified().await;

        tokio::time::timeout(LIMIT, proj(&a, &st, a_dir.path()))
            .await
            .unwrap_or_else(|_| panic!("dropping another graph's projections waited on its build"));
        assert!(b.bytes.load(Ordering::Acquire) > 0);
        assert_eq!(kept(&a).await.len(), 1);

        slow.open.send_replace(true);
        let built = build
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(has(&built, "mem-0000008c"));
        assert!(Arc::ptr_eq(&built, &kept(&b).await[0]));
        assert!(kept(&a).await.is_empty());
    }

    #[tokio::test]
    async fn a_refresh_in_one_graph_does_not_rebuild_another() {
        let (a_dir, b_dir) = (
            temp_dir("memory-projection-"),
            temp_dir("memory-projection-"),
        );
        let slow = Gated::new(a_dir.storage());
        let st = b_dir.storage();
        let budget = roomy();
        let (a, b) = (graph("a", &budget), graph("b", &budget));
        proj(&a, &slow.inner, a_dir.path()).await;
        let first = proj(&b, &st, b_dir.path()).await;
        ok(slow
            .inner
            .write_memory(mem("mem-0000006a", "team", "alpha", "svc"))
            .await);
        ok(st
            .write_memory(mem("mem-0000006b", "team", "beta", "svc"))
            .await);

        a.spawn_refresh(slow.clone(), a_dir.path().to_owned(), "team".to_owned());
        slow.entered.notified().await;
        assert!(a.busy.load(Ordering::Acquire));
        assert!(!b.busy.load(Ordering::Acquire));
        assert!(Arc::ptr_eq(&first, &kept(&b).await[0]));

        slow.open.send_replace(true);
        assert!(has(&kept(&a).await[0], "mem-0000006a"));
        assert!(Arc::ptr_eq(&first, &kept(&b).await[0]));
    }

    #[tokio::test]
    async fn builds_and_the_memory_gauge_carry_the_graph_label() {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        ok(st
            .write_memory(mem("mem-0000007a", "team", "alpha", "svc"))
            .await);
        let name = format!("g{}", uuid::Uuid::new_v4().simple());
        let p = graph(&name, &roomy());
        proj(&p, &st, dir.path()).await;
        ok(st
            .write_memory(mem("mem-0000007b", "team", "beta", "svc"))
            .await);
        proj(&p, &st, dir.path()).await;
        let text = crate::core::metrics::render();
        for line in [
            format!("bfm_projection_builds_total{{graph=\"{name}\",kind=\"full\"}} 1"),
            format!("bfm_projection_builds_total{{graph=\"{name}\",kind=\"delta\"}} 1"),
            format!(
                "bfm_projection_build_duration_seconds_count{{graph=\"{name}\",kind=\"full\"}} 1"
            ),
            format!("bfm_memories{{graph=\"{name}\"}} 2"),
        ] {
            assert!(text.lines().any(|l| l == line), "{line} not in:\n{text}");
        }
    }

    #[tokio::test]
    async fn every_memory_change_rebuilds_and_use_counters_do_not() {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        ok(st
            .write_memory(mem("mem-0000000a", "team", "alpha", "svc"))
            .await);
        ok(st
            .write_memory(mem("mem-0000000b", "team", "beta", "svc"))
            .await);
        let p = graph("default", &roomy());
        let first = proj(&p, &st, dir.path()).await;
        assert!(Arc::ptr_eq(&first, &proj(&p, &st, dir.path()).await));

        ok(st.record_access("mem-0000000a", AT).await);
        ok(st.record_recurrence("mem-0000000a", AT).await);
        assert!(Arc::ptr_eq(&first, &proj(&p, &st, dir.path()).await));

        ok(st
            .write_memory(mem("mem-0000000c", "team", "gamma", "svc"))
            .await);
        let written = proj(&p, &st, dir.path()).await;
        assert!(!Arc::ptr_eq(&first, &written));
        assert!(has(&written, "mem-0000000c"));
        assert_eq!(written.bm25.size(), 3);

        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        ok(st.update_memory("mem-0000000c", &patch, &[]).await);
        let archived = proj(&p, &st, dir.path()).await;
        assert!(!Arc::ptr_eq(&written, &archived));
        assert_eq!(archived.bm25.size(), 2);

        let locator = archived
            .snap
            .get_memory_by_id("mem-0000000b")
            .map(|m| m.locator)
            .unwrap_or_default();
        ok(st.remove_memory_file(Path::new(&locator)).await);
        let removed = proj(&p, &st, dir.path()).await;
        assert!(!has(&removed, "mem-0000000b"));

        assert!(has(&removed, "mem-0000000a"));
    }

    #[tokio::test]
    async fn an_alias_decision_rebuilds_the_graph() {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        for (id, entity) in [("mem-0000001a", "svc-a"), ("mem-0000001b", "svc-b")] {
            st.write_memory(mem(id, "team", "the service", entity))
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let p = graph("default", &roomy());
        let before = proj(&p, &st, dir.path()).await;
        let merge = AliasEntry {
            from: "svc-a".to_owned(),
            to: "svc-b".to_owned(),
            verdict: Verdict::Same,
            at: AT.to_owned(),
            reason: None,
        };
        append_alias_entries(dir.path(), "team", &[merge])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let after = proj(&p, &st, dir.path()).await;
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(after.aliases.resolve("svc-a"), "svc-b");
        assert_ne!(before.graph(), after.graph());
    }

    #[tokio::test]
    async fn a_refresh_rebuilds_the_sets_holding_the_namespace() {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        let p = graph("default", &roomy());
        let empty = proj(&p, &st, dir.path()).await;
        st.write_memory(mem("mem-0000002a", "team", "delta", "svc"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        p.refresh(&st, dir.path(), "other")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(Arc::ptr_eq(&empty, &p.held.lock().await.sets[&empty.key].1));
        p.refresh(&st, dir.path(), "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let held = p.held.lock().await.sets[&empty.key].1.clone();
        assert!(has(&held, "mem-0000002a"));
        assert!(Arc::ptr_eq(&held, &proj(&p, &st, dir.path()).await));
    }

    async fn same_as_full_read(p: &Projection, st: &impl StorageLike, read: &[String], dir: &Path) {
        let full = snapshot(st, read).await.unwrap_or_else(|e| panic!("{e}"));
        for ns in read {
            assert_eq!(p.snap.memories(ns), full.memories(ns), "{ns}");
        }
        let aliases = read_alias_table_for_namespaces(dir, read)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let set = namespace_set(read);
        let derived =
            crate::core::graph::store::GraphStore::new(&full, Some(aliases.clone()), &vocab())
                .view(&set);
        let stored = st
            .graph_facts(read)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| source_facts(&full, read));
        let by_id = |mut v: Vec<GraphFacts>| {
            v.sort_by(|a, b| a.id.cmp(&b.id));
            v
        };
        assert_eq!(by_id(p.facts.clone()), by_id(stored));
        let (_, _, bm25, _, _) = build(full, aliases, Vec::new(), &set, &vocab());
        assert_eq!(p.bm25.size(), bm25.size());
        for q in ["note svc", "rewritten", "brand new", "svc-3"] {
            assert_eq!(p.bm25.search(q, 100), bm25.search(q, 100), "{q}");
        }
        assert_eq!(p.graph(), &derived);
    }

    #[tokio::test]
    async fn postgres_patches_the_snapshot_to_exactly_what_a_full_read_returns() {
        let Some(url) = crate::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
            eprintln!("PostgreSQL projection test skipped: BFM_TEST_DATABASE_URL is unset");
            return;
        };
        let schema = format!("test_projection_{}", uuid::Uuid::new_v4().simple());
        let store = crate::store::postgres::open_postgres_storage(
            crate::store::postgres::PostgresOptions {
                url: url.clone(),
                schema: Some(schema.clone()),
                cache: None,
                pool_max: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let st = store.storage();
        let dir = temp_dir("memory-projection-pg-");
        for i in 0..40u32 {
            let ns = if i % 5 == 0 { "scratch:me" } else { "team" };
            ok(st
                .write_memory(mem(
                    &format!("mem-{i:08x}"),
                    ns,
                    &format!("note {i} about svc"),
                    &format!("svc-{}", i % 7),
                ))
                .await);
        }
        let read = vec!["scratch:me".to_owned(), "team".to_owned()];
        let p = graph("default", &roomy());
        let first = p
            .get(&st, dir.path(), &read)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(first.versions.is_some());
        same_as_full_read(&first, &st, &read, dir.path()).await;

        ok(st
            .write_memory(mem("mem-000000ff", "team", "a brand new note", "svc-3"))
            .await);
        ok(st
            .write_memory(mem("mem-00000004", "team", "rewritten content", "svc-2"))
            .await);
        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        ok(st.update_memory("mem-00000003", &patch, &[]).await);
        let locator = first
            .snap
            .get_memory_by_id("mem-00000006")
            .map(|m| m.locator)
            .unwrap_or_default();
        drop(first);
        ok(st.remove_memory_file(Path::new(&locator)).await);

        let second = p
            .get(&st, dir.path(), &read)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(has(&second, "mem-000000ff") && !has(&second, "mem-00000006"));
        same_as_full_read(&second, &st, &read, dir.path()).await;

        ok(store.close().await);
        let (admin, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(conn);
        admin
            .batch_execute(&format!("drop schema {schema} cascade"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}
