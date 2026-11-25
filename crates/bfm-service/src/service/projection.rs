//! The read projection kept warm per namespace: entity index, aliases and graph facts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use bfm_core::entity_alias::AliasTable;
use bfm_core::entity_recall::EntityIndex;
use bfm_core::graph::build::{GraphFacts, graph_facts};
use bfm_core::graph::live::LiveGraph;
use bfm_core::graph::store::{live_facts, source_facts};
use bfm_core::graph::traverse::GraphView;
use bfm_core::namespaces::{namespace_set, namespace_set_key};
use bfm_core::search::bm25::Bm25Index;
use bfm_core::source::{MapSource, MemorySource};
use bfm_core::types::MemoryFile;
use bfm_core::vocab::Vocabulary;
use bfm_store::port::StorageLike;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::entity_alias::read_alias_table_for_namespaces;
use crate::fault::Fault;

use bfm_core::temporal::is_indexable;

use super::vectors::{bm25_of, snapshot};

const HELD_MAX: usize = 8;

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

pub struct Projections {
    held: Mutex<Held>,
    busy: AtomicBool,
    vocab: Arc<Vocabulary>,
}

impl Projections {
    #[must_use]
    pub fn new(vocab: Arc<Vocabulary>) -> Self {
        Self {
            held: Mutex::default(),
            busy: AtomicBool::new(false),
            vocab,
        }
    }

    pub async fn get<S: StorageLike>(
        &self,
        storage: &S,
        data_dir: &Path,
        read: &[String],
    ) -> Result<Arc<Projection>, Fault> {
        let set = namespace_set(read);
        let key = namespace_set_key(&set);
        let mut held = self.held.lock().await;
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
        let p = match (prev, changes) {
            (Some(prev), Some(ids)) => {
                let mut p = patched(storage, read, prev, &ids, self.vocab.clone()).await?;
                p.rev = rev;
                Arc::new(p)
            }
            (prev, _) => {
                let (snap, versions, facts) = refreshed(storage, read, prev).await?;
                let vocab = self.vocab.clone();
                let (snap, aliases, bm25, facts, live) =
                    tokio::task::spawn_blocking(move || build(snap, aliases, facts, &set, &vocab))
                        .await
                        .map_err(|e| Fault::internal(e.to_string()))?;
                Arc::new(Projection {
                    rev,
                    key: key.clone(),
                    read: read.to_vec(),
                    snap,
                    versions,
                    aliases,
                    bm25: Arc::new(bm25),
                    facts,
                    live,
                    entities: OnceLock::new(),
                })
            }
        };
        let kind = [("kind", kind)];
        bfm_core::metrics::add("bfm_projection_builds_total", &kind, 1.0);
        bfm_core::metrics::observe(
            "bfm_projection_build_duration_seconds",
            &kind,
            built.elapsed().as_secs_f64(),
        );
        let n: usize = read.iter().map(|ns| p.snap.memories(ns).len()).sum();
        bfm_core::metrics::set("bfm_memories", &[], n as f64);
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
            self.get(storage, data_dir, &read).await?;
        }
        Ok(())
    }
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

    use bfm_core::entity_alias::{AliasEntry, Verdict};
    use bfm_core::types::{MemoryFrontmatter, MemoryWrite};
    use bfm_store::port::{MemoryPatch, StorageLike, StoreError};
    use bfm_store::postgres::PostgresStorage;

    use super::*;
    use crate::entity_alias::append_alias_entries;
    use crate::test_support::temp_dir;

    const AT: &str = "2026-06-01T00:00:00.000Z";

    fn vocab() -> Arc<Vocabulary> {
        Arc::new(
            crate::profile::compile(&crate::profile::Vocabulary::default())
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
        let p = Projections::new(vocab());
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
        let p = Projections::new(vocab());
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
        let p = Projections::new(vocab());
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
            bfm_core::graph::store::GraphStore::new(&full, Some(aliases.clone()), &vocab())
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
        let Some(url) = bfm_core::compat::env_var("BFM_TEST_DATABASE_URL") else {
            eprintln!("PostgreSQL projection test skipped: BFM_TEST_DATABASE_URL is unset");
            return;
        };
        let schema = format!("test_projection_{}", uuid::Uuid::new_v4().simple());
        let store =
            bfm_store::postgres::open_postgres_storage(bfm_store::postgres::PostgresOptions {
                url: url.clone(),
                schema: Some(schema.clone()),
                cache: None,
                pool_max: None,
            })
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
        let p = Projections::new(vocab());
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
