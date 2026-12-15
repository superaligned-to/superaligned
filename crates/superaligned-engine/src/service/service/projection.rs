use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, Weak};

use crate::core::entity_alias::AliasTable;
use crate::core::entity_index::EntityIndex;
use crate::core::graph::build::{GraphFacts, graph_facts};
use crate::core::graph::live::LiveGraph;
use crate::core::graph::store::{live_facts, source_facts};
use crate::core::graph::traverse::GraphView;
use crate::core::ontology::{ChannelSpec, CompositeSchema};
use crate::core::rank::ScopeIndex;
use crate::core::search::bm25::Bm25Index;
use crate::core::source::{MapSource, MemorySource};
use crate::core::types::MemoryFile;
use crate::core::vocab::Vocabulary;
use crate::store::port::StorageLike;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::service::entity_alias::read_alias_table;
use crate::service::fault::Fault;

use crate::core::temporal::is_indexable;

use super::channels::ChannelIndex;
use super::playbooks::CompositeIndex;
use super::search::{bm25_of, snapshot};

const HELD_MAX: usize = 8;
const RECORD_BYTES: usize = 2048;
const CONTENT_FACTOR: usize = 3;
const NODE_BYTES: usize = 256;
const EDGE_BYTES: usize = 384;

pub struct Projection {
    pub rev: Option<String>,
    pub channel_rev: Option<i64>,
    pub ns: String,
    pub snap: MapSource,
    pub versions: Option<HashMap<String, String>>,
    pub aliases: AliasTable,
    pub principal: Option<String>,
    pub bm25: Arc<Bm25Index>,
    pub facts: Vec<GraphFacts>,
    pub live: LiveGraph,
    pub channels: Option<Arc<ChannelIndex>>,
    pub bytes: u64,
    entities: OnceLock<EntityIndex>,
    scope: OnceLock<ScopeIndex>,
}

impl Projection {
    #[must_use]
    pub fn graph(&self) -> &GraphView {
        self.live.view()
    }

    #[must_use]
    pub fn channels(&self) -> Option<&ChannelIndex> {
        self.channels.as_deref()
    }

    #[must_use]
    pub fn composite(&self) -> Option<&CompositeIndex> {
        self.channels
            .as_deref()
            .and_then(|c| c.composite.as_deref())
    }

    #[must_use]
    pub fn entity_index(&self) -> &EntityIndex {
        self.entities.get_or_init(|| {
            let resolve = |reference: &str| self.aliases.resolve(reference);
            EntityIndex::build(self.snap.memories(&self.ns).iter(), &resolve)
        })
    }

    #[must_use]
    pub fn scope_index(&self) -> &ScopeIndex {
        self.scope.get_or_init(|| {
            ScopeIndex::from_corpus(
                &self.snap,
                &self.ns,
                Some(self.graph()),
                Some(&self.aliases),
            )
        })
    }
}

#[derive(Default)]
struct Held {
    tick: u64,
    sets: HashMap<String, (u64, Arc<Projection>)>,
}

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
            if let Ok(mut cached) = g.channel_cache.try_lock() {
                *cached = None;
            }
            total = total.saturating_sub(g.bytes.swap(0, Ordering::AcqRel));
            if total <= self.max {
                return;
            }
        }
    }
}

pub struct Projections {
    held: Mutex<Held>,
    channel_cache: Mutex<Option<(i64, Arc<ChannelIndex>)>>,
    channel_specs: Vec<ChannelSpec>,
    composite_spec: Option<CompositeSchema>,
    busy: AtomicBool,
    bytes: AtomicU64,
    used: AtomicU64,
    budget: Arc<Budget>,
    vocab: Arc<Vocabulary>,
}

impl Projections {
    #[must_use]
    pub fn new(vocab: Arc<Vocabulary>, budget: Arc<Budget>) -> Arc<Self> {
        Self::with_channels(vocab, budget, Vec::new(), None)
    }

    #[must_use]
    pub fn with_composite(
        vocab: Arc<Vocabulary>,
        budget: Arc<Budget>,
        composite_spec: Option<CompositeSchema>,
    ) -> Arc<Self> {
        let channel_specs = composite_spec
            .as_ref()
            .map(|cs| vec![crate::core::ontology::synthesize_composite_channel(cs)])
            .unwrap_or_default();
        Self::with_channels(vocab, budget, channel_specs, composite_spec)
    }

    #[must_use]
    pub fn with_channels(
        vocab: Arc<Vocabulary>,
        budget: Arc<Budget>,
        channel_specs: Vec<ChannelSpec>,
        composite_spec: Option<CompositeSchema>,
    ) -> Arc<Self> {
        let own = Arc::new(Self {
            held: Mutex::default(),
            channel_cache: Mutex::new(None),
            channel_specs,
            composite_spec,
            busy: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            used: AtomicU64::new(0),
            budget,
            vocab,
        });
        own.budget.join(&own);
        own
    }

    fn has_channel_work(&self) -> bool {
        !self.channel_specs.is_empty() || self.composite_spec.is_some()
    }

    pub async fn channels<S: StorageLike>(
        &self,
        storage: &S,
    ) -> Result<Option<Arc<ChannelIndex>>, Fault> {
        if !self.has_channel_work() {
            return Ok(None);
        }
        let graph_rev = storage.graph_revision().await?;
        self.channels_at(storage, graph_rev).await
    }

    pub async fn composite<S: StorageLike>(
        &self,
        storage: &S,
    ) -> Result<Option<Arc<CompositeIndex>>, Fault> {
        if self.composite_spec.is_none() {
            return Ok(None);
        }
        let idx = self.channels(storage).await?;
        Ok(idx.and_then(|c| c.composite.clone()))
    }

    async fn channels_at<S: StorageLike>(
        &self,
        storage: &S,
        graph_rev: Option<i64>,
    ) -> Result<Option<Arc<ChannelIndex>>, Fault> {
        if !self.has_channel_work() {
            return Ok(None);
        }
        if let Some(rev) = graph_rev {
            let mut cache = self.channel_cache.lock().await;
            if let Some((cached_rev, idx)) = cache.as_ref()
                && *cached_rev == rev
            {
                return Ok(Some(Arc::clone(idx)));
            }
            let built = Arc::new(
                ChannelIndex::build(storage, &self.channel_specs, self.composite_spec.as_ref())
                    .await?,
            );
            *cache = Some((rev, Arc::clone(&built)));
            return Ok(Some(built));
        }
        let built = Arc::new(
            ChannelIndex::build(storage, &self.channel_specs, self.composite_spec.as_ref()).await?,
        );
        Ok(Some(built))
    }

    pub async fn get<S: StorageLike>(
        &self,
        storage: &S,
        ns: &str,
    ) -> Result<Arc<Projection>, Fault> {
        let used = self.budget.tick.fetch_add(1, Ordering::AcqRel);
        self.used.store(used, Ordering::Release);
        self.fetch(storage, ns).await
    }

    async fn fetch<S: StorageLike>(&self, storage: &S, ns: &str) -> Result<Arc<Projection>, Fault> {
        let p = {
            let mut held = self.held.lock().await;
            let p = self.load(&mut held, storage, ns).await;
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
        ns: &str,
    ) -> Result<Arc<Projection>, Fault> {
        held.tick += 1;
        let tick = held.tick;
        let ((rev, graph_rev), aliases, principal) = tokio::try_join!(
            storage.revisions(),
            read_alias_table(storage, ns),
            storage.principal_entity(),
        )?;
        let channels_fresh = |p: &Projection| {
            !self.has_channel_work() || (graph_rev.is_some() && p.channel_rev == graph_rev)
        };
        if let Some((used, p)) = held.sets.get_mut(ns)
            && rev.is_some()
            && p.rev == rev
            && p.aliases == aliases
            && p.principal == principal
            && channels_fresh(p)
        {
            *used = tick;
            return Ok(p.clone());
        }
        if let Some((_, existing)) = held.sets.get(ns)
            && rev.is_some()
            && existing.rev == rev
            && existing.aliases == aliases
            && existing.principal == principal
        {
            let channels = self.channels_at(storage, graph_rev).await?;
            if let Some((_, prev)) = held.sets.remove(ns) {
                let mut updated = Arc::try_unwrap(prev).unwrap_or_else(|shared| Projection {
                    rev: shared.rev.clone(),
                    channel_rev: shared.channel_rev,
                    ns: shared.ns.clone(),
                    snap: shared.snap.clone(),
                    versions: shared.versions.clone(),
                    aliases: shared.aliases.clone(),
                    principal: shared.principal.clone(),
                    bm25: Arc::clone(&shared.bm25),
                    facts: shared.facts.clone(),
                    live: shared.live.clone(),
                    channels: shared.channels.clone(),
                    bytes: shared.bytes,
                    entities: OnceLock::new(),
                    scope: OnceLock::new(),
                });
                updated.channel_rev = graph_rev;
                updated.channels = channels;
                updated.bytes = weigh(&updated);
                let p = Arc::new(updated);
                held.sets.insert(ns.to_owned(), (tick, p.clone()));
                return Ok(p);
            }
        }
        let prev = held.sets.remove(ns).map(|(_, p)| p);
        let changes = prev.as_ref().and_then(|p| {
            let (from, to) = (p.rev.as_deref()?, rev.as_deref()?);
            (p.aliases == aliases)
                .then(|| storage.memory_changes(from, to))
                .flatten()
        });
        let (mut p, channels) = match (prev, changes) {
            (Some(prev), Some(ids)) => {
                let (mut p, channels) = tokio::try_join!(
                    patched(storage, ns, prev, &ids, self.vocab.clone()),
                    self.channels_at(storage, graph_rev),
                )?;
                p.rev = rev;
                p.principal = principal;
                (p, channels)
            }
            (prev, _) => {
                let ((snap, versions, facts), channels) = tokio::try_join!(
                    refreshed(storage, ns, prev),
                    self.channels_at(storage, graph_rev),
                )?;
                let vocab = self.vocab.clone();
                let owned = ns.to_owned();
                let (snap, aliases, bm25, facts, live) = tokio::task::spawn_blocking(move || {
                    build(snap, aliases, facts, &owned, &vocab)
                })
                .await
                .map_err(|e| Fault::internal(e.to_string()))?;
                (
                    Projection {
                        rev,
                        channel_rev: graph_rev,
                        ns: ns.to_owned(),
                        snap,
                        versions,
                        aliases,
                        principal,
                        bm25: Arc::new(bm25),
                        facts,
                        live,
                        channels: None,
                        bytes: 0,
                        entities: OnceLock::new(),
                        scope: OnceLock::new(),
                    },
                    channels,
                )
            }
        };
        p.channel_rev = graph_rev;
        p.channels = channels;
        p.bytes = weigh(&p);
        let p = Arc::new(p);
        let warm = p.clone();
        tokio::task::spawn_blocking(move || {
            let _ = warm.entity_index();
            let _ = warm.scope_index();
        })
        .await
        .map_err(|e| Fault::internal(e.to_string()))?;
        if p.rev.is_none() {
            held.sets.remove(ns);
            return Ok(p);
        }
        if !held.sets.contains_key(ns)
            && held.sets.len() >= HELD_MAX
            && let Some(old) = held
                .sets
                .iter()
                .min_by_key(|(_, (used, _))| *used)
                .map(|(k, _)| k.clone())
        {
            held.sets.remove(&old);
        }
        held.sets.insert(ns.to_owned(), (tick, p.clone()));
        Ok(p)
    }

    pub fn spawn_refresh<S: StorageLike + 'static>(
        self: &Arc<Self>,
        storage: Arc<S>,
        namespace: String,
    ) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let held = self.clone();
        tokio::spawn(async move {
            let _ = held.refresh(&*storage, &namespace).await;
            held.busy.store(false, Ordering::Release);
        });
    }

    pub async fn refresh<S: StorageLike>(&self, storage: &S, namespace: &str) -> Result<(), Fault> {
        let held = self.held.lock().await.sets.contains_key(namespace);
        if held {
            self.fetch(storage, namespace).await?;
        }
        Ok(())
    }

    pub(crate) async fn evict_namespace(&self, namespace: &str) {
        self.held.lock().await.sets.remove(namespace);
        *self.channel_cache.lock().await = None;
    }
}

fn weigh(p: &Projection) -> u64 {
    let held = p.snap.memories(&p.ns);
    let content: usize = held.iter().map(|f| f.content.len()).sum();
    let records = held.len() * RECORD_BYTES + content * CONTENT_FACTOR;
    let view = p.graph();
    let edges: usize = view.adjacency.values().map(Vec::len).sum();
    let channels = p.channels.as_ref().map_or(0, |c| c.approx_bytes);
    (records + view.nodes.len() * NODE_BYTES + edges * EDGE_BYTES) as u64 + channels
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
    ns: &str,
    versions: Option<HashMap<String, String>>,
) -> Result<Refreshed, Fault> {
    let (snap, stored) = tokio::try_join!(snapshot(storage, ns), storage.graph_facts(ns))?;
    let facts = stored.unwrap_or_else(|| source_facts(&snap, ns));
    Ok((snap, versions, facts))
}

async fn refreshed<S: StorageLike>(
    storage: &S,
    ns: &str,
    prev: Option<Arc<Projection>>,
) -> Result<Refreshed, Fault> {
    let Some(scan) = storage.memory_versions(ns).await? else {
        return full(storage, ns, None).await;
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
        return full(storage, ns, Some(now)).await;
    };
    let changed: Vec<String> = now
        .iter()
        .filter(|(id, v)| seen.get(*id) != Some(*v))
        .map(|(id, _)| id.clone())
        .collect();
    if changed.len() * 4 > now.len() {
        return full(storage, ns, Some(now)).await;
    }
    let fresh = storage.memories_by_ids(&changed).await?;
    let fresh_facts = storage
        .graph_facts_by_ids(&changed)
        .await?
        .unwrap_or_else(|| fresh.iter().filter_map(graph_facts).collect());
    let kept = |id: &str| now.get(id).is_some_and(|v| seen.get(id) == Some(v));
    let in_read = |n: &str| n == ns;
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

async fn patched<S: StorageLike>(
    storage: &S,
    ns: &str,
    prev: Arc<Projection>,
    ids: &[String],
    vocab: Arc<Vocabulary>,
) -> Result<Projection, Fault> {
    let mut p = Arc::try_unwrap(prev).unwrap_or_else(|shared| Projection {
        rev: shared.rev.clone(),
        channel_rev: shared.channel_rev,
        ns: shared.ns.clone(),
        snap: shared.snap.clone(),
        versions: shared.versions.clone(),
        aliases: shared.aliases.clone(),
        principal: shared.principal.clone(),
        bm25: Arc::new((*shared.bm25).clone()),
        facts: shared.facts.clone(),
        live: shared.live.clone(),
        channels: shared.channels.clone(),
        bytes: shared.bytes,
        entities: OnceLock::new(),
        scope: OnceLock::new(),
    });
    if ids.is_empty() {
        return Ok(p);
    }
    p.entities = OnceLock::new();
    p.scope = OnceLock::new();
    let in_read = |n: &str| n == ns;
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
    let set = ns.to_owned();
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
            p.live = LiveGraph::build(live_facts(&p.facts, &set), Some(&p.aliases), &vocab);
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
    ns: &str,
    vocab: &Vocabulary,
) -> Built {
    let (bm25, live) = std::thread::scope(|s| {
        let h = s.spawn(|| bm25_of(&snap, ns));
        let live = LiveGraph::build(live_facts(&facts, ns), Some(&aliases), vocab);
        (
            h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
            live,
        )
    });
    (snap, aliases, bm25, facts, live)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::core::entity_alias::{AliasEntry, Verdict};
    use crate::core::types::{MemoryFrontmatter, MemoryWrite};
    use crate::store::port::{LockedWork, MemoryPatch, StorageLike, StoreError};
    use crate::store::postgres::PostgresStorage;
    use tokio::sync::{Notify, watch};

    use super::*;
    use crate::store::testing::temp_dir;

    const AT: &str = "2026-06-01T00:00:00.000Z";
    const LIMIT: Duration = Duration::from_secs(30);

    fn vocab() -> Arc<Vocabulary> {
        Arc::new(crate::service::ontology::default_ontology().vocab.clone())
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

    async fn proj(p: &Projections, st: &PostgresStorage) -> Arc<Projection> {
        p.get(st, "team").await.unwrap_or_else(|e| panic!("{e}"))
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

    fn graph(budget: &Arc<Budget>) -> Arc<Projections> {
        Projections::new(vocab(), Arc::clone(budget))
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
        async fn aliases(&self, ns: &str) -> Result<Vec<AliasEntry>, StoreError> {
            self.inner.aliases(ns).await
        }
        async fn idem_get(&self, fp: &str) -> Result<Option<String>, StoreError> {
            self.inner.idem_get(fp).await
        }
        async fn idem_put(&self, fp: &str, body: &str) -> Result<(), StoreError> {
            self.inner.idem_put(fp, body).await
        }
        fn with_lock<'a, T: Send + 'a>(
            &'a self,
            key: &'a str,
            work: LockedWork<'a, T>,
        ) -> LockedWork<'a, T> {
            self.inner.with_lock(key, work)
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
        async fn memory_revision(&self) -> Result<Option<String>, StoreError> {
            self.inner.memory_revision().await
        }
        async fn graph_stats(&self) -> Result<crate::core::graph::types::GraphStats, StoreError> {
            self.inner.graph_stats().await
        }
        async fn graph_gc(
            &self,
            vocab: &Vocabulary,
            dry_run: bool,
        ) -> Result<crate::core::graph::types::GraphGcReport, StoreError> {
            self.inner.graph_gc(vocab, dry_run).await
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
        let (a, b) = (graph(&budget), graph(&budget));
        let build = {
            let (a, slow) = (a.clone(), slow.clone());
            tokio::spawn(async move { a.get(&*slow, "team").await })
        };
        slow.entered.notified().await;
        assert!(a.held.try_lock().is_err());
        let read = tokio::time::timeout(LIMIT, proj(&b, &st))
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
        let unit = proj(&graph(&roomy()), &sts[0]).await.bytes;
        let budget = Arc::new(Budget::new(unit * 5 / 2));
        let [a, b, c] = [(); 3].map(|()| graph(&budget));
        let first_a = proj(&a, &sts[0]).await;
        let first_b = proj(&b, &sts[1]).await;
        assert_eq!((first_a.bytes, first_b.bytes), (unit, unit));
        assert!(Arc::ptr_eq(&first_a, &proj(&a, &sts[0]).await));

        proj(&c, &sts[2]).await;
        assert!(kept(&b).await.is_empty());
        assert_eq!(b.bytes.load(Ordering::Acquire), 0);
        assert!(Arc::ptr_eq(&first_a, &kept(&a).await[0]));
        assert_eq!(kept(&c).await.len(), 1);

        let again = proj(&b, &sts[1]).await;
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
        let unit = proj(&graph(&roomy()), &sts[0]).await.bytes;
        let budget = Arc::new(Budget::new(unit * 5 / 2));
        let [a, b, c] = [(); 3].map(|()| graph(&budget));
        proj(&a, &sts[0]).await;
        proj(&b, &sts[1]).await;
        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        ok(sts[0].update_memory("mem-00000090", &patch, &[]).await);
        a.refresh(&sts[0], "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(kept(&a).await[0].bm25.size(), 0);

        proj(&c, &sts[2]).await;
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
        let (a, b) = (graph(&budget), graph(&budget));
        let first = proj(&a, &st_a).await;
        assert!(first.bytes > 1);
        assert!(Arc::ptr_eq(&first, &proj(&a, &st_a).await));

        let other = proj(&b, &st_b).await;
        assert!(kept(&a).await.is_empty());
        assert!(Arc::ptr_eq(&other, &proj(&b, &st_b).await));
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
        let (a, b) = (graph(&budget), graph(&budget));
        proj(&b, &slow.inner).await;
        ok(slow
            .inner
            .write_memory(mem("mem-0000008c", "team", "gamma", "svc"))
            .await);
        let build = {
            let (b, slow) = (b.clone(), slow.clone());
            tokio::spawn(async move { b.get(&*slow, "team").await })
        };
        slow.entered.notified().await;

        tokio::time::timeout(LIMIT, proj(&a, &st))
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
        let (a, b) = (graph(&budget), graph(&budget));
        proj(&a, &slow.inner).await;
        let first = proj(&b, &st).await;
        ok(slow
            .inner
            .write_memory(mem("mem-0000006a", "team", "alpha", "svc"))
            .await);
        ok(st
            .write_memory(mem("mem-0000006b", "team", "beta", "svc"))
            .await);

        a.spawn_refresh(slow.clone(), "team".to_owned());
        slow.entered.notified().await;
        assert!(a.busy.load(Ordering::Acquire));
        assert!(!b.busy.load(Ordering::Acquire));
        assert!(Arc::ptr_eq(&first, &kept(&b).await[0]));

        slow.open.send_replace(true);
        assert!(has(&kept(&a).await[0], "mem-0000006a"));
        assert!(Arc::ptr_eq(&first, &kept(&b).await[0]));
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
        let p = graph(&roomy());
        let first = proj(&p, &st).await;
        assert!(Arc::ptr_eq(&first, &proj(&p, &st).await));

        ok(st.record_access("mem-0000000a", AT).await);
        ok(st.record_recurrence("mem-0000000a", AT).await);
        assert!(Arc::ptr_eq(&first, &proj(&p, &st).await));

        ok(st
            .write_memory(mem("mem-0000000c", "team", "gamma", "svc"))
            .await);
        let written = proj(&p, &st).await;
        assert!(!Arc::ptr_eq(&first, &written));
        assert!(has(&written, "mem-0000000c"));
        assert_eq!(written.bm25.size(), 3);

        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        ok(st.update_memory("mem-0000000c", &patch, &[]).await);
        let archived = proj(&p, &st).await;
        assert!(!Arc::ptr_eq(&written, &archived));
        assert_eq!(archived.bm25.size(), 2);

        assert!(ok(st.erase_node("mem-0000000b").await));
        let removed = proj(&p, &st).await;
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
        let p = graph(&roomy());
        let before = proj(&p, &st).await;
        let merge = AliasEntry {
            from: "svc-a".to_owned(),
            to: "svc-b".to_owned(),
            verdict: Verdict::Same,
            at: AT.to_owned(),
            reason: None,
        };
        st.add_node(crate::store::testing::alias_node("team", &merge))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let after = proj(&p, &st).await;
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(after.aliases.resolve("svc-a"), "svc-b");
        assert_ne!(before.graph(), after.graph());
    }

    #[tokio::test]
    async fn a_refresh_rebuilds_the_sets_holding_the_namespace() {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        let p = graph(&roomy());
        let empty = proj(&p, &st).await;
        st.write_memory(mem("mem-0000002a", "team", "delta", "svc"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        p.refresh(&st, "other")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(Arc::ptr_eq(&empty, &p.held.lock().await.sets[&empty.ns].1));
        p.refresh(&st, "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let held = p.held.lock().await.sets[&empty.ns].1.clone();
        assert!(has(&held, "mem-0000002a"));
        assert!(Arc::ptr_eq(&held, &proj(&p, &st).await));
    }

    async fn same_as_full_read(p: &Projection, st: &impl StorageLike, ns: &str) {
        let full = snapshot(st, ns).await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.snap.memories(ns), full.memories(ns), "{ns}");
        let aliases = read_alias_table(st, ns)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let derived =
            crate::core::graph::store::GraphStore::new(&full, Some(aliases.clone()), &vocab())
                .view(ns);
        let stored = st
            .graph_facts(ns)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|| source_facts(&full, ns));
        let by_id = |mut v: Vec<GraphFacts>| {
            v.sort_by(|a, b| a.id.cmp(&b.id));
            v
        };
        assert_eq!(by_id(p.facts.clone()), by_id(stored));
        let want_scope = ScopeIndex::from_corpus(&full, ns, Some(&derived), Some(&aliases));
        let (_, _, bm25, _, _) = build(full, aliases, Vec::new(), ns, &vocab());
        assert_eq!(p.bm25.size(), bm25.size());
        for q in ["note svc", "rewritten", "brand new", "svc-3"] {
            assert_eq!(p.bm25.search(q, 100), bm25.search(q, 100), "{q}");
        }
        assert_eq!(p.graph(), &derived);
        assert_eq!(p.scope_index(), &want_scope);
    }

    #[tokio::test]
    async fn postgres_patches_the_snapshot_to_exactly_what_a_full_read_returns() {
        let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
            eprintln!(
                "PostgreSQL projection test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset"
            );
            return;
        };
        let schema = format!("test_projection_{}", uuid::Uuid::new_v4().simple());
        let store = crate::store::postgres::open_postgres_storage(
            crate::store::postgres::PostgresOptions {
                url: url.clone(),
                schema: Some(schema.clone()),
                pool_max: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let st = store.storage();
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
        let p = graph(&roomy());
        let first = p.get(&st, "team").await.unwrap_or_else(|e| panic!("{e}"));
        assert!(first.versions.is_some());
        same_as_full_read(&first, &st, "team").await;

        ok(st
            .write_memory(mem("mem-000000ff", "team", "a brand new note", "svc-3"))
            .await);
        ok(st
            .write_memory(mem("mem-00000004", "team", "rewritten content", "svc-2"))
            .await);
        let mut patch = MemoryPatch::new();
        patch.set("status", "archived");
        ok(st.update_memory("mem-00000003", &patch, &[]).await);
        drop(first);
        assert!(ok(st.erase_node("mem-00000006").await));

        let second = p.get(&st, "team").await.unwrap_or_else(|e| panic!("{e}"));
        assert!(has(&second, "mem-000000ff") && !has(&second, "mem-00000006"));
        same_as_full_read(&second, &st, "team").await;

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
