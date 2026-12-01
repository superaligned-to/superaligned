//! The derived graph for a namespace.
//!
//! A view is assembled from per-record [`GraphFacts`]: database stores keep
//! them next to each record, and [`GraphStore`] derives them from a corpus
//! already in memory.
//!
//! Superseded records stay in the graph on purpose. They are how an `as_of`
//! traversal reaches history; filtering them out at build time would put that
//! decision before the instant is known. Administrative removals do not, since
//! no instant restores them.

use std::borrow::Borrow;
use std::collections::BTreeMap;

use crate::core::entity_alias::AliasTable;
use crate::core::graph::build::{GraphFacts, assemble, graph_facts};
use crate::core::graph::traverse::{GraphView, build_adjacency};
use crate::core::source::MemorySource;
use crate::core::temporal::{is_indexable, parse_instant};
use crate::core::types::MemoryFile;
use crate::core::vocab::{EdgeRole, Vocabulary};

/// The live corpus of one namespace: everything indexable, in read order.
///
/// Time-agnostic on purpose: a superseded record stays in so a historical
/// `as_of` walk can reach it, and administrative removals leave because no
/// instant restores them.
#[must_use]
pub fn live_corpus(source: &dyn MemorySource, ns: &str) -> Vec<MemoryFile> {
    source
        .read_all_memories(ns)
        .into_iter()
        .filter(|memory| is_indexable(&memory.frontmatter))
        .collect()
}

/// The corpus as the store had learned it by `learned_by_ms`. Filters on
/// `created` — transaction time, when a fact was learned — not on validity, so
/// the graph grows in the order it was written.
///
/// Archived and forgotten records are kept here where the live view drops them:
/// at a past instant they had not been archived yet, and a graph of the past
/// that hides them is not the graph of the past.
#[must_use]
pub fn corpus_as_of(source: &dyn MemorySource, ns: &str, learned_by_ms: f64) -> Vec<MemoryFile> {
    source
        .read_all_memories(ns)
        .into_iter()
        .filter(|memory| {
            memory
                .frontmatter
                .created()
                .and_then(parse_instant)
                .is_some_and(|created| created <= learned_by_ms)
        })
        .collect()
}

/// The alias resolver a view is built with, boxed so it can be handed to
/// `build_graph` as one borrowed trait object.
type Resolver = Box<dyn Fn(&str) -> String>;

/// The view a corpus builds: nodes plus adjacency, with the caller's alias
/// table folded in when it has one.
#[must_use]
pub fn build_view<M: Borrow<MemoryFile>>(
    corpus: &[M],
    aliases: Option<&AliasTable>,
    vocab: &Vocabulary,
) -> GraphView {
    let facts: Vec<GraphFacts> = corpus
        .iter()
        .filter_map(|m| graph_facts(m.borrow()))
        .collect();
    facts_view(&facts, aliases, vocab)
}

/// The view stored facts build, as [`build_view`] builds it from the records.
#[must_use]
pub fn facts_view<F: Borrow<GraphFacts>>(
    facts: &[F],
    aliases: Option<&AliasTable>,
    vocab: &Vocabulary,
) -> GraphView {
    let resolve: Option<Resolver> = aliases.map(|table| {
        let table = table.clone();
        Box::new(move |reference: &str| table.resolve(reference)) as Resolver
    });
    let built = assemble(facts, resolve.as_deref(), vocab);
    GraphView {
        nodes: built.nodes,
        adjacency: build_adjacency(&built.edges),
        thread_kind: vocab.edge_for(EdgeRole::Thread).map(|def| def.name.clone()),
    }
}

/// Every record's facts in a namespace, derived from the records.
#[must_use]
pub fn source_facts(source: &dyn MemorySource, ns: &str) -> Vec<GraphFacts> {
    source.memories(ns).iter().filter_map(graph_facts).collect()
}

/// The facts behind the live view of a namespace: indexable records, as
/// [`live_corpus`] selects them.
#[must_use]
pub fn live_facts<'a>(facts: &'a [GraphFacts], ns: &str) -> Vec<&'a GraphFacts> {
    select(facts, ns, |f| f.indexable)
}

/// The facts behind a past view, as [`corpus_as_of`] selects records.
#[must_use]
pub fn facts_as_of<'a>(
    facts: &'a [GraphFacts],
    ns: &str,
    learned_by_ms: f64,
) -> Vec<&'a GraphFacts> {
    select(facts, ns, |f| {
        f.created_ms.is_some_and(|created| created <= learned_by_ms)
    })
}

fn select<'a>(
    facts: &'a [GraphFacts],
    ns: &str,
    keep: impl Fn(&GraphFacts) -> bool,
) -> Vec<&'a GraphFacts> {
    facts
        .iter()
        .filter(|f| f.namespace == ns && keep(f))
        .collect()
}

/// A cached per-namespace view.
///
/// The Node store clears its cache when a Postgres projection revision key
/// changes; the revision check is the service's (it owns the storage), and
/// `invalidate`/`invalidate_all` are that purge.
pub struct GraphStore<'a> {
    source: &'a dyn MemorySource,
    aliases: Option<AliasTable>,
    vocab: &'a Vocabulary,
    cache: BTreeMap<String, GraphView>,
}

impl<'a> GraphStore<'a> {
    #[must_use]
    pub fn new(
        source: &'a dyn MemorySource,
        aliases: Option<AliasTable>,
        vocab: &'a Vocabulary,
    ) -> Self {
        Self {
            source,
            aliases,
            vocab,
            cache: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn view(&mut self, ns: &str) -> GraphView {
        if let Some(hot) = self.cache.get(ns) {
            return hot.clone();
        }
        let part = self.source.memories(ns);
        let corpus: Vec<&MemoryFile> = part
            .iter()
            .filter(|memory| is_indexable(&memory.frontmatter))
            .collect();
        let view = build_view(&corpus, self.aliases.as_ref(), self.vocab);
        self.cache.insert(ns.to_owned(), view.clone());
        view
    }

    pub fn invalidate(&mut self, namespace: &str) {
        self.cache.remove(namespace);
    }

    pub fn invalidate_all(&mut self) {
        self.cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::graph::traverse::{Seed, TraversalOptions, empty_telemetry, traverse};
    use crate::core::graph::types::{NodeKind, entity_node_id};
    use crate::core::source::MapSource;
    use crate::core::types::MemoryFrontmatter;
    use crate::core::vocab::FIXTURE;

    fn mem(id: &str, namespace: &str, over: &[(&str, serde_json::Value)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            "fact",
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

    #[test]
    fn an_archived_record_leaves_the_live_view() {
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
        let mut store = GraphStore::new(&source, None, &FIXTURE);
        let live = store.view("team");
        assert!(
            !live.nodes.contains_key("doomed"),
            "administrative removals leave the live view"
        );
    }

    #[test]
    fn the_cache_answers_a_hot_view_and_invalidations_drop_it() {
        let mut source = MapSource::new();
        source.push(mem("m1", "team", &[("entityRef", "svc".into())]));
        let mut store = GraphStore::new(&source, None, &FIXTURE);
        let first = store.view("team");
        assert_eq!(store.cache.len(), 1);
        let second = store.view("team");
        assert_eq!(first, second);

        store.invalidate("team");
        assert!(store.cache.is_empty());

        let _ = store.view("team");
        store.invalidate_all();
        assert!(store.cache.is_empty());
    }

    #[test]
    fn an_alias_table_folds_two_spellings_onto_one_entity_node() {
        let mut source = MapSource::new();
        source.push(mem("m1", "team", &[("entityRef", "orbit".into())]));
        source.push(mem("m2", "team", &[("entityRef", "project:orbit".into())]));
        let table = crate::core::entity_alias::build_alias_table(&[
            crate::core::entity_alias::AliasEntry {
                from: "project:orbit".to_owned(),
                to: "orbit".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: "2026-03-01T00:00:00.000Z".to_owned(),
                reason: None,
            },
        ]);
        let resolve = |reference: &str| table.resolve(reference);

        let mut store = GraphStore::new(&source, None, &FIXTURE);
        let before = store.view("team");
        assert_eq!(
            before
                .nodes
                .values()
                .filter(|node| node.kind == NodeKind::Entity)
                .count(),
            2,
            "two spellings are two nodes before the merge"
        );

        let mut merged = GraphStore::new(&source, Some(table.clone()), &FIXTURE);
        let after = merged.view("team");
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
        let mut store = GraphStore::new(&source, None, &FIXTURE);
        let view = store.view("team");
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
}
