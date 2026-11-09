//! The derived graph for a namespace set (ported from
//! `apps/server/src/graph/store.ts`).
//!
//! A view is assembled from per-record [`GraphFacts`]: database stores keep
//! them next to each record, and [`GraphStore`] derives them from a corpus
//! already in memory.
//!
//! A namespace-set view is built over the union of its namespaces' corpora and
//! keyed by the sorted set. Selection at build time ensures walks cannot reach
//! records outside that set.
//!
//! Superseded records stay in the graph on purpose. They are how an `as_of`
//! traversal reaches history; filtering them out at build time would put that
//! decision before the instant is known. Administrative removals do not, since
//! no instant restores them.

use std::borrow::Borrow;
use std::collections::BTreeMap;

use crate::entity_alias::AliasTable;
use crate::entity_type::EntityVocabs;
use crate::graph::build::{GraphFacts, assemble_with, graph_facts};
use crate::graph::traverse::{GraphView, build_adjacency};
use crate::graph::types::RelationDefs;
use crate::namespaces::{namespace_set, namespace_set_key};
use crate::source::MemorySource;
use crate::temporal::{is_indexable, parse_instant};
use crate::types::MemoryFile;

/// The live corpus of one namespace set: everything indexable, in read order.
///
/// Time-agnostic on purpose: a superseded record stays in so a historical
/// `as_of` walk can reach it, and administrative removals leave because no
/// instant restores them.
#[must_use]
pub fn live_corpus(source: &dyn MemorySource, set: &[String]) -> Vec<MemoryFile> {
    let mut out: Vec<MemoryFile> = Vec::new();
    for namespace in set {
        out.extend(
            source
                .read_all_memories(namespace)
                .into_iter()
                .filter(|memory| is_indexable(&memory.frontmatter)),
        );
    }
    out
}

/// The corpus as the store had learned it by `learned_by_ms`. Filters on
/// `created` — transaction time, when a fact was learned — not on validity, so
/// the graph grows in the order it was written.
///
/// Archived and forgotten records are kept here where the live view drops them:
/// at a past instant they had not been archived yet, and a graph of the past
/// that hides them is not the graph of the past.
#[must_use]
pub fn corpus_as_of(
    source: &dyn MemorySource,
    set: &[String],
    learned_by_ms: f64,
) -> Vec<MemoryFile> {
    let mut out: Vec<MemoryFile> = Vec::new();
    for namespace in set {
        out.extend(
            source
                .read_all_memories(namespace)
                .into_iter()
                .filter(|memory| {
                    memory
                        .frontmatter
                        .created()
                        .and_then(parse_instant)
                        .is_some_and(|created| created <= learned_by_ms)
                }),
        );
    }
    out
}

/// The alias resolver a view is built with, boxed so it can be handed to
/// `build_graph` as one borrowed trait object.
type Resolver = Box<dyn Fn(&str) -> String>;

/// The view a corpus builds: nodes plus adjacency, with the caller's alias
/// table folded in when it has one.
#[must_use]
pub fn build_view<M: Borrow<MemoryFile>>(corpus: &[M], aliases: Option<&AliasTable>) -> GraphView {
    let facts: Vec<GraphFacts> = corpus
        .iter()
        .filter_map(|m| graph_facts(m.borrow()))
        .collect();
    facts_view(&facts, aliases)
}

/// The view stored facts build, as [`build_view`] builds it from the records.
#[must_use]
pub fn facts_view<F: Borrow<GraphFacts>>(facts: &[F], aliases: Option<&AliasTable>) -> GraphView {
    facts_view_with(
        facts,
        aliases,
        &EntityVocabs::default(),
        &RelationDefs::new(),
    )
}

#[must_use]
pub fn facts_view_with<F: Borrow<GraphFacts>>(
    facts: &[F],
    aliases: Option<&AliasTable>,
    vocabs: &EntityVocabs,
    defs: &RelationDefs,
) -> GraphView {
    let resolve: Option<Resolver> = aliases.map(|table| {
        let table = table.clone();
        Box::new(move |reference: &str| table.resolve(reference)) as Resolver
    });
    let built = assemble_with(facts, resolve.as_deref(), vocabs, defs);
    GraphView {
        nodes: built.nodes,
        adjacency: build_adjacency(&built.edges),
    }
}

/// Every record's facts in a namespace set, derived from the records.
#[must_use]
pub fn source_facts(source: &dyn MemorySource, set: &[String]) -> Vec<GraphFacts> {
    let mut out = Vec::new();
    for ns in namespace_set(set) {
        out.extend(source.memories(&ns).iter().filter_map(graph_facts));
    }
    out
}

/// The facts behind the live view of a namespace set: indexable records,
/// grouped by namespace in set order, as [`live_corpus`] selects records.
#[must_use]
pub fn live_facts<'a>(facts: &'a [GraphFacts], key: &[String]) -> Vec<&'a GraphFacts> {
    select(facts, key, |f| f.indexable)
}

/// The facts behind a past view, as [`corpus_as_of`] selects records.
#[must_use]
pub fn facts_as_of<'a>(
    facts: &'a [GraphFacts],
    key: &[String],
    learned_by_ms: f64,
) -> Vec<&'a GraphFacts> {
    select(facts, key, |f| {
        f.created_ms.is_some_and(|created| created <= learned_by_ms)
    })
}

fn select<'a>(
    facts: &'a [GraphFacts],
    key: &[String],
    keep: impl Fn(&GraphFacts) -> bool,
) -> Vec<&'a GraphFacts> {
    let mut out = Vec::new();
    for ns in namespace_set(key) {
        out.extend(facts.iter().filter(|f| f.namespace == ns && keep(f)));
    }
    out
}

/// A cached per-namespace-set view.
///
/// The Node store clears its cache when a Postgres projection revision key
/// changes; the revision check is the service's (it owns the state store), and
/// `invalidate`/`invalidate_all` are that purge.
pub struct GraphStore<'a> {
    source: &'a dyn MemorySource,
    aliases: Option<AliasTable>,
    cache: BTreeMap<String, GraphView>,
}

impl<'a> GraphStore<'a> {
    #[must_use]
    pub fn new(source: &'a dyn MemorySource, aliases: Option<AliasTable>) -> Self {
        Self {
            source,
            aliases,
            cache: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn view(&mut self, key: &[String]) -> GraphView {
        let set = namespace_set(key);
        let cache_key = namespace_set_key(&set);
        if let Some(hot) = self.cache.get(&cache_key) {
            return hot.clone();
        }
        let parts: Vec<_> = set.iter().map(|ns| self.source.memories(ns)).collect();
        let corpus: Vec<&MemoryFile> = parts
            .iter()
            .flat_map(|part| part.iter())
            .filter(|memory| is_indexable(&memory.frontmatter))
            .collect();
        let view = build_view(&corpus, self.aliases.as_ref());
        self.cache.insert(cache_key, view.clone());
        view
    }

    /// Never cached: a past view is asked for by hand, and caching one position
    /// per request would grow without bound.
    #[must_use]
    pub fn view_as_of(&self, key: &[String], learned_by_ms: f64) -> GraphView {
        let set = namespace_set(key);
        let corpus = corpus_as_of(self.source, &set, learned_by_ms);
        build_view(&corpus, self.aliases.as_ref())
    }

    /// Drops the namespace's own view and every cached view that contains it.
    pub fn invalidate(&mut self, namespace: &str) {
        let keys: Vec<String> = self.cache.keys().cloned().collect();
        for key in keys {
            if key.split('\u{0}').any(|part| part == namespace) {
                self.cache.remove(&key);
            }
        }
    }

    pub fn invalidate_all(&mut self) {
        self.cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::traverse::{Seed, TraversalOptions, empty_telemetry, traverse};
    use crate::graph::types::{EdgeKind, NodeKind, entity_node_id};
    use crate::source::MapSource;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn mem(id: &str, namespace: &str, over: &[(&str, crate::js_json::JsonValue)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            namespace,
        );
        for (key, value) in over {
            frontmatter.set(*key, value.clone());
        }
        MemoryFile {
            locator: format!("{namespace}/memories/2026-03-01/{id}.md"),
            frontmatter,
            content: format!("content of {id}"),
        }
    }

    fn options() -> TraversalOptions {
        TraversalOptions {
            max_hops: 3,
            beam_width: 16,
            min_score: 0.05,
            max_nodes: 200,
            hop_decay: 0.85,
            as_of_ms: 1_780_272_000_000.0,
        }
    }

    fn ids(hits: &[crate::graph::traverse::TraversalHit]) -> Vec<String> {
        hits.iter().map(|hit| hit.id.clone()).collect()
    }

    #[test]
    fn a_seed_reaches_a_memory_in_another_namespace_through_the_entity() {
        let mut source = MapSource::new();
        source.push(mem("mine", "alpha", &[("entityRef", "quokka".into())]));
        source.push(mem("project", "beta", &[("entityRef", "quokka".into())]));
        let mut store = GraphStore::new(&source, None);

        let view = store.view(&["alpha".to_owned(), "beta".to_owned()]);
        let hits = traverse(
            &view,
            &[Seed {
                id: "mine".to_owned(),
                score: 1.0,
            }],
            &options(),
            None,
        );
        assert!(ids(&hits).contains(&"project".to_owned()));

        let beta_only = store.view(&["beta".to_owned()]);
        assert!(
            !beta_only.nodes.contains_key("mine"),
            "the namespace-set view loads only its selected corpus"
        );
        let hits = traverse(
            &beta_only,
            &[Seed {
                id: "mine".to_owned(),
                score: 1.0,
            }],
            &options(),
            None,
        );
        assert_eq!(
            ids(&hits),
            ["mine"],
            "a namespace-set walk never reaches an unselected seed"
        );
    }

    #[test]
    fn an_archived_record_leaves_the_live_view_but_stays_in_the_view_of_the_past() {
        let mut source = MapSource::new();
        source.push(mem("keep", "team", &[("entityRef", "svc".into())]));
        source.push(mem(
            "doomed",
            "team",
            &[
                ("entityRef", "svc".into()),
                ("status", "archived".into()),
                ("archivedAt", "2026-06-01T00:00:00.000Z".into()),
            ],
        ));
        let mut store = GraphStore::new(&source, None);
        let live = store.view(&["team".to_owned()]);
        assert!(
            !live.nodes.contains_key("doomed"),
            "administrative removals leave the live view"
        );

        let past = store.view_as_of(
            &["team".to_owned()],
            1_780_272_000_000.0, // 2026-06-01, the archive instant
        );
        assert!(
            past.nodes.contains_key("doomed"),
            "the graph of the past keeps it"
        );
    }

    #[test]
    fn a_view_as_of_filters_on_created_not_on_validity() {
        let mut source = MapSource::new();
        source.push(mem("old", "team", &[]));
        source.push(mem(
            "new",
            "team",
            &[("created", "2026-05-01T00:00:00.000Z".into())],
        ));
        let store = GraphStore::new(&source, None);
        let early = store.view_as_of(&["team".to_owned()], 1_775_001_600_000.0); // 2026-04-01
        assert!(early.nodes.contains_key("old"));
        assert!(
            !early.nodes.contains_key("new"),
            "not yet written at that instant"
        );

        let late = store.view_as_of(&["team".to_owned()], 1_780_272_000_000.0); // 2026-06-01
        assert!(late.nodes.contains_key("new"));
    }

    #[test]
    fn the_cache_answers_a_hot_view_and_invalidations_drop_it() {
        let mut source = MapSource::new();
        source.push(mem("m1", "team", &[("entityRef", "svc".into())]));
        let mut store = GraphStore::new(&source, None);
        let first = store.view(&["team".to_owned()]);
        assert_eq!(store.cache.len(), 1);
        let second = store.view(&["team".to_owned()]);
        assert_eq!(first, second);

        // A namespace-set view containing the namespace is dropped with it.
        let _ = store.view(&["alpha".to_owned(), "team".to_owned()]);
        assert_eq!(store.cache.len(), 2);
        store.invalidate("team");
        assert!(store.cache.is_empty(), "every view containing team goes");

        let _ = store.view(&["team".to_owned()]);
        store.invalidate_all();
        assert!(store.cache.is_empty());
    }

    #[test]
    fn an_alias_table_folds_two_spellings_onto_one_entity_node() {
        let mut source = MapSource::new();
        source.push(mem("m1", "team", &[("entityRef", "orbit".into())]));
        source.push(mem("m2", "team", &[("entityRef", "project:orbit".into())]));
        let table = crate::entity_alias::build_alias_table(&[crate::entity_alias::AliasEntry {
            from: "project:orbit".to_owned(),
            to: "orbit".to_owned(),
            verdict: crate::entity_alias::Verdict::Same,
            at: "2026-03-01T00:00:00.000Z".to_owned(),
            reason: None,
        }]);
        let resolve = |reference: &str| table.resolve(reference);

        let mut store = GraphStore::new(&source, None);
        let before = store.view(&["team".to_owned()]);
        assert_eq!(
            before
                .nodes
                .values()
                .filter(|node| node.kind == NodeKind::Entity)
                .count(),
            2,
            "two spellings are two nodes before the merge"
        );

        let mut merged = GraphStore::new(&source, Some(table.clone()));
        let after = merged.view(&["team".to_owned()]);
        assert_eq!(
            after
                .nodes
                .values()
                .filter(|node| node.kind == NodeKind::Entity)
                .count(),
            1,
            "one node after"
        );
        assert!(
            after
                .nodes
                .contains_key(&entity_node_id("orbit", Some(&resolve)))
        );
    }

    #[test]
    fn telemetry_from_a_view_walk_is_the_same_with_and_without_the_sink() {
        let mut source = MapSource::new();
        source.push(mem("a", "team", &[("entityRef", "svc".into())]));
        source.push(mem("b", "team", &[("entityRef", "svc".into())]));
        let mut store = GraphStore::new(&source, None);
        let view = store.view(&["team".to_owned()]);
        let mut telemetry = empty_telemetry();
        let with = traverse(
            &view,
            &[Seed {
                id: "a".to_owned(),
                score: 1.0,
            }],
            &options(),
            Some(&mut telemetry),
        );
        let without = traverse(
            &view,
            &[Seed {
                id: "a".to_owned(),
                score: 1.0,
            }],
            &options(),
            None,
        );
        assert_eq!(with, without);
        assert_eq!(
            telemetry.deepest_hop, 2,
            "one hop to the entity, one through it"
        );
        assert!(with.iter().any(|hit| hit.id == "b"));
        assert!(!with.iter().any(|hit| hit.id.starts_with("entity:")));
    }

    #[test]
    fn a_link_across_namespaces_walks_only_from_where_it_was_written() {
        let links = crate::js_json::JsonValue::from_json_str(
            "[{\"kind\":\"contradicts\",\"targetId\":\"s\"}]",
        )
        .unwrap_or(crate::js_json::JsonValue::Null);
        let mut source = MapSource::new();
        source.push(mem(
            "p",
            "alpha",
            &[("links", links), ("namespace", "alpha".into())],
        ));
        source.push(mem("s", "team", &[]));
        let mut store = GraphStore::new(&source, None);
        let view = store.view(&["alpha".to_owned(), "team".to_owned()]);
        let edge = match view.adjacency.get("p").and_then(|edges| edges.first()) {
            Some(edge) => edge,
            None => panic!("the cross-namespace edge is missing"),
        };
        assert_eq!(edge.kind, EdgeKind::Contradicts);
        assert!(!edge.bidirectional);
        assert!(
            view.adjacency.get("s").is_none_or(|edges| edges.is_empty()),
            "nothing leads back across namespaces"
        );
    }
}
