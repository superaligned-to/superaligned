//! The stored graph against its oracle. A seeded run of writes, patches,
//! moves, purges and use-counter bumps goes through a store; after every step
//! the graph rows it keeps must equal the facts derived from its records, and
//! the live and past views assembled from them must equal `build_view` over
//! the records.

use std::path::Path;
use std::sync::Arc;

use bfm_engine::core::graph::build::GraphFacts;
use bfm_engine::core::graph::store::{
    build_view, corpus_as_of, facts_as_of, facts_view, live_corpus, live_facts, source_facts,
};
use bfm_engine::core::json::num;
use bfm_engine::core::search::bm25::Bm25Index;
use bfm_engine::core::source::MapSource;
use bfm_engine::core::source::MemorySource;
use bfm_engine::core::temporal::is_indexable;
use bfm_engine::core::types::{MemoryFrontmatter, MemoryWrite};
use bfm_engine::service::service::projection::{Budget, Projections};
use bfm_engine::store::port::{MemoryPatch, StorageLike};
use serde_json::Value;

const NAMESPACES: [&str; 2] = ["alpha", "beta"];
const IDS: u64 = 14;
const ENTITIES: [&str; 5] = ["Acme", "  acme ", "project:x", "person:ann", "Globex"];
const KINDS: [&str; 5] = [
    "supports",
    "contradicts",
    "elaborates",
    "corrects",
    "unknown",
];
const STATUSES: [&str; 4] = ["active", "superseded", "archived", "forgotten"];
const AS_OF_MS: f64 = 1_772_582_400_000.0;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }

    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }

    fn id(&mut self) -> String {
        format!("m{}", self.below(IDS))
    }
}

fn graph_fields(rng: &mut Rng) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    if rng.chance(70) {
        out.push(("entityRef", Value::from(rng.pick(&ENTITIES))));
    }
    if rng.chance(50) {
        out.push(("threadId", Value::from(rng.pick(&["t1", "t2", " "]))));
    }
    if rng.chance(50) {
        let n = rng.below(3);
        let links = (0..n)
            .map(|_| {
                Value::Object(
                    vec![
                        ("kind".to_owned(), Value::from(rng.pick(&KINDS))),
                        ("targetId".to_owned(), Value::from(rng.id())),
                    ]
                    .into_iter()
                    .collect(),
                )
            })
            .collect();
        out.push(("links", Value::Array(links)));
    }
    if rng.chance(30) {
        out.push(("supersededBy", Value::from(rng.id())));
    }
    if rng.chance(40) {
        out.push(("status", Value::from(rng.pick(&STATUSES))));
    }
    if rng.chance(50) {
        let score = rng.below(100) as f64 / 100.0;
        out.push((
            "importance",
            Value::Object(vec![("score".to_owned(), num(score))].into_iter().collect()),
        ));
    }
    if rng.chance(30) {
        out.push(("confidence", num(rng.below(10) as f64 / 10.0)));
    }
    if rng.chance(30) {
        out.push(("valid_at", Value::from("2026-02-01T00:00:00.000Z")));
    }
    if rng.chance(20) {
        out.push(("invalid_at", Value::from("2026-05-01T00:00:00.000Z")));
    }
    out
}

fn created(rng: &mut Rng) -> String {
    format!("2026-03-0{}T00:00:0{}.000Z", 1 + rng.below(6), rng.below(3))
}

fn fresh(rng: &mut Rng, id: &str, ns: &str) -> MemoryFrontmatter {
    let at = created(rng);
    let mut fm = MemoryFrontmatter::new(id, "fact", &at, &at, "test", ns);
    for (k, v) in graph_fields(rng) {
        fm.set(k, v);
    }
    fm
}

fn by_id(mut facts: Vec<GraphFacts>) -> Vec<GraphFacts> {
    facts.sort_by(|a, b| a.id.cmp(&b.id));
    facts
}

async fn check<S: StorageLike>(storage: &S, step: &str) {
    let set: Vec<String> = NAMESPACES.iter().map(|ns| (*ns).to_owned()).collect();
    let mut source = MapSource::new();
    for ns in &set {
        for f in storage
            .read_all_memories(Some(ns))
            .await
            .unwrap_or_else(|e| panic!("{step}: {e}"))
        {
            source.push(f);
        }
    }
    let derived = source_facts(&source, &set);
    let facts = match storage
        .graph_facts(&set)
        .await
        .unwrap_or_else(|e| panic!("{step}: {e}"))
    {
        Some(stored) => {
            assert_eq!(by_id(stored.clone()), by_id(derived), "{step}: stored rows");
            stored
        }
        None => derived,
    };
    for one in &set {
        let one = std::slice::from_ref(one);
        let ids: Vec<String> = facts
            .iter()
            .filter(|f| one.contains(&f.namespace))
            .map(|f| f.id.clone())
            .collect();
        if let Some(stored) = storage
            .graph_facts_by_ids(&ids)
            .await
            .unwrap_or_else(|e| panic!("{step}: {e}"))
        {
            let want: Vec<GraphFacts> = facts
                .iter()
                .filter(|f| one.contains(&f.namespace))
                .cloned()
                .collect();
            assert_eq!(by_id(stored), by_id(want), "{step}: rows by id");
        }
    }
    assert_eq!(
        facts_view(&live_facts(&facts, &set), None, &crate::vocab()),
        build_view(&live_corpus(&source, &set), None, &crate::vocab()),
        "{step}: live view"
    );
    assert_eq!(
        facts_view(&facts_as_of(&facts, &set, AS_OF_MS), None, &crate::vocab()),
        build_view(
            &corpus_as_of(&source, &set, AS_OF_MS),
            None,
            &crate::vocab()
        ),
        "{step}: past view"
    );
}

fn projections() -> Arc<Projections> {
    let budget = Arc::new(Budget::megabytes(4096));
    Projections::new("default", Arc::new(crate::vocab()), budget)
}

/// A projection held across steps and refreshed from what changed must equal
/// one built from scratch: the same records, the same BM25 ranking, the same
/// graph.
async fn check_projection<S: StorageLike>(storage: &S, held: &Projections, dir: &Path, step: &str) {
    let set: Vec<String> = NAMESPACES.iter().map(|ns| (*ns).to_owned()).collect();
    let fresh = projections();
    let (got, want) = (
        held.get(storage, dir, &set).await,
        fresh.get(storage, dir, &set).await,
    );
    let (got, want) = (
        got.unwrap_or_else(|e| panic!("{step}: {e}")),
        want.unwrap_or_else(|e| panic!("{step}: {e}")),
    );
    let unused = |files: &[bfm_engine::core::types::MemoryFile]| -> Vec<bfm_engine::core::types::MemoryFile> {
        files
            .iter()
            .cloned()
            .map(|mut f| {
                f.frontmatter.remove("accessCount");
                f.frontmatter.remove("lastAccessed");
                f
            })
            .collect()
    };
    for ns in &set {
        assert_eq!(
            unused(&got.snap.memories(ns)),
            unused(&want.snap.memories(ns)),
            "{step}: records in {ns}"
        );
    }
    let docs: Vec<(String, String)> = set
        .iter()
        .flat_map(|ns| want.snap.memories(ns).into_owned())
        .filter(|m| is_indexable(&m.frontmatter))
        .map(|m| (m.frontmatter.id().unwrap_or_default().to_owned(), m.content))
        .collect();
    let mut bm25 = Bm25Index::new();
    bm25.replace(&docs);
    assert_eq!(got.bm25.size(), bm25.size(), "{step}: bm25 size");
    for q in ["content", "content 3", "content 17 content", "nothing"] {
        assert_eq!(
            got.bm25.search(q, 50),
            bm25.search(q, 50),
            "{step}: bm25 {q}"
        );
    }
    assert_eq!(got.graph(), want.graph(), "{step}: graph view");
}

/// Runs `steps` seeded operations through `storage`, checking after each.
///
/// # Panics
///
/// When a store's graph rows or a view drift from the oracle.
pub async fn run<S: StorageLike>(storage: &S, seed: u64, steps: usize) {
    let mut rng = Rng(seed | 1);
    let held = projections();
    let dir = crate::temp_dir("bfm-stored-graph-projection-");
    for step in 0..steps {
        let id = rng.id();
        let current = storage
            .get_memory_by_id(&id, None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let what = match (rng.below(6), &current) {
            (0 | 1, _) | (_, None) => {
                let ns = current
                    .as_ref()
                    .and_then(|f| f.frontmatter.get("namespace"))
                    .and_then(Value::as_str)
                    .map_or_else(|| rng.pick(&NAMESPACES).to_owned(), str::to_owned);
                storage
                    .write_memory(MemoryWrite {
                        frontmatter: fresh(&mut rng, &id, &ns),
                        content: format!("content {step}"),
                    })
                    .await
                    .unwrap_or_else(|e| panic!("write {id}: {e}"));
                "write"
            }
            (2, Some(_)) => {
                let mut patch = MemoryPatch::new();
                for (k, v) in graph_fields(&mut rng) {
                    patch.set(k, v);
                }
                if rng.chance(30) {
                    patch.set("created", created(&mut rng));
                }
                let clear: Vec<&str> = ["entityRef", "links", "threadId", "supersededBy", "status"]
                    .into_iter()
                    .filter(|_| rng.chance(20))
                    .collect();
                storage
                    .update_memory(&id, &patch, &clear)
                    .await
                    .unwrap_or_else(|e| panic!("patch {id}: {e}"));
                "patch"
            }
            (3, Some(src)) => {
                let ns = src
                    .frontmatter
                    .get("namespace")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let to = if ns == NAMESPACES[0] {
                    NAMESPACES[1]
                } else {
                    NAMESPACES[0]
                };
                let mut fm = src.frontmatter.clone();
                fm.set("namespace", to);
                storage
                    .move_memory(
                        src,
                        MemoryWrite {
                            frontmatter: fm,
                            content: src.content.clone(),
                        },
                    )
                    .await
                    .unwrap_or_else(|e| panic!("move {id}: {e}"));
                "move"
            }
            (4, Some(src)) => {
                storage
                    .remove_memory_file(Path::new(&src.locator))
                    .await
                    .unwrap_or_else(|e| panic!("purge {id}: {e}"));
                "purge"
            }
            _ => {
                storage
                    .record_access(&id, "2026-03-09T00:00:00.000Z")
                    .await
                    .unwrap_or_else(|e| panic!("access {id}: {e}"));
                "access"
            }
        };
        let label = format!("seed {seed} step {step} ({what} {id})");
        check(storage, &label).await;
        check_projection(storage, &held, dir.path(), &label).await;
    }
}
