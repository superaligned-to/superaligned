//! Derives the graph from what memories already carry.
//!
//! A record's own contribution is [`GraphFacts`], which database stores keep
//! next to the record and rewrite in the same transaction. Every edge is then
//! assembled from those facts, so the graph can never disagree with the
//! records it describes.
//!
//! `supersedes` comes from the record's own `supersededBy`; there is no second
//! copy on the newer record to keep correct.

use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap};

use crate::entity_type::{
    EntitySubtype, EntityVocabs, classify_entity_subtype_in, majority_subtype,
};
use crate::graph::types::{
    EdgeKind, GraphEdge, GraphNode, NodeKind, RelationDefs, edge_id, entity_node_id,
    node_interval_of, resolved_entity_ref,
};
use crate::types::{MemoryFile, MemoryLinkKind};

/// How many thread neighbours each memory links to on each side. A thread is a
/// clique if every pair is joined, which is quadratic and drowns traversal in
/// the weakest edge kind there is. Chaining to the nearest few keeps the
/// thread walkable at linear cost.
pub const THREAD_NEIGHBOUR_SPAN: usize = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct BuiltGraph {
    pub nodes: BTreeMap<String, GraphNode>,
    pub edges: Vec<GraphEdge>,
}

/// The record's `links` array as the builder reads it: the kind and the target.
#[must_use]
pub fn memory_links(file: &MemoryFile) -> Vec<(MemoryLinkKind, String)> {
    let Some(items) = file
        .frontmatter
        .get("links")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let kind = item.get("kind")?.as_str().and_then(MemoryLinkKind::parse)?;
            let target_id = item.get("targetId")?.as_str()?.to_owned();
            Some((kind, target_id))
        })
        .collect()
}

#[must_use]
pub fn memory_relations(file: &MemoryFile) -> Vec<(String, String)> {
    let Some(items) = file
        .frontmatter
        .get("relations")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let kind = item.get("type")?.as_str()?.trim();
            let target = item.get("target")?.as_str()?.trim();
            (!kind.is_empty() && !target.is_empty()).then(|| (kind.to_owned(), target.to_owned()))
        })
        .collect()
}

/// The declared importance of a record, defaulting to 0.4 the way the builder
/// does. A wrongly-shaped value reads as absent rather than failing a build.
pub(crate) const ENTITY_IMPORTANCE: f64 = 0.5;
pub(crate) const ACTOR_IMPORTANCE: f64 = 0.8;
pub(crate) const MENTION_STEP: f64 = 0.02;

#[must_use]
pub fn importance_of(file: &MemoryFile) -> f64 {
    file.frontmatter
        .get("importance")
        .and_then(|importance| importance.get("score"))
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.4)
}

/// What one record contributes to the graph, read from its frontmatter alone.
///
/// This is the stored form: a database store keeps one of these next to each
/// record, written in the same transaction, and [`assemble`] turns any set of
/// them into the graph. Everything that depends on more than one record (link
/// targets, thread order, entity kind and weight, aliases) is left to assembly,
/// so a write never has to touch another record's row.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphFacts {
    pub id: String,
    pub namespace: String,
    pub created_ms: Option<f64>,
    pub indexable: bool,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub importance: f64,
    pub confidence: f64,
    pub entity: Option<String>,
    pub thread: Option<String>,
    pub superseded_by: Option<String>,
    pub links: Vec<(MemoryLinkKind, String)>,
    pub relations: Vec<(String, String)>,
}

fn trimmed(fm: &crate::types::MemoryFrontmatter, key: &str) -> Option<String> {
    fm.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn graph_facts(file: &MemoryFile) -> Option<GraphFacts> {
    let fm = &file.frontmatter;
    let interval = node_interval_of(fm);
    Some(GraphFacts {
        id: fm.id()?.to_owned(),
        namespace: fm
            .get("namespace")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        created_ms: fm.created().and_then(crate::temporal::parse_instant),
        indexable: crate::temporal::is_indexable(fm),
        valid_at: interval.valid_at,
        invalid_at: interval.invalid_at,
        importance: importance_of(file),
        confidence: fm
            .get("confidence")
            .and_then(serde_json::Value::as_f64)
            .unwrap_or(0.8),
        entity: trimmed(fm, "entityRef"),
        thread: trimmed(fm, "threadId"),
        superseded_by: fm
            .superseded_by()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
        links: memory_links(file),
        relations: memory_relations(file),
    })
}

#[must_use]
pub fn build_graph<M: Borrow<MemoryFile>>(
    corpus: &[M],
    resolve: Option<&dyn Fn(&str) -> String>,
) -> BuiltGraph {
    build_graph_with(
        corpus,
        resolve,
        &EntityVocabs::default(),
        &RelationDefs::new(),
    )
}

#[must_use]
pub fn build_graph_with<M: Borrow<MemoryFile>>(
    corpus: &[M],
    resolve: Option<&dyn Fn(&str) -> String>,
    vocabs: &EntityVocabs,
    defs: &RelationDefs,
) -> BuiltGraph {
    let facts: Vec<GraphFacts> = corpus
        .iter()
        .filter_map(|m| graph_facts(m.borrow()))
        .collect();
    assemble_with(&facts, resolve, vocabs, defs)
}

/// The graph a set of records' facts make. An entity node takes the namespace
/// of the first record that names it, so `facts` come grouped by namespace in
/// the order the view lists them; order inside a namespace does not matter.
#[must_use]
pub fn assemble<F: Borrow<GraphFacts>>(
    facts: &[F],
    resolve: Option<&dyn Fn(&str) -> String>,
) -> BuiltGraph {
    assemble_with(
        facts,
        resolve,
        &EntityVocabs::default(),
        &RelationDefs::new(),
    )
}

pub(crate) fn entity_node(id: &str, namespace: &str) -> GraphNode {
    GraphNode {
        id: id.to_owned(),
        kind: NodeKind::Entity,
        namespace: namespace.to_owned(),
        valid_at: None,
        invalid_at: None,
        importance: ENTITY_IMPORTANCE,
        subtype: None,
    }
}

#[must_use]
pub fn assemble_with<F: Borrow<GraphFacts>>(
    facts: &[F],
    resolve: Option<&dyn Fn(&str) -> String>,
    vocabs: &EntityVocabs,
    defs: &RelationDefs,
) -> BuiltGraph {
    let mut nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
    let mut seen: BTreeMap<String, GraphEdge> = BTreeMap::new();
    // Declared kinds per canonical entity, resolved into a majority after the
    // walk.
    let mut declared: BTreeMap<String, Vec<EntitySubtype>> = BTreeMap::new();

    let mut add = |edge: GraphEdge| {
        if edge.from == edge.to {
            return;
        }
        let key = edge_id(&edge);
        let prior = seen.get(&key);
        // Higher confidence wins, so a rebuild is idempotent and
        // order-independent.
        if prior.is_none_or(|prior| prior.confidence < edge.confidence) {
            seen.insert(key, edge);
        }
    };

    let namespace_of: HashMap<&str, &str> = facts
        .iter()
        .map(|f| {
            let f = f.borrow();
            (f.id.as_str(), f.namespace.as_str())
        })
        .collect();
    let known = |id: &str| namespace_of.contains_key(id);
    let mut entities: HashMap<&str, (String, Option<EntitySubtype>)> = HashMap::new();

    for f in facts {
        let f = f.borrow();
        let id = f.id.as_str();
        nodes.insert(
            f.id.clone(),
            GraphNode {
                id: f.id.clone(),
                kind: NodeKind::Memory,
                namespace: f.namespace.clone(),
                valid_at: f.valid_at.clone(),
                invalid_at: f.invalid_at.clone(),
                importance: f.importance,
                subtype: None,
            },
        );

        if let Some(entity_ref) = f.entity.as_deref() {
            let (entity, subtype) = entities
                .entry(entity_ref)
                .or_insert_with(|| {
                    // The declared kind reads the raw spelling first — a merge
                    // resolves the name but never rewrites it, so a declaration
                    // has to survive a bare canonical — and falls back to the
                    // resolved spelling.
                    let vocab = vocabs.for_namespace(&f.namespace);
                    let subtype = classify_entity_subtype_in(vocab, entity_ref).or_else(|| {
                        classify_entity_subtype_in(vocab, &resolved_entity_ref(entity_ref, resolve))
                    });
                    (entity_node_id(entity_ref, resolve), subtype)
                })
                .clone();
            // An entity node has no interval. It is a join point, not a claim,
            // so it must never narrow the window of an edge that runs through
            // it.
            if !nodes.contains_key(&entity) {
                nodes.insert(entity.clone(), entity_node(&entity, &f.namespace));
            }
            if let Some(subtype) = subtype {
                declared.entry(entity.clone()).or_default().push(subtype);
            }
            for (label, target) in &f.relations {
                let to = entity_node_id(target, resolve);
                if !nodes.contains_key(&to) {
                    nodes.insert(to.clone(), entity_node(&to, &f.namespace));
                }
                let tvocab = vocabs.for_namespace(&f.namespace);
                let target_subtype = classify_entity_subtype_in(tvocab, target).or_else(|| {
                    classify_entity_subtype_in(tvocab, &resolved_entity_ref(target, resolve))
                });
                if let Some(subtype) = target_subtype {
                    declared.entry(to.clone()).or_default().push(subtype);
                }
                let mut edge = GraphEdge::relation(entity.clone(), to, label, id, defs.get(label))
                    .confident(f.confidence);
                if !edge.is_timeless() {
                    edge = edge.between(f.valid_at.clone(), f.invalid_at.clone());
                }
                add(edge);
            }
            add(GraphEdge::new(id, entity, EdgeKind::About));
        }

        for (link_kind, target_id) in &f.links {
            // A link to a record that is not in this corpus is a dangling
            // reference. Following it would either miss or, worse, cross a
            // namespace.
            if !known(target_id) {
                continue;
            }
            // A cross-namespace link is walked only from where it was written.
            // The target cannot lead back across the namespace boundary.
            let same_namespace =
                namespace_of.get(target_id.as_str()) == Some(&f.namespace.as_str());
            let mut edge = GraphEdge::new(
                id,
                target_id.clone(),
                match link_kind {
                    MemoryLinkKind::Supports => EdgeKind::Supports,
                    MemoryLinkKind::Contradicts => EdgeKind::Contradicts,
                    MemoryLinkKind::Elaborates => EdgeKind::Elaborates,
                    MemoryLinkKind::Corrects => EdgeKind::Corrects,
                    MemoryLinkKind::Relation => EdgeKind::Relation,
                },
            )
            .confident(f.confidence);
            edge.bidirectional = *link_kind == MemoryLinkKind::Contradicts && same_namespace;
            add(edge);
        }

        if let Some(successor) = f.superseded_by.as_deref()
            && known(successor)
        {
            // Directed from the newer record to the one it replaced, so walking
            // it from current truth reaches history rather than the other way
            // round.
            add(GraphEdge::new(successor, id, EdgeKind::Supersedes));
        }
    }

    // A node's kind is its refs' majority declaration; refs that declare
    // nothing abstain. Applied after the walk so the first-writer rule for
    // namespace and importance is untouched.
    for (id, subtypes) in &declared {
        if let Some(subtype) = majority_subtype(subtypes)
            && let Some(node) = nodes.get_mut(id)
        {
            node.subtype = Some(subtype);
        }
    }

    for edge in thread_edges(facts) {
        add(edge);
    }

    // Keyed by `edge_id`, so the edges come out in id order.
    let edges: Vec<GraphEdge> = seen.into_values().collect();
    let mut mentions: BTreeMap<&str, usize> = BTreeMap::new();
    for edge in edges.iter().filter(|edge| edge.kind == EdgeKind::About) {
        *mentions.entry(edge.to.as_str()).or_default() += 1;
    }
    for node in nodes
        .values_mut()
        .filter(|node| node.kind == NodeKind::Entity)
    {
        let base = if node.subtype.as_ref().is_some_and(EntitySubtype::is_actor) {
            ACTOR_IMPORTANCE
        } else {
            ENTITY_IMPORTANCE
        };
        let seen_in = mentions.get(node.id.as_str()).copied().unwrap_or(0);
        node.importance = (base + MENTION_STEP * seen_in.saturating_sub(1) as f64).min(1.0);
    }
    BuiltGraph { nodes, edges }
}

/// The `co_occurs` chain a thread produces.
#[must_use]
pub fn thread_edges<F: Borrow<GraphFacts>>(facts: &[F]) -> Vec<GraphEdge> {
    let mut by_thread: BTreeMap<(&str, &str), Vec<&GraphFacts>> = BTreeMap::new();
    for f in facts {
        let f = f.borrow();
        if let Some(thread) = f.thread.as_deref() {
            // Keyed by namespace too, so threads never chain across namespaces.
            by_thread
                .entry((f.namespace.as_str(), thread))
                .or_default()
                .push(f);
        }
    }

    let mut out: Vec<GraphEdge> = Vec::new();
    for bucket in by_thread.values_mut() {
        bucket.sort_by(|a, b| {
            let (at, bt) = (a.created_ms.unwrap_or(0.0), b.created_ms.unwrap_or(0.0));
            if at != bt {
                return at.partial_cmp(&bt).unwrap_or(std::cmp::Ordering::Equal);
            }
            // Equal timestamps are common inside one turn; id keeps the order
            // stable so a rebuild produces the same graph.
            a.id.cmp(&b.id)
        });
        for (index, f) in bucket.iter().enumerate() {
            for step in 1..=THREAD_NEIGHBOUR_SPAN {
                let Some(next) = bucket.get(index + step) else {
                    break;
                };
                out.push(
                    GraphEdge::new(f.id.clone(), next.id.clone(), EdgeKind::CoOccurs)
                        // Adjacency in a thread is weaker evidence the further
                        // apart the two turns are, so a chain link two steps
                        // out is worth less than one.
                        .confident(1.0 / (step as f64 + 1.0)),
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn mem(id: &str, over: &[(&str, serde_json::Value)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(
            id,
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "team",
        );
        for (key, value) in over {
            frontmatter.set(*key, value.clone());
        }
        MemoryFile {
            locator: format!("team/memories/2026-03-01/{id}.md"),
            frontmatter,
            content: format!("content of {id}"),
        }
    }

    fn chain(corpus: &[MemoryFile]) -> Vec<GraphEdge> {
        let facts: Vec<GraphFacts> = corpus.iter().filter_map(graph_facts).collect();
        thread_edges(&facts)
    }

    fn kinds_between(edges: &[GraphEdge], a: &str, b: &str) -> Vec<EdgeKind> {
        edges
            .iter()
            .filter(|edge| (edge.from == a && edge.to == b) || (edge.from == b && edge.to == a))
            .map(|edge| edge.kind)
            .collect()
    }

    #[test]
    fn entity_ref_becomes_an_about_edge_to_an_entity_node() {
        let g = build_graph(
            &[
                mem("m1", &[("entityRef", "Acme".into())]),
                mem("m2", &[("entityRef", "acme".into())]),
            ],
            None,
        );
        let entity = entity_node_id("Acme", None);
        assert_eq!(
            g.nodes.get(&entity).map(|node| node.kind),
            Some(NodeKind::Entity)
        );
        assert_eq!(kinds_between(&g.edges, "m1", &entity), [EdgeKind::About]);
        assert_eq!(kinds_between(&g.edges, "m2", &entity), [EdgeKind::About]);
        assert_eq!(
            entity_node_id("Acme", None),
            entity_node_id("  ACME  ", None),
            "entity names must fold"
        );
    }

    #[test]
    fn a_lone_qualified_ref_aliased_to_bare_keeps_its_subtype() {
        let resolve = |ref_: &str| ref_.trim().trim_start_matches("project:").to_owned();
        let g = build_graph(
            &[mem("m1", &[("entityRef", "project:x".into())])],
            Some(&resolve),
        );
        let node = g.nodes.get(&entity_node_id("project:x", Some(&resolve)));
        assert_eq!(node.map(|n| n.id.as_str()), Some("entity:x"));
        assert_eq!(
            node.and_then(|n| n.subtype.clone()),
            Some(EntitySubtype::Project)
        );
        assert!(!g.nodes.contains_key("entity:project:x"));
    }

    #[test]
    fn an_entity_node_carries_no_interval() {
        let g = build_graph(
            &[mem(
                "m1",
                &[
                    ("entityRef", "Acme".into()),
                    ("valid_at", "2026-01-01T00:00:00.000Z".into()),
                ],
            )],
            None,
        );
        let entity = match g.nodes.get(&entity_node_id("Acme", None)) {
            Some(entity) => entity,
            None => panic!("the entity node is missing"),
        };
        assert_eq!(entity.valid_at, None);
        assert_eq!(entity.invalid_at, None);
    }

    #[test]
    fn a_memory_link_becomes_an_edge_of_the_matching_kind() {
        let links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"contradicts\",\"targetId\":\"m2\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(&[mem("m1", &[("links", links)]), mem("m2", &[])], None);
        assert_eq!(kinds_between(&g.edges, "m1", "m2"), [EdgeKind::Contradicts]);
    }

    #[test]
    fn a_link_to_a_record_outside_the_corpus_is_dropped() {
        let links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"supports\",\"targetId\":\"not-here\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(&[mem("m1", &[("links", links)])], None);
        assert!(g.edges.is_empty());
        assert!(!g.nodes.contains_key("not-here"));
    }

    #[test]
    fn a_malformed_link_entry_is_skipped_rather_than_failing_the_build() {
        // A foreign file can carry a links array this reader cannot read: a
        // wrong-typed member, an unknown kind, a missing target. Each is
        // skipped, the readable one still becomes an edge, and the build never
        // fails on a record.
        let links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"supports\",\"targetId\":\"m2\"},{\"kind\":\"related_to\",\"targetId\":\"m2\"},{\"kind\":\"supports\"},42,{\"kind\":3,\"targetId\":\"m2\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(&[mem("m1", &[("links", links)]), mem("m2", &[])], None);
        assert_eq!(kinds_between(&g.edges, "m1", "m2"), [EdgeKind::Supports]);
        assert_eq!(g.edges.len(), 1);
    }

    #[test]
    fn supersession_is_derived_from_frontmatter_and_never_stored_twice() {
        let g = build_graph(
            &[
                mem(
                    "old",
                    &[
                        ("supersededBy", "new".into()),
                        ("status", "superseded".into()),
                    ],
                ),
                mem("new", &[]),
            ],
            None,
        );
        let between: Vec<&GraphEdge> = g
            .edges
            .iter()
            .filter(|edge| {
                (edge.from == "new" && edge.to == "old") || (edge.from == "old" && edge.to == "new")
            })
            .collect();
        assert_eq!(between.len(), 1, "one edge, not one per direction");
        assert_eq!(between[0].kind, EdgeKind::Supersedes);
        assert_eq!(
            between[0].from, "new",
            "directed from current truth toward history"
        );
    }

    #[test]
    fn a_thread_chains_its_members_rather_than_making_a_clique() {
        let many: Vec<MemoryFile> = (0..12)
            .map(|index| {
                mem(
                    &format!("t{index:02}"),
                    &[
                        ("threadId", "s-1".into()),
                        (
                            "created",
                            serde_json::Value::String(format!("2026-03-01T00:00:{index:02}.000Z")),
                        ),
                    ],
                )
            })
            .collect();
        let edges = chain(&many);
        let clique = many.len() * (many.len() - 1) / 2;
        assert!(
            edges.len() < clique,
            "{} edges is clique-shaped",
            edges.len()
        );
        assert!(edges.len() <= many.len() * THREAD_NEIGHBOUR_SPAN);
        assert!(edges.iter().all(|edge| edge.kind == EdgeKind::CoOccurs));
        assert!(
            edges
                .iter()
                .all(|edge| edge.confidence == 0.5
                    || (edge.confidence - 1.0 / 3.0).abs() < f64::EPSILON),
            "adjacent links weigh 1/2 and two-apart links 1/3"
        );
    }

    #[test]
    fn thread_edges_weaken_with_distance_along_the_chain() {
        let many: Vec<MemoryFile> = (0..4)
            .map(|index| {
                mem(
                    &format!("t{index}"),
                    &[
                        ("threadId", "s-1".into()),
                        (
                            "created",
                            serde_json::Value::String(format!("2026-03-01T00:00:0{index}.000Z")),
                        ),
                    ],
                )
            })
            .collect();
        let edges = chain(&many);
        let (Some(adjacent), Some(two_apart)) = (
            edges
                .iter()
                .find(|edge| edge.from == "t0" && edge.to == "t1"),
            edges
                .iter()
                .find(|edge| edge.from == "t0" && edge.to == "t2"),
        ) else {
            panic!("the chain edges are missing");
        };
        assert!(adjacent.confidence > two_apart.confidence);
    }

    #[test]
    fn memories_in_different_threads_are_never_joined_by_co_occurrence() {
        let edges = chain(&[
            mem("a", &[("threadId", "s-1".into())]),
            mem("b", &[("threadId", "s-2".into())]),
        ]);
        assert!(edges.is_empty());
    }

    #[test]
    fn a_memory_with_no_thread_id_joins_no_chain() {
        assert!(chain(&[mem("a", &[]), mem("b", &[])]).is_empty());
    }

    #[test]
    fn rebuilding_the_same_corpus_produces_identical_edges_whatever_the_corpus_order() {
        let corpus = vec![
            mem(
                "m1",
                &[
                    ("entityRef", "Acme".into()),
                    ("threadId", "s".into()),
                    (
                        "links",
                        serde_json::from_str::<serde_json::Value>(
                            "[{\"kind\":\"supports\",\"targetId\":\"m2\"}]",
                        )
                        .unwrap_or(serde_json::Value::Null),
                    ),
                ],
            ),
            mem(
                "m2",
                &[
                    ("entityRef", "Acme".into()),
                    ("threadId", "s".into()),
                    ("supersededBy", "m3".into()),
                ],
            ),
            mem("m3", &[("threadId", "s".into())]),
        ];
        let forward = build_graph(&corpus, None);
        let mut reversed = corpus.clone();
        reversed.reverse();
        let backward = build_graph(&reversed, None);
        assert_eq!(
            forward.edges, backward.edges,
            "edge order must not depend on corpus order"
        );
    }

    #[test]
    fn a_self_referencing_link_produces_no_edge() {
        let links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"supports\",\"targetId\":\"m1\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(&[mem("m1", &[("links", links)])], None);
        assert!(g.edges.is_empty());
    }

    #[test]
    fn every_edge_kind_produced_is_in_the_declared_vocabulary() {
        let links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"elaborates\",\"targetId\":\"m2\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(
            &[
                mem(
                    "m1",
                    &[
                        ("entityRef", "A".into()),
                        ("threadId", "s".into()),
                        ("links", links),
                    ],
                ),
                mem(
                    "m2",
                    &[("threadId", "s".into()), ("supersededBy", "m1".into())],
                ),
            ],
            None,
        );
        assert!(!g.edges.is_empty());
        for edge in &g.edges {
            assert!(
                crate::graph::types::EDGE_KINDS.contains(&edge.kind),
                "stray kind {:?}",
                edge.kind
            );
        }
    }

    #[test]
    fn node_importance_comes_from_the_record_and_defaults_when_absent() {
        let importance = serde_json::from_str::<serde_json::Value>(
            "{\"score\":0.9,\"level\":\"high\",\"reasons\":[]}",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(
            &[mem("m1", &[("importance", importance)]), mem("m2", &[])],
            None,
        );
        assert_eq!(g.nodes.get("m1").map(|node| node.importance), Some(0.9));
        assert_eq!(g.nodes.get("m2").map(|node| node.importance), Some(0.4));
    }

    #[test]
    fn a_contradicts_link_across_namespaces_is_emitted_one_way() {
        let links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"contradicts\",\"targetId\":\"s\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let g = build_graph(
            &[
                mem(
                    "p",
                    &[("namespace", "alpha".into()), ("links", links.clone())],
                ),
                mem("s", &[]),
            ],
            None,
        );
        let edge = g
            .edges
            .iter()
            .find(|edge| edge.from == "p" && edge.to == "s");
        assert_eq!(edge.map(|edge| edge.kind), Some(EdgeKind::Contradicts));
        assert_eq!(
            edge.map(|edge| edge.bidirectional),
            Some(false),
            "nothing leads back across namespaces"
        );

        let same_links = serde_json::from_str::<serde_json::Value>(
            "[{\"kind\":\"contradicts\",\"targetId\":\"b\"}]",
        )
        .unwrap_or(serde_json::Value::Null);
        let same = build_graph(&[mem("a", &[("links", same_links)]), mem("b", &[])], None);
        assert_eq!(
            same.edges.first().map(|edge| edge.bidirectional),
            Some(true),
            "inside one namespace a contradiction stays two-way"
        );
    }

    #[test]
    fn memories_in_different_namespaces_about_one_entity_join_at_a_single_entity_node() {
        let g = build_graph(
            &[
                mem(
                    "p",
                    &[("namespace", "alpha".into()), ("entityRef", "Acme".into())],
                ),
                mem("s", &[("entityRef", "acme".into())]),
            ],
            None,
        );
        let entity = entity_node_id("Acme", None);
        assert_eq!(kinds_between(&g.edges, "p", &entity), [EdgeKind::About]);
        assert_eq!(kinds_between(&g.edges, "s", &entity), [EdgeKind::About]);
        assert_eq!(
            g.nodes
                .values()
                .filter(|node| node.kind == NodeKind::Entity)
                .count(),
            1
        );
    }

    #[test]
    fn thread_edges_stay_inside_their_namespace() {
        let edges = chain(&[
            mem(
                "p1",
                &[("namespace", "alpha".into()), ("threadId", "t".into())],
            ),
            mem(
                "p2",
                &[("namespace", "alpha".into()), ("threadId", "t".into())],
            ),
            mem("s1", &[("threadId", "t".into())]),
        ]);
        assert_eq!(
            edges
                .iter()
                .map(|edge| (edge.from.as_str(), edge.to.as_str()))
                .collect::<Vec<_>>(),
            [("p1", "p2")]
        );
    }

    #[test]
    fn a_declared_kind_becomes_the_entity_nodes_subtype() {
        let g = build_graph(&[mem("m1", &[("entityRef", "project-atlas".into())])], None);
        assert_eq!(
            g.nodes
                .get(&entity_node_id("project-atlas", None))
                .and_then(|node| node.subtype.clone()),
            Some(EntitySubtype::Project)
        );
    }

    fn vocabs_for(namespace: &str, defs: &[(&str, bool)]) -> EntityVocabs {
        let extra = defs
            .iter()
            .map(|(prefix, actor)| crate::entity_type::EntityTypeDef {
                prefix: (*prefix).to_owned(),
                desc: String::new(),
                actor: *actor,
                color: None,
            })
            .collect();
        match crate::entity_type::EntityVocab::new(extra) {
            Ok(vocab) => EntityVocabs::new(BTreeMap::from([(namespace.to_owned(), vocab)])),
            Err(e) => panic!("{e}"),
        }
    }

    fn team_vocabs(defs: &[(&str, bool)]) -> EntityVocabs {
        vocabs_for("team", defs)
    }

    #[test]
    fn a_custom_prefix_types_the_entity_node_and_serialises_as_its_id() {
        let g = build_graph_with(
            &[mem("m1", &[("entityRef", "module:auth".into())])],
            None,
            &team_vocabs(&[("module", false)]),
            &RelationDefs::new(),
        );
        let node = &g.nodes[&entity_node_id("module:auth", None)];
        assert_eq!(
            node.subtype,
            Some(EntitySubtype::Custom {
                id: "module".into(),
                actor: false
            })
        );
        let json = serde_json::to_value(node).unwrap_or_default();
        assert_eq!(json["subtype"], "module");
    }

    #[test]
    fn a_prefix_outside_the_vocabulary_leaves_the_node_untyped_with_its_slug() {
        let g = build_graph(&[mem("m1", &[("entityRef", "module:auth".into())])], None);
        let node = &g.nodes[&entity_node_id("module:auth", None)];
        assert_eq!(node.id, "entity:module:auth");
        assert_eq!(node.subtype, None);
    }

    #[test]
    fn the_dash_heuristics_do_not_type_a_node_for_a_custom_type() {
        let g = build_graph_with(
            &[mem("m1", &[("entityRef", "api-service".into())])],
            None,
            &team_vocabs(&[("service", false)]),
            &RelationDefs::new(),
        );
        assert_eq!(g.nodes[&entity_node_id("api-service", None)].subtype, None);
    }

    #[test]
    fn a_custom_actor_type_gets_the_actor_importance() {
        let g = build_graph_with(
            &[mem("m1", &[("entityRef", "bot:triage".into())])],
            None,
            &team_vocabs(&[("bot", true)]),
            &RelationDefs::new(),
        );
        let importance = g.nodes[&entity_node_id("bot:triage", None)].importance;
        assert!((importance - ACTOR_IMPORTANCE).abs() < 1e-9);
    }

    #[test]
    fn a_vocabulary_applies_only_to_its_own_namespace() {
        let g = build_graph_with(
            &[mem("m1", &[("entityRef", "module:auth".into())])],
            None,
            &vocabs_for("other", &[("module", false)]),
            &RelationDefs::new(),
        );
        assert_eq!(g.nodes[&entity_node_id("module:auth", None)].subtype, None);
    }

    #[test]
    fn people_and_agents_outrank_other_entities_and_mentions_add_weight() {
        let g = build_graph(
            &[
                mem("m1", &[("entityRef", "person:ana".into())]),
                mem("m2", &[("entityRef", "person:ana".into())]),
                mem("m3", &[("entityRef", "agent:codex".into())]),
                mem("m4", &[("entityRef", "project-atlas".into())]),
            ],
            None,
        );
        let importance = |name: &str| g.nodes[&entity_node_id(name, None)].importance;
        assert!((importance("person:ana") - 0.82).abs() < 1e-9);
        assert!((importance("agent:codex") - 0.8).abs() < 1e-9);
        assert!((importance("project-atlas") - 0.5).abs() < 1e-9);
    }

    #[test]
    fn a_declaration_survives_a_merge_onto_a_bare_canonical() {
        let resolve = |ref_: &str| {
            if ref_ == "project-atlas" {
                "atlas".to_owned()
            } else {
                ref_.to_owned()
            }
        };
        let g = build_graph(
            &[
                mem("m1", &[("entityRef", "project-atlas".into())]),
                mem("m2", &[("entityRef", "atlas".into())]),
            ],
            Some(&resolve),
        );
        assert_eq!(
            g.nodes
                .get(&entity_node_id("atlas", Some(&resolve)))
                .and_then(|node| node.subtype.clone()),
            Some(EntitySubtype::Project)
        );
    }

    #[test]
    fn a_bare_raw_ref_whose_canonical_is_typed_classifies_through_the_fallback() {
        let resolve = |ref_: &str| {
            if ref_ == "atlas" {
                "project-atlas".to_owned()
            } else {
                ref_.to_owned()
            }
        };
        let g = build_graph(
            &[mem("m1", &[("entityRef", "atlas".into())])],
            Some(&resolve),
        );
        assert_eq!(
            g.nodes
                .get(&entity_node_id("project-atlas", Some(&resolve)))
                .and_then(|node| node.subtype.clone()),
            Some(EntitySubtype::Project)
        );
    }

    #[test]
    fn declarations_vote_and_untyped_refs_abstain() {
        let resolve = |ref_: &str| ref_.trim_end_matches("-company").to_owned();
        let g = build_graph(
            &[
                mem("m1", &[("entityRef", "acme-company".into())]),
                mem("m2", &[("entityRef", "acme".into())]),
                mem("m3", &[("entityRef", "acme".into())]),
                mem("m4", &[("entityRef", "acme".into())]),
            ],
            Some(&resolve),
        );
        assert_eq!(
            g.nodes
                .get(&entity_node_id("acme", Some(&resolve)))
                .and_then(|node| node.subtype.clone()),
            Some(EntitySubtype::Company),
            "one declaration types the node"
        );
    }

    #[test]
    fn conflicting_declarations_resolve_by_majority_then_vocabulary_order() {
        let resolve = |ref_: &str| {
            ref_.trim_start_matches("project:")
                .trim_end_matches("-company")
                .to_owned()
        };
        let majority = build_graph(
            &[
                mem("m1", &[("entityRef", "x-company".into())]),
                mem("m2", &[("entityRef", "x-company".into())]),
                mem("m3", &[("entityRef", "project:x".into())]),
            ],
            Some(&resolve),
        );
        assert_eq!(
            majority
                .nodes
                .get(&entity_node_id("x", Some(&resolve)))
                .and_then(|node| node.subtype.clone()),
            Some(EntitySubtype::Company)
        );

        let tie = build_graph(
            &[
                mem("m1", &[("entityRef", "y-company".into())]),
                mem("m2", &[("entityRef", "project:y".into())]),
            ],
            Some(&resolve),
        );
        assert_eq!(
            tie.nodes
                .get(&entity_node_id("y", Some(&resolve)))
                .and_then(|node| node.subtype.clone()),
            Some(EntitySubtype::Project),
            "vocabulary order breaks the tie"
        );
    }

    #[test]
    fn an_untyped_entity_carries_no_subtype_at_all() {
        let g = build_graph(&[mem("m1", &[("entityRef", "orbit".into())])], None);
        let node = match g.nodes.get(&entity_node_id("orbit", None)) {
            Some(node) => node,
            None => panic!("the entity node is missing"),
        };
        assert_eq!(node.subtype, None);
        assert!(
            !serde_json::to_string(node)
                .unwrap_or_default()
                .contains("subtype"),
            "an absent subtype is not a serialized key"
        );
    }

    #[test]
    fn subtypes_rebuild_deterministically() {
        let corpus = [
            mem("m1", &[("entityRef", "project-a".into())]),
            mem("m2", &[("entityRef", "b-company".into())]),
        ];
        assert_eq!(
            build_graph(&corpus, None).nodes,
            build_graph(&corpus, None).nodes
        );
    }

    fn rels(items: &[(&str, &str)]) -> serde_json::Value {
        serde_json::Value::Array(
            items
                .iter()
                .map(|(kind, target)| {
                    serde_json::Value::Object(
                        vec![
                            ("type".to_owned(), (*kind).into()),
                            ("target".to_owned(), (*target).into()),
                        ]
                        .into_iter()
                        .collect(),
                    )
                })
                .collect(),
        )
    }

    fn relation_edges(g: &BuiltGraph) -> Vec<&GraphEdge> {
        g.edges
            .iter()
            .filter(|edge| edge.kind == EdgeKind::Relation)
            .collect()
    }

    fn defs_of(weight: f64, timeless: bool) -> RelationDefs {
        RelationDefs::from([(
            "depends_on".to_owned(),
            crate::graph::types::RelationDef { weight, timeless },
        )])
    }

    #[test]
    fn a_relation_runs_from_the_entity_of_its_record_to_the_target_entity() {
        let g = build_graph(
            &[mem(
                "m1",
                &[
                    ("entityRef", "module:billing".into()),
                    ("relations", rels(&[("depends_on", "Module:Auth ")])),
                ],
            )],
            None,
        );
        let edges = relation_edges(&g);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].from, "entity:module:billing");
        assert_eq!(edges[0].to, "entity:module:auth");
        assert_eq!(edges[0].label.as_deref(), Some("depends_on"));
        assert_eq!(edges[0].origin.as_deref(), Some("m1"));
        assert_eq!(edges[0].weight, None);
        assert_eq!(edges[0].timeless, None);
        let target = g.nodes.get("entity:module:auth");
        assert_eq!(target.map(|n| n.kind), Some(NodeKind::Entity));
        assert_eq!(target.map(|n| n.namespace.as_str()), Some("team"));
    }

    #[test]
    fn a_relation_without_an_entity_on_its_record_is_not_an_edge() {
        let g = build_graph(
            &[mem(
                "m1",
                &[("relations", rels(&[("depends_on", "module:auth")]))],
            )],
            None,
        );
        assert!(relation_edges(&g).is_empty());
        assert!(!g.nodes.contains_key("entity:module:auth"));
    }

    #[test]
    fn a_stamped_relation_carries_its_weight_and_the_interval_of_its_record() {
        let corpus = [mem(
            "m1",
            &[
                ("entityRef", "module:billing".into()),
                ("relations", rels(&[("depends_on", "module:auth")])),
                ("valid_at", "2026-01-01T00:00:00.000Z".into()),
                ("invalid_at", "2026-02-01T00:00:00.000Z".into()),
            ],
        )];
        let g = build_graph_with(
            &corpus,
            None,
            &EntityVocabs::default(),
            &defs_of(0.9, false),
        );
        let edges = relation_edges(&g);
        assert_eq!(edges[0].weight, Some(0.9));
        assert_eq!(edges[0].timeless, Some(false));
        assert_eq!(
            edges[0].valid_at.as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(
            edges[0].invalid_at.as_deref(),
            Some("2026-02-01T00:00:00.000Z")
        );
        let ms = |text: &str| crate::temporal::parse_instant(text).unwrap_or_default();
        let none = crate::graph::types::NodeInterval::default();
        assert!(crate::graph::validity::is_edge_valid_as_of(
            edges[0],
            &none,
            &none,
            ms("2026-01-15T00:00:00.000Z")
        ));
        assert!(!crate::graph::validity::is_edge_valid_as_of(
            edges[0],
            &none,
            &none,
            ms("2026-03-01T00:00:00.000Z")
        ));
    }

    #[test]
    fn a_timeless_relation_has_no_interval_of_its_own() {
        let corpus = [mem(
            "m1",
            &[
                ("entityRef", "module:billing".into()),
                ("relations", rels(&[("depends_on", "module:auth")])),
                ("invalid_at", "2026-02-01T00:00:00.000Z".into()),
            ],
        )];
        let g = build_graph_with(&corpus, None, &EntityVocabs::default(), &defs_of(0.6, true));
        let edges = relation_edges(&g);
        assert_eq!(edges[0].valid_at, None);
        assert_eq!(edges[0].invalid_at, None);
        assert!(edges[0].is_timeless());
    }

    #[test]
    fn two_records_asserting_one_relation_keep_one_edge_each() {
        let g = build_graph(
            &[
                mem(
                    "m1",
                    &[
                        ("entityRef", "module:billing".into()),
                        ("relations", rels(&[("depends_on", "module:auth")])),
                    ],
                ),
                mem(
                    "m2",
                    &[
                        ("entityRef", "module:billing".into()),
                        ("relations", rels(&[("depends_on", "module:auth")])),
                    ],
                ),
            ],
            None,
        );
        let origins: Vec<&str> = relation_edges(&g)
            .iter()
            .filter_map(|edge| edge.origin.as_deref())
            .collect();
        assert_eq!(origins, ["m1", "m2"]);
    }

    #[test]
    fn a_rebuild_from_frontmatter_reproduces_the_relation_edges() {
        let corpus = [
            mem(
                "m1",
                &[
                    ("entityRef", "module:billing".into()),
                    ("relations", rels(&[("depends_on", "module:auth")])),
                ],
            ),
            mem("m2", &[("entityRef", "module:auth".into())]),
        ];
        let defs = defs_of(0.7, false);
        let once = build_graph_with(&corpus, None, &EntityVocabs::default(), &defs);
        assert_eq!(
            once,
            build_graph_with(&corpus, None, &EntityVocabs::default(), &defs)
        );
        let facts: Vec<GraphFacts> = corpus.iter().filter_map(graph_facts).collect();
        assert_eq!(
            facts[0].relations,
            [("depends_on".to_owned(), "module:auth".to_owned())]
        );
        assert_eq!(
            once,
            assemble_with(&facts, None, &EntityVocabs::default(), &defs)
        );
    }

    #[test]
    fn a_forgotten_record_leaves_no_relation_in_the_live_view() {
        let live_one = mem(
            "m1",
            &[
                ("entityRef", "module:billing".into()),
                ("relations", rels(&[("depends_on", "module:auth")])),
            ],
        );
        let gone = mem(
            "m2",
            &[
                ("entityRef", "module:ledger".into()),
                ("relations", rels(&[("depends_on", "module:auth")])),
                ("status", "forgotten".into()),
            ],
        );
        let facts: Vec<GraphFacts> = [live_one, gone].iter().filter_map(graph_facts).collect();
        let key = vec!["team".to_owned()];
        let view =
            crate::graph::store::facts_view(&crate::graph::store::live_facts(&facts, &key), None);
        let origins: Vec<String> = view
            .adjacency
            .values()
            .flatten()
            .filter(|edge| edge.kind == EdgeKind::Relation)
            .filter_map(|edge| edge.origin.clone())
            .collect();
        assert!(origins.iter().all(|origin| origin == "m1"));
        assert!(!origins.is_empty());
    }

    #[test]
    fn malformed_relations_are_skipped_and_the_rest_are_trimmed() {
        let file = mem(
            "m1",
            &[(
                "relations",
                serde_json::Value::Array(vec![
                    serde_json::Value::Object(
                        vec![
                            ("type".to_owned(), " depends_on ".into()),
                            ("target".to_owned(), " module:auth ".into()),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                    serde_json::Value::Object(
                        vec![("type".to_owned(), "owned_by".into())]
                            .into_iter()
                            .collect(),
                    ),
                    serde_json::Value::Object(
                        vec![
                            ("type".to_owned(), "  ".into()),
                            ("target".to_owned(), "x".into()),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                    "stray".into(),
                ]),
            )],
        );
        assert_eq!(
            memory_relations(&file),
            [("depends_on".to_owned(), "module:auth".to_owned())]
        );
    }
}
