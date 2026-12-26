use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, Weak};

use crate::core::entity_alias::AliasTable;
use crate::core::entity_index::EntityIndex;
use crate::core::graph::build::{GraphFacts, graph_facts};
use crate::core::graph::live::LiveGraph;
use crate::core::graph::store::{live_facts, source_facts};
use crate::core::graph::traverse::GraphView;
use crate::core::ontology::{ChannelSpec, CompositeSchema};
use crate::core::rank::{AdmissionTable, ScopeIndex, touches_archive};
use crate::core::search::bm25::Bm25Index;
use crate::core::source::{MapSource, MemorySource};
use crate::core::types::MemoryFile;
use crate::core::vocab::Vocabulary;
use crate::store::port::StorageLike;
use serde_json::Value;
use tokio::sync::watch;

use crate::service::entity_alias::read_alias_table;
use crate::service::fault::Fault;

use crate::core::temporal::is_indexable;

use super::channels::ChannelIndex;
use super::playbooks::CompositeIndex;
use super::search::{bm25_of, snapshot};

#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod patch_tests;

const HELD_MAX: usize = 8;
const RECORD_BYTES: usize = 2048;
const ADMISSION_BYTES: usize = 160;
const CONTENT_FACTOR: usize = 3;
const NODE_BYTES: usize = 256;
const EDGE_BYTES: usize = 384;
const NO_GRAPH_REV: i64 = i64::MIN;
const COUNTERS: [&str; 4] = ["accessCount", "lastAccessed", "recurrence", "usage"];

pub struct Projection {
    pub rev: Option<String>,
    pub channel_rev: Option<i64>,
    pub ns: String,
    pub snap: MapSource,
    pub versions: Option<Arc<HashMap<String, String>>>,
    pub aliases: AliasTable,
    pub principal: Option<String>,
    pub bm25: Arc<Bm25Index>,
    pub admission: Arc<AdmissionTable>,
    pub facts: Vec<Arc<GraphFacts>>,
    pub live: LiveGraph,
    pub channels: Option<Arc<ChannelIndex>>,
    pub bytes: u64,
    entities: Arc<OnceLock<EntityIndex>>,
    scope: Arc<OnceLock<ScopeIndex>>,
}

impl Projection {
    fn copy(&self) -> Self {
        Self {
            rev: self.rev.clone(),
            channel_rev: self.channel_rev,
            ns: self.ns.clone(),
            snap: self.snap.clone(),
            versions: self.versions.clone(),
            aliases: self.aliases.clone(),
            principal: self.principal.clone(),
            bm25: Arc::clone(&self.bm25),
            admission: Arc::clone(&self.admission),
            facts: self.facts.clone(),
            live: self.live.clone(),
            channels: self.channels.clone(),
            bytes: self.bytes,
            entities: Arc::clone(&self.entities),
            scope: Arc::clone(&self.scope),
        }
    }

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
            EntityIndex::build(
                self.snap.memories(&self.ns).iter().map(Arc::as_ref),
                &resolve,
            )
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

struct Entry {
    used: AtomicU64,
    verified_graph_rev: AtomicI64,
    proj: Arc<Projection>,
}

#[derive(Default)]
struct Held {
    sets: HashMap<String, Entry>,
}

#[derive(Clone)]
enum FlightState<T> {
    Pending,
    Ready(Result<T, Fault>),
    Cancelled,
}

struct Flight<T> {
    tx: watch::Sender<FlightState<T>>,
}

impl<T: Clone> Flight<T> {
    fn new() -> Arc<Self> {
        let (tx, _) = watch::channel(FlightState::Pending);
        Arc::new(Self { tx })
    }

    async fn wait(&self) -> FlightState<T> {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|s| !matches!(s, FlightState::Pending)).await;
        rx.borrow().clone()
    }
}

struct ProjectionFlightGuard<'a> {
    projections: &'a Projections,
    ns: String,
    flight: Arc<Flight<Arc<Projection>>>,
    finished: bool,
}

impl ProjectionFlightGuard<'_> {
    fn finish(mut self, res: Result<Arc<Projection>, Fault>) {
        self.release(FlightState::Ready(res));
        self.finished = true;
    }

    fn release(&mut self, state: FlightState<Arc<Projection>>) {
        let mut map = self
            .projections
            .inflight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.ns)
            .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
        {
            map.remove(&self.ns);
        }
        drop(map);
        self.projections
            .active_builds
            .fetch_sub(1, Ordering::AcqRel);
        let _ = self.flight.tx.send(state);
    }
}

impl Drop for ProjectionFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.release(FlightState::Cancelled);
        }
    }
}

struct ChannelFlightGuard<'a> {
    projections: &'a Projections,
    rev: i64,
    flight: Arc<Flight<Arc<ChannelIndex>>>,
    finished: bool,
}

impl ChannelFlightGuard<'_> {
    fn finish(mut self, res: Result<Arc<ChannelIndex>, Fault>) {
        self.release(FlightState::Ready(res));
        self.finished = true;
    }

    fn release(&mut self, state: FlightState<Arc<ChannelIndex>>) {
        let mut map = self
            .projections
            .channel_inflight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(&self.rev)
            .is_some_and(|f| Arc::ptr_eq(f, &self.flight))
        {
            map.remove(&self.rev);
        }
        drop(map);
        let _ = self.flight.tx.send(state);
    }
}

impl Drop for ChannelFlightGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.release(FlightState::Cancelled);
        }
    }
}

enum BuildOutcome {
    VerifiedOnly(Arc<Projection>, Option<i64>),
    Replaced(Arc<Projection>, Option<i64>),
    Uncached(Arc<Projection>),
}

fn graph_rev_raw(rev: Option<i64>) -> i64 {
    rev.unwrap_or(NO_GRAPH_REV)
}

fn channels_are_empty(ch: Option<&ChannelIndex>) -> bool {
    let Some(c) = ch else {
        return true;
    };
    let composite_empty = c
        .composite
        .as_deref()
        .is_none_or(|co| co.playbooks.is_empty());
    composite_empty && c.channels.iter().all(|ch| ch.items.is_empty())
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
            if g.active_builds.load(Ordering::Acquire) > 0 {
                continue;
            }
            let Ok(mut held) = g.held.try_write() else {
                continue;
            };
            held.sets.clear();
            if let Ok(mut cached) = g.channel_cache.try_write() {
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
    held: RwLock<Held>,
    tick: AtomicU64,
    inflight: std::sync::Mutex<HashMap<String, Arc<Flight<Arc<Projection>>>>>,
    active_builds: AtomicUsize,
    channel_cache: RwLock<Option<(i64, Arc<ChannelIndex>)>>,
    channel_inflight: std::sync::Mutex<HashMap<i64, Arc<Flight<Arc<ChannelIndex>>>>>,
    channel_specs: Vec<ChannelSpec>,
    composite_spec: Option<CompositeSchema>,
    busy: AtomicBool,
    bytes: AtomicU64,
    used: AtomicU64,
    budget: Arc<Budget>,
    vocab: Arc<Vocabulary>,
    stale: std::sync::Mutex<HashMap<String, Stale>>,
}

type Stale = HashMap<String, u64>;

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
            held: RwLock::default(),
            tick: AtomicU64::new(0),
            inflight: std::sync::Mutex::default(),
            active_builds: AtomicUsize::new(0),
            channel_cache: RwLock::new(None),
            channel_inflight: std::sync::Mutex::default(),
            channel_specs,
            composite_spec,
            busy: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            used: AtomicU64::new(0),
            budget,
            vocab,
            stale: std::sync::Mutex::default(),
        });
        own.budget.join(&own);
        own
    }

    fn next_tick(&self) -> u64 {
        self.tick.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub(crate) fn mark_stale(&self, ns: &str, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let tick = self.next_tick();
        self.stale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(ns.to_owned())
            .or_default()
            .extend(ids.into_iter().map(|id| (id, tick)));
    }

    fn stale(&self, ns: &str) -> Stale {
        let stale = self.stale.lock().unwrap_or_else(PoisonError::into_inner);
        stale.get(ns).cloned().unwrap_or_default()
    }

    fn settle(&self, ns: &str, seen: &Stale) {
        let mut stale = self.stale.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(left) = stale.get_mut(ns) {
            left.retain(|id, tick| seen.get(id) != Some(tick));
            if left.is_empty() {
                stale.remove(ns);
            }
        }
    }

    fn is_stale(&self, ns: &str) -> bool {
        let stale = self.stale.lock().unwrap_or_else(PoisonError::into_inner);
        stale.contains_key(ns)
    }

    fn take(&self, ns: &str, proj: Arc<Projection>) -> Projection {
        {
            let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
            let only_held_here = Arc::strong_count(&proj) == 2;
            if only_held_here
                && held
                    .sets
                    .get(ns)
                    .is_some_and(|e| Arc::ptr_eq(&e.proj, &proj))
            {
                held.sets.remove(ns);
            }
        }
        Arc::try_unwrap(proj).unwrap_or_else(|shared| shared.copy())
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
        let Some(rev) = graph_rev else {
            let built = Arc::new(
                ChannelIndex::build(storage, &self.channel_specs, self.composite_spec.as_ref())
                    .await?,
            );
            return Ok(Some(built));
        };
        loop {
            if let Some((cached_rev, idx)) = self
                .channel_cache
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                && *cached_rev == rev
            {
                return Ok(Some(Arc::clone(idx)));
            }
            let leader = {
                let mut map = self
                    .channel_inflight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(existing) = map.get(&rev) {
                    Err(Arc::clone(existing))
                } else {
                    if let Some((cached_rev, idx)) = self
                        .channel_cache
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                        && *cached_rev == rev
                    {
                        return Ok(Some(Arc::clone(idx)));
                    }
                    let flight = Flight::new();
                    map.insert(rev, Arc::clone(&flight));
                    Ok(ChannelFlightGuard {
                        projections: self,
                        rev,
                        flight,
                        finished: false,
                    })
                }
            };
            match leader {
                Err(existing) => match existing.wait().await {
                    FlightState::Ready(res) => return res.map(Some),
                    FlightState::Cancelled | FlightState::Pending => continue,
                },
                Ok(guard) => {
                    let res = ChannelIndex::build(
                        storage,
                        &self.channel_specs,
                        self.composite_spec.as_ref(),
                    )
                    .await
                    .map(Arc::new)
                    .map_err(Fault::from);
                    if let Ok(ref built) = res {
                        let mut cache = self
                            .channel_cache
                            .write()
                            .unwrap_or_else(PoisonError::into_inner);
                        if cache.as_ref().is_none_or(|(r, _)| *r <= rev) {
                            *cache = Some((rev, Arc::clone(built)));
                        }
                    }
                    guard.finish(res.clone());
                    return res.map(Some);
                }
            }
        }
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

    fn cached_fresh(
        &self,
        ns: &str,
        rev: Option<&str>,
        graph_rev: Option<i64>,
        meta: Option<&(AliasTable, Option<String>)>,
    ) -> Option<Arc<Projection>> {
        let rev = rev?;
        if self.is_stale(ns) {
            return None;
        }
        let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
        let entry = held.sets.get(ns)?;
        if let Some(g_rev) = graph_rev {
            let vgr = entry.verified_graph_rev.load(Ordering::Acquire);
            if vgr != NO_GRAPH_REV && vgr > g_rev {
                entry.used.store(self.next_tick(), Ordering::Relaxed);
                return Some(Arc::clone(&entry.proj));
            }
            if entry.proj.rev.as_deref() == Some(rev) && vgr == g_rev {
                entry.used.store(self.next_tick(), Ordering::Relaxed);
                return Some(Arc::clone(&entry.proj));
            }
            return None;
        }
        let (aliases, principal) = meta?;
        if entry.proj.rev.as_deref() == Some(rev)
            && entry.proj.aliases == *aliases
            && entry.proj.principal == *principal
            && !self.has_channel_work()
        {
            entry.used.store(self.next_tick(), Ordering::Relaxed);
            return Some(Arc::clone(&entry.proj));
        }
        None
    }

    fn flight_satisfies(
        &self,
        ns: &str,
        built: &Arc<Projection>,
        rev: Option<&str>,
        graph_rev: Option<i64>,
        meta: Option<&(AliasTable, Option<String>)>,
    ) -> bool {
        let Some(rev) = rev else {
            return true;
        };
        if self.is_stale(ns) {
            return false;
        }
        if let Some(g_rev) = graph_rev {
            if built.channel_rev.is_some_and(|c| c > g_rev) {
                return true;
            }
            if built.rev.as_deref() != Some(rev) {
                return false;
            }
            if built.channel_rev == Some(g_rev) {
                return true;
            }
            let held = self.held.read().unwrap_or_else(PoisonError::into_inner);
            return held.sets.get(ns).is_some_and(|e| {
                Arc::ptr_eq(&e.proj, built) && e.verified_graph_rev.load(Ordering::Acquire) >= g_rev
            });
        }
        if built.rev.as_deref() != Some(rev) {
            return false;
        }
        if let Some((aliases, principal)) = meta {
            return built.aliases == *aliases
                && built.principal == *principal
                && !self.has_channel_work();
        }
        !self.has_channel_work()
    }

    async fn fetch<S: StorageLike>(&self, storage: &S, ns: &str) -> Result<Arc<Projection>, Fault> {
        loop {
            let (rev, graph_rev) = storage.revisions().await?;
            let meta = if graph_rev.is_none() {
                Some(tokio::try_join!(
                    read_alias_table(storage, ns),
                    storage.principal_entity(),
                )?)
            } else {
                None
            };
            if let Some(p) = self.cached_fresh(ns, rev.as_deref(), graph_rev, meta.as_ref()) {
                return Ok(p);
            }
            let leader = {
                let mut map = self.inflight.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(existing) = map.get(ns) {
                    Err(Arc::clone(existing))
                } else {
                    if let Some(p) = self.cached_fresh(ns, rev.as_deref(), graph_rev, meta.as_ref())
                    {
                        return Ok(p);
                    }
                    let flight = Flight::new();
                    map.insert(ns.to_owned(), Arc::clone(&flight));
                    self.active_builds.fetch_add(1, Ordering::AcqRel);
                    Ok(ProjectionFlightGuard {
                        projections: self,
                        ns: ns.to_owned(),
                        flight,
                        finished: false,
                    })
                }
            };
            match leader {
                Err(existing) => match existing.wait().await {
                    FlightState::Ready(Ok(p)) => {
                        if self.flight_satisfies(ns, &p, rev.as_deref(), graph_rev, meta.as_ref()) {
                            return Ok(p);
                        }
                    }
                    FlightState::Ready(Err(fault)) => return Err(fault),
                    FlightState::Cancelled | FlightState::Pending => {}
                },
                Ok(guard) => {
                    let stale = self.stale(ns);
                    let built = self
                        .build_projection(storage, ns, rev, graph_rev, meta, &stale)
                        .await;
                    let res = match built {
                        Ok(outcome) => {
                            let p = self.commit_outcome(ns, outcome);
                            self.settle(ns, &stale);
                            Ok(p)
                        }
                        Err(fault) => Err(fault),
                    };
                    guard.finish(res.clone());
                    if res.is_ok() {
                        self.budget.trim(self);
                    }
                    return res;
                }
            }
        }
    }

    fn commit_outcome(&self, ns: &str, outcome: BuildOutcome) -> Arc<Projection> {
        let tick = self.next_tick();
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        let p = match outcome {
            BuildOutcome::VerifiedOnly(p, graph_rev) => {
                if let Some(entry) = held.sets.get(ns)
                    && Arc::ptr_eq(&entry.proj, &p)
                {
                    entry
                        .verified_graph_rev
                        .store(graph_rev_raw(graph_rev), Ordering::Release);
                    entry.used.store(tick, Ordering::Relaxed);
                } else {
                    self.insert_held(&mut held, ns, Arc::clone(&p), graph_rev, tick);
                }
                p
            }
            BuildOutcome::Replaced(p, graph_rev) => {
                self.insert_held(&mut held, ns, Arc::clone(&p), graph_rev, tick);
                p
            }
            BuildOutcome::Uncached(p) => {
                held.sets.remove(ns);
                p
            }
        };
        let bytes = held.sets.values().map(|e| e.proj.bytes).sum();
        drop(held);
        self.bytes.store(bytes, Ordering::Release);
        p
    }

    fn insert_held(
        &self,
        held: &mut Held,
        ns: &str,
        proj: Arc<Projection>,
        graph_rev: Option<i64>,
        tick: u64,
    ) {
        if !held.sets.contains_key(ns)
            && held.sets.len() >= HELD_MAX
            && let Some(old) = held
                .sets
                .iter()
                .min_by_key(|(_, e)| e.used.load(Ordering::Acquire))
                .map(|(k, _)| k.clone())
        {
            held.sets.remove(&old);
        }
        held.sets.insert(
            ns.to_owned(),
            Entry {
                used: AtomicU64::new(tick),
                verified_graph_rev: AtomicI64::new(graph_rev_raw(graph_rev)),
                proj,
            },
        );
    }

    async fn build_projection<S: StorageLike>(
        &self,
        storage: &S,
        ns: &str,
        rev: Option<String>,
        graph_rev: Option<i64>,
        prefetched_meta: Option<(AliasTable, Option<String>)>,
        stale: &Stale,
    ) -> Result<BuildOutcome, Fault> {
        let prev = self
            .held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .sets
            .get(ns)
            .map(|e| Arc::clone(&e.proj));
        let (aliases, principal) = match prefetched_meta {
            Some(pair) => pair,
            None => tokio::try_join!(read_alias_table(storage, ns), storage.principal_entity())?,
        };
        let verified = prev.as_ref().is_some_and(|p| {
            rev.is_some()
                && stale.is_empty()
                && p.rev == rev
                && p.aliases == aliases
                && p.principal == principal
        });
        if verified && let Some(existing) = prev {
            if !self.has_channel_work() {
                return Ok(BuildOutcome::VerifiedOnly(existing, graph_rev));
            }
            let channels = self.channels_at(storage, graph_rev).await?;
            let unchanged = match (&existing.channels, &channels) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            } || (channels_are_empty(existing.channels.as_deref())
                && channels_are_empty(channels.as_deref()));
            if unchanged {
                return Ok(BuildOutcome::VerifiedOnly(existing, graph_rev));
            }
            let mut updated = self.take(ns, existing);
            updated.channel_rev = graph_rev;
            updated.channels = channels;
            updated.bytes = weigh(&updated);
            return Ok(BuildOutcome::Replaced(Arc::new(updated), graph_rev));
        }
        let changes = prev.as_ref().and_then(|p| {
            let (from, to) = (p.rev.as_deref()?, rev.as_deref()?);
            (p.aliases == aliases)
                .then(|| storage.memory_changes(from, to))
                .flatten()
        });
        let (mut p, channels) = match (prev, changes) {
            (Some(prev), Some(mut ids)) => {
                let known: HashSet<String> = ids.iter().cloned().collect();
                ids.extend(stale.keys().filter(|id| !known.contains(*id)).cloned());
                let (mut p, channels) = tokio::try_join!(
                    self.patched(storage, ns, prev, ids),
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
                let (snap, aliases, bm25, admission, facts, live) =
                    tokio::task::spawn_blocking(move || {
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
                        admission: Arc::new(admission),
                        facts,
                        live,
                        channels: None,
                        bytes: 0,
                        entities: Arc::new(OnceLock::new()),
                        scope: Arc::new(OnceLock::new()),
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
            return Ok(BuildOutcome::Uncached(p));
        }
        Ok(BuildOutcome::Replaced(p, graph_rev))
    }

    async fn patched<S: StorageLike>(
        &self,
        storage: &S,
        ns: &str,
        prev: Arc<Projection>,
        ids: Vec<String>,
    ) -> Result<Projection, Fault> {
        if ids.is_empty() {
            return Ok(self.take(ns, prev));
        }
        let in_read = |n: &str| n == ns;
        let fresh: Vec<MemoryFile> = storage
            .memories_by_ids(&ids)
            .await?
            .into_iter()
            .filter(|f| in_read(namespace_of(f)))
            .collect();
        let fresh_facts: Vec<Arc<GraphFacts>> = storage
            .graph_facts_by_ids(&ids)
            .await?
            .unwrap_or_else(|| fresh.iter().filter_map(graph_facts).collect())
            .into_iter()
            .filter(|f| in_read(&f.namespace))
            .map(Arc::new)
            .collect();
        let mut p = self.take(ns, prev);
        let vocab = self.vocab.clone();
        tokio::task::spawn_blocking(move || {
            patch(&mut p, &ids, fresh, fresh_facts, &vocab);
            p
        })
        .await
        .map_err(|e| Fault::internal(e.to_string()))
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
        let held = self
            .held
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .sets
            .contains_key(namespace);
        if held {
            self.fetch(storage, namespace).await?;
        }
        Ok(())
    }

    pub(crate) async fn evict_namespace(&self, namespace: &str) {
        let bytes = {
            let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
            held.sets.remove(namespace);
            held.sets.values().map(|e| e.proj.bytes).sum()
        };
        self.bytes.store(bytes, Ordering::Release);
        *self
            .channel_cache
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
}

fn weigh(p: &Projection) -> u64 {
    let held = p.snap.memories(&p.ns);
    let content: usize = held.iter().map(|f| f.content.len()).sum();
    let records = held.len() * (RECORD_BYTES + ADMISSION_BYTES) + content * CONTENT_FACTOR;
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

type Versions = Arc<HashMap<String, String>>;
type Refreshed = (MapSource, Option<Versions>, Vec<Arc<GraphFacts>>);

async fn full<S: StorageLike>(
    storage: &S,
    ns: &str,
    versions: Option<Versions>,
) -> Result<Refreshed, Fault> {
    let (snap, stored) = tokio::try_join!(snapshot(storage, ns), storage.graph_facts(ns))?;
    let facts = stored.unwrap_or_else(|| source_facts(&snap, ns));
    Ok((snap, versions, facts.into_iter().map(Arc::new).collect()))
}

async fn refreshed<S: StorageLike>(
    storage: &S,
    ns: &str,
    prev: Option<Arc<Projection>>,
) -> Result<Refreshed, Fault> {
    let Some(scan) = storage.memory_versions(ns).await? else {
        return full(storage, ns, None).await;
    };
    let now: Versions = Arc::new(scan.into_iter().collect());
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
    if is_large(changed.len(), now.len()) {
        return full(storage, ns, Some(now)).await;
    }
    let fresh = storage.memories_by_ids(&changed).await?;
    let fresh_facts = storage
        .graph_facts_by_ids(&changed)
        .await?
        .unwrap_or_else(|| fresh.iter().filter_map(graph_facts).collect());
    let kept = |id: &str| now.get(id).is_some_and(|v| seen.get(id) == Some(v));
    let in_read = |n: &str| n == ns;
    let mut files: Vec<Arc<MemoryFile>> = old
        .into_files()
        .into_iter()
        .filter(|f| f.frontmatter.id().is_some_and(kept))
        .collect();
    files.extend(
        fresh
            .into_iter()
            .filter(|f| in_read(namespace_of(f)))
            .map(Arc::new),
    );
    files.sort_by(|a, b| {
        namespace_of(a)
            .cmp(namespace_of(b))
            .then_with(|| a.frontmatter.id().cmp(&b.frontmatter.id()))
    });
    let mut snap = MapSource::new();
    for f in files {
        snap.push(f);
    }
    let mut facts: Vec<Arc<GraphFacts>> = old_facts.into_iter().filter(|f| kept(&f.id)).collect();
    facts.extend(
        fresh_facts
            .into_iter()
            .filter(|f| in_read(&f.namespace))
            .map(Arc::new),
    );
    Ok((snap, Some(now), facts))
}

fn is_large(changed: usize, held: usize) -> bool {
    changed * 4 > held
}

fn only_counters_differ(old: &MemoryFile, fresh: &MemoryFile) -> bool {
    let bare = |f: &MemoryFile| {
        let mut fm = f.frontmatter.clone();
        for key in COUNTERS {
            fm.remove(key);
        }
        fm
    };
    old.content == fresh.content && bare(old) == bare(fresh)
}

fn patch(
    p: &mut Projection,
    ids: &[String],
    fresh: Vec<MemoryFile>,
    fresh_facts: Vec<Arc<GraphFacts>>,
    vocab: &Vocabulary,
) {
    let counters_only = fresh.len() == ids.len()
        && fresh.iter().all(|f| {
            f.frontmatter
                .id()
                .and_then(|id| p.snap.get(id))
                .is_some_and(|old| only_counters_differ(old, f))
        });
    if counters_only {
        for f in fresh {
            p.snap.replace(f);
        }
        return;
    }
    let gone: HashSet<String> = ids.iter().cloned().collect();
    let old = p.snap.patch(&gone, fresh);
    let new: Vec<&MemoryFile> = ids.iter().filter_map(|id| p.snap.get(id)).collect();
    let bm25 = Arc::make_mut(&mut p.bm25);
    let admission = Arc::make_mut(&mut p.admission);
    for f in &old {
        let id = f.frontmatter.id().unwrap_or_default();
        admission.remove(id);
        if bm25.contains(id) {
            bm25.remove(id, &f.content);
        }
    }
    for f in &new {
        admission.put(f);
        if is_indexable(&f.frontmatter) {
            bm25.add(f.frontmatter.id().unwrap_or_default(), &f.content);
        }
    }
    if bm25.dead() > bm25.size() / 4 {
        *bm25 = bm25_of(&p.snap, &p.ns);
    }
    let now: Vec<Arc<GraphFacts>> = live_facts(&fresh_facts, &p.ns)
        .into_iter()
        .cloned()
        .collect();
    p.facts.retain(|f| !gone.contains(&f.id));
    p.facts.extend(fresh_facts);
    let nodes = p.live.patch(ids, now);
    if nodes.is_none() {
        p.live = LiveGraph::build(live_facts(&p.facts, &p.ns), Some(&p.aliases), vocab);
    }
    let rebuild = is_large(ids.len(), p.snap.memories(&p.ns).len())
        || old
            .iter()
            .map(Arc::as_ref)
            .chain(new.iter().copied())
            .any(touches_archive);
    let Some(nodes) = nodes.filter(|_| !rebuild) else {
        p.entities = Arc::new(OnceLock::new());
        p.scope = Arc::new(OnceLock::new());
        return;
    };
    if let Some(entities) = Arc::make_mut(&mut p.entities).get_mut() {
        let resolve = |reference: &str| p.aliases.resolve(reference);
        for f in &old {
            entities.remove(f, &resolve);
        }
        for f in &new {
            entities.add(f, &resolve);
        }
    }
    if let Some(scope) = Arc::make_mut(&mut p.scope).get_mut() {
        let aliases = Some(&p.aliases);
        for f in &old {
            scope.shift_memory(f, aliases, -1);
        }
        for f in &new {
            scope.shift_memory(f, aliases, 1);
        }
        for (id, before) in &nodes {
            if let Some(node) = before {
                scope.shift_node(node, aliases, -1);
            }
            if let Some(node) = p.live.view().nodes.get(id) {
                scope.shift_node(node, aliases, 1);
            }
        }
    }
}

type Built = (
    MapSource,
    AliasTable,
    Bm25Index,
    AdmissionTable,
    Vec<Arc<GraphFacts>>,
    LiveGraph,
);

fn build(
    snap: MapSource,
    aliases: AliasTable,
    facts: Vec<Arc<GraphFacts>>,
    ns: &str,
    vocab: &Vocabulary,
) -> Built {
    let (bm25, admission, live) = std::thread::scope(|s| {
        let h = s.spawn(|| bm25_of(&snap, ns));
        let admission = AdmissionTable::build(&snap.memories(ns));
        let live = LiveGraph::build(live_facts(&facts, ns), Some(&aliases), vocab);
        (
            h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
            admission,
            live,
        )
    });
    (snap, aliases, bm25, admission, facts, live)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use crate::core::entity_alias::{AliasEntry, Verdict};
    use crate::core::types::{MemoryFrontmatter, MemoryWrite};
    use crate::store::port::{LockedWork, MemoryPatch, StorageLike, StoreError, UsageField};
    use crate::store::postgres::PostgresStorage;
    use tokio::sync::{Notify, watch};

    use super::admission_tests::{Dice, ENTITIES, projection, random_file};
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
        let held = g.held.read().unwrap_or_else(PoisonError::into_inner);
        held.sets.values().map(|e| e.proj.clone()).collect()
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
        assert!(a.active_builds.load(Ordering::Acquire) > 0);
        assert!(a.held.try_read().is_ok());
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

    async fn two_memories() -> (crate::store::testing::TempDir, PostgresStorage) {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        for (id, content) in [("mem-000000a1", "alpha"), ("mem-000000a2", "beta")] {
            ok(st.write_memory(mem(id, "team", content, "svc")).await);
        }
        (dir, st)
    }

    async fn report(p: &Projections, st: &PostgresStorage, id: &str) {
        let ids = vec![id.to_owned()];
        ok(st.bump_usage(&ids, UsageField::Used).await);
        p.mark_stale("team", ids);
    }

    fn used(p: &Projection, id: &str) -> Option<i64> {
        let file = p.snap.get_memory_by_id(id)?;
        file.frontmatter.get("usage")?.get("used")?.as_i64()
    }

    #[tokio::test]
    async fn a_usage_report_updates_the_memory_and_keeps_the_indexes() {
        let (_dir, st) = two_memories().await;
        let p = graph(&roomy());
        let before = proj(&p, &st).await;
        report(&p, &st, "mem-000000a1").await;
        let after = proj(&p, &st).await;
        assert_eq!(used(&before, "mem-000000a1"), None);
        assert_eq!(used(&after, "mem-000000a1"), Some(1));
        assert_eq!(used(&after, "mem-000000a2"), None);
        assert!(Arc::ptr_eq(&before.bm25, &after.bm25));
        assert!(Arc::ptr_eq(&before.entities, &after.entities));
        assert!(Arc::ptr_eq(&after, &proj(&p, &st).await));
    }

    #[tokio::test]
    async fn a_save_and_a_usage_report_reach_the_same_refresh() {
        let (_dir, st) = two_memories().await;
        let p = graph(&roomy());
        proj(&p, &st).await;
        report(&p, &st, "mem-000000a1").await;
        ok(st
            .write_memory(mem("mem-000000a3", "team", "gamma", "svc"))
            .await);
        let after = proj(&p, &st).await;
        assert_eq!(used(&after, "mem-000000a1"), Some(1));
        assert!(has(&after, "mem-000000a3"));
        assert_eq!(after.bm25.size(), 3);
    }

    #[tokio::test]
    async fn a_save_changes_the_held_graph_in_place_unless_someone_reads_it() {
        let (_dir, st) = two_memories().await;
        let p = graph(&roomy());
        let held = Arc::as_ptr(&proj(&p, &st).await.bm25);
        ok(st
            .write_memory(mem("mem-000000a3", "team", "gamma", "svc"))
            .await);
        let reader = proj(&p, &st).await;
        assert_eq!(Arc::as_ptr(&reader.bm25), held);
        ok(st
            .write_memory(mem("mem-000000a4", "team", "delta", "svc"))
            .await);
        let after = proj(&p, &st).await;
        assert!(has(&after, "mem-000000a4"));
        assert!(!has(&reader, "mem-000000a4"));
        assert_eq!((reader.bm25.size(), after.bm25.size()), (3, 4));
    }

    #[test]
    fn a_report_made_during_a_refresh_is_kept_for_the_next_one() {
        let p = graph(&roomy());
        p.mark_stale("team", vec!["a".to_owned(), "b".to_owned()]);
        let seen = p.stale("team");
        p.mark_stale("team", vec!["a".to_owned()]);
        p.settle("team", &seen);
        assert_eq!(p.stale("team").into_keys().collect::<Vec<_>>(), ["a"]);
        p.settle("team", &p.stale("team"));
        assert!(!p.is_stale("team"));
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
        tokio::time::timeout(LIMIT, async {
            while a.busy.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("spawn_refresh did not finish"));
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
        assert!(Arc::ptr_eq(
            &empty,
            &p.held.read().unwrap_or_else(PoisonError::into_inner).sets[&empty.ns].proj
        ));
        p.refresh(&st, "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let held = p.held.read().unwrap_or_else(PoisonError::into_inner).sets[&empty.ns]
            .proj
            .clone();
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
        let held = p.facts.iter().map(|f| GraphFacts::clone(f)).collect();
        assert_eq!(by_id(held), by_id(stored));
        let want_scope = ScopeIndex::from_corpus(&full, ns, Some(&derived), Some(&aliases));
        let (_, _, bm25, _, _, _) = build(full, aliases, Vec::new(), ns, &vocab());
        assert_eq!(p.bm25.size(), bm25.size());
        for q in ["note svc", "rewritten", "brand new", "svc-3"] {
            assert_eq!(p.bm25.search(q, 100), bm25.search(q, 100), "{q}");
        }
        assert_eq!(p.graph(), &derived);
        assert_eq!(p.scope_index(), &want_scope);
        admission_tests::agrees_with_the_rules(p, &mut admission_tests::Seen::new());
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

    #[tokio::test]
    async fn after_every_stored_change_each_index_equals_a_full_read() {
        let dir = temp_dir("memory-projection-");
        let st = dir.storage();
        let p = graph(&roomy());
        let mut dice = Dice(0x5eed);
        let mut held: Vec<String> = Vec::new();
        let mut in_place = 0;
        for step in 0..200 {
            let before = kept(&p)
                .await
                .first()
                .map(|p| (Arc::as_ptr(&p.entities), Arc::as_ptr(&p.scope)));
            let at = dice.below(held.len().max(1));
            let kind = if held.len() < 20 { 9 } else { dice.below(14) };
            match kind {
                0 => {
                    let merge = AliasEntry {
                        from: dice.pick(&ENTITIES).to_owned(),
                        to: dice.pick(&ENTITIES).to_owned(),
                        verdict: Verdict::Same,
                        at: AT.to_owned(),
                        reason: None,
                    };
                    ok(st
                        .add_node(crate::store::testing::alias_node("team", &merge))
                        .await);
                }
                1 => assert!(ok(st.erase_node(&held.swap_remove(at)).await)),
                2..=5 => {
                    let (key, val) = [
                        ("status", "forgotten"),
                        ("status", "archived"),
                        ("entityRef", dice.pick(&ENTITIES)),
                        ("workspace", dice.pick(&["atlas", "orbit", "nebula"])),
                    ][kind - 2];
                    let mut patch = MemoryPatch::new();
                    patch.set(key, val);
                    ok(st.update_memory(&held[at], &patch, &[]).await);
                }
                _ => {
                    for _ in 0..=dice.below(3) {
                        let id = format!("mem-{:04x}{:04x}", dice.below(0xffff), held.len());
                        let file = random_file(&mut dice, &id);
                        ok(st
                            .write_memory(MemoryWrite {
                                frontmatter: file.frontmatter,
                                content: file.content,
                            })
                            .await);
                        held.push(id);
                    }
                }
            }
            let got = proj(&p, &st).await;
            let full = snapshot(&st, "team")
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let aliases = read_alias_table(&st, "team")
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            patch_tests::same_indexes(
                &got,
                &projection(full, aliases),
                &format!("step {step}, kind {kind}"),
            );
            in_place +=
                usize::from(before == Some((Arc::as_ptr(&got.entities), Arc::as_ptr(&got.scope))));
        }
        assert!(in_place > 80, "{in_place} of 200 steps were made in place");
    }

    struct SlowRevisions {
        inner: PostgresStorage,
        revisions_delay: Duration,
        read_delay: Duration,
        reads: AtomicUsize,
    }

    impl SlowRevisions {
        fn new(
            inner: PostgresStorage,
            revisions_delay: Duration,
            read_delay: Duration,
        ) -> Arc<Self> {
            Arc::new(Self {
                inner,
                revisions_delay,
                read_delay,
                reads: AtomicUsize::new(0),
            })
        }
    }

    impl StorageLike for SlowRevisions {
        async fn aliases(&self, ns: &str) -> Result<Vec<AliasEntry>, StoreError> {
            self.inner.aliases(ns).await
        }
        async fn principal_entity(&self) -> Result<Option<String>, StoreError> {
            self.inner.principal_entity().await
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
            self.reads.fetch_add(1, Ordering::AcqRel);
            if !self.read_delay.is_zero() {
                tokio::time::sleep(self.read_delay).await;
            }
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
        async fn graph_revision(&self) -> Result<Option<i64>, StoreError> {
            self.inner.graph_revision().await
        }
        async fn revisions(&self) -> Result<(Option<String>, Option<i64>), StoreError> {
            if !self.revisions_delay.is_zero() {
                tokio::time::sleep(self.revisions_delay).await;
            }
            self.inner.revisions().await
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
    async fn concurrent_gets_on_fresh_projection_do_not_serialize_and_stale_rebuilds_are_single_flighted()
     {
        let dir = temp_dir("memory-projection-concurrent-");
        let slow = SlowRevisions::new(
            dir.storage(),
            Duration::from_millis(50),
            Duration::from_millis(80),
        );
        ok(slow
            .inner
            .write_memory(mem("mem-000000a1", "team", "alpha", "svc"))
            .await);
        let p = graph(&roomy());
        let first = p
            .get(&*slow, "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(slow.reads.load(Ordering::Acquire), 1);

        let k = 8usize;
        let fresh_started = std::time::Instant::now();
        let mut set = tokio::task::JoinSet::new();
        for _ in 0..k {
            let (p, slow) = (Arc::clone(&p), Arc::clone(&slow));
            set.spawn(async move { p.get(&*slow, "team").await });
        }
        let mut fresh_got = Vec::with_capacity(k);
        while let Some(res) = set.join_next().await {
            fresh_got.push(
                res.unwrap_or_else(|e| panic!("{e}"))
                    .unwrap_or_else(|e| panic!("{e}")),
            );
        }
        let fresh_elapsed = fresh_started.elapsed();
        for got in &fresh_got {
            assert!(Arc::ptr_eq(&first, got));
            assert_eq!(got.rev, first.rev);
        }
        assert_eq!(slow.reads.load(Ordering::Acquire), 1);
        assert!(
            fresh_elapsed < Duration::from_millis(300),
            "fresh concurrent gets serialized: {fresh_elapsed:?}"
        );

        slow.reads.store(0, Ordering::Release);
        ok(slow
            .inner
            .write_memory(mem("mem-000000a2", "team", "beta", "svc"))
            .await);
        let stale_started = std::time::Instant::now();
        let mut set2 = tokio::task::JoinSet::new();
        for _ in 0..k {
            let (p, slow) = (Arc::clone(&p), Arc::clone(&slow));
            set2.spawn(async move { p.get(&*slow, "team").await });
        }
        let mut stale_got = Vec::with_capacity(k);
        while let Some(res) = set2.join_next().await {
            stale_got.push(
                res.unwrap_or_else(|e| panic!("{e}"))
                    .unwrap_or_else(|e| panic!("{e}")),
            );
        }
        let stale_elapsed = stale_started.elapsed();
        let rebuilt = &stale_got[0];
        assert!(has(rebuilt, "mem-000000a2"));
        assert!(!Arc::ptr_eq(&first, rebuilt));
        for got in &stale_got[1..] {
            assert!(Arc::ptr_eq(rebuilt, got));
            assert_eq!(got.rev, rebuilt.rev);
        }
        assert_eq!(
            slow.reads.load(Ordering::Acquire),
            1,
            "concurrent stale gets should share a single rebuild"
        );
        assert!(
            stale_elapsed < Duration::from_millis(450),
            "stale concurrent gets serialized rebuilds: {stale_elapsed:?}"
        );

        slow.reads.store(0, Ordering::Release);
        ok(slow
            .inner
            .add_node(crate::core::graph::types::Node {
                id: "turn-non-mem-1".to_owned(),
                kind: "turn".to_owned(),
                properties: serde_json::Map::new(),
                content: None,
                valid_at: Some(AT.to_owned()),
                invalid_at: None,
                provenance: serde_json::Map::new(),
            })
            .await);
        let after_turn = p
            .get(&*slow, "team")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(Arc::ptr_eq(rebuilt, &after_turn));
        assert_eq!(slow.reads.load(Ordering::Acquire), 0);
    }
}
