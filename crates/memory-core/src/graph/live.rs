//! The live view of a namespace set, kept patchable: every edge has one owner
//! (the fact that declares it, or the thread that chains it), so a change set
//! recomputes only the owners it touches and the nodes at their ends. The
//! result is exactly what [`super::store::facts_view`] builds from scratch.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::entity_alias::AliasTable;
use crate::entity_type::{
    EntitySubtype, EntityVocabs, classify_entity_subtype_in, majority_subtype,
};
use crate::graph::build::{
    ACTOR_IMPORTANCE, ENTITY_IMPORTANCE, GraphFacts, MENTION_STEP, THREAD_NEIGHBOUR_SPAN,
    entity_node,
};
use crate::graph::traverse::GraphView;
use crate::graph::types::{
    EdgeKind, GraphEdge, GraphNode, NodeKind, RelationDefs, edge_id, entity_node_id,
    resolved_entity_ref,
};
use crate::namespaces::namespace_set;
use crate::types::MemoryLinkKind;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Owner {
    Fact(String),
    Thread(String, String),
}

#[derive(Clone, Debug, Default)]
pub struct LiveGraph {
    set: Vec<String>,
    aliases: Option<AliasTable>,
    vocabs: EntityVocabs,
    defs: RelationDefs,
    facts: HashMap<String, GraphFacts>,
    edges: BTreeMap<String, GraphEdge>,
    owned: HashMap<Owner, Vec<String>>,
    incident: HashMap<String, BTreeSet<String>>,
    by_entity: HashMap<String, BTreeSet<String>>,
    by_relto: HashMap<String, BTreeSet<String>>,
    by_target: HashMap<String, BTreeSet<String>>,
    by_thread: HashMap<(String, String), BTreeSet<String>>,
    view: GraphView,
}

fn thread_of(f: &GraphFacts) -> Option<(String, String)> {
    f.thread.as_ref().map(|t| (f.namespace.clone(), t.clone()))
}

fn targets(f: &GraphFacts) -> impl Iterator<Item = &String> {
    f.links.iter().map(|(_, t)| t).chain(f.superseded_by.iter())
}

fn memory_node(f: &GraphFacts) -> GraphNode {
    GraphNode {
        id: f.id.clone(),
        kind: NodeKind::Memory,
        namespace: f.namespace.clone(),
        valid_at: f.valid_at.clone(),
        invalid_at: f.invalid_at.clone(),
        importance: f.importance,
        subtype: None,
    }
}

impl LiveGraph {
    /// `facts` are the live facts of `key`'s namespace set.
    #[must_use]
    pub fn build<'a>(
        facts: impl IntoIterator<Item = &'a GraphFacts>,
        key: &[String],
        aliases: Option<&AliasTable>,
    ) -> Self {
        Self::build_with(
            facts,
            key,
            aliases,
            &EntityVocabs::default(),
            &RelationDefs::new(),
        )
    }

    #[must_use]
    pub fn build_with<'a>(
        facts: impl IntoIterator<Item = &'a GraphFacts>,
        key: &[String],
        aliases: Option<&AliasTable>,
        vocabs: &EntityVocabs,
        defs: &RelationDefs,
    ) -> Self {
        let mut g = Self {
            set: namespace_set(key),
            aliases: aliases.cloned(),
            vocabs: vocabs.clone(),
            defs: defs.clone(),
            ..Self::default()
        };
        for f in facts {
            g.index(f.clone());
        }
        let mut owners: Vec<Owner> = g.facts.keys().cloned().map(Owner::Fact).collect();
        owners.extend(
            g.by_thread
                .keys()
                .map(|(ns, t)| Owner::Thread(ns.clone(), t.clone())),
        );
        let mut touched = HashSet::new();
        for owner in owners {
            let fresh = g.owner_edges(&owner);
            g.place(owner, fresh, &mut touched);
        }
        let ids: Vec<String> = g.facts.keys().cloned().collect();
        let entities: Vec<String> = g
            .by_entity
            .keys()
            .chain(g.by_relto.keys())
            .cloned()
            .collect::<BTreeSet<String>>()
            .into_iter()
            .collect();
        g.view.nodes = ids
            .iter()
            .map(|id| (id.clone(), memory_node(&g.facts[id])))
            .collect();
        for e in entities {
            g.set_entity(&e);
        }
        g.relink(touched);
        g
    }

    #[must_use]
    pub fn view(&self) -> &GraphView {
        &self.view
    }

    #[must_use]
    pub fn into_view(self) -> GraphView {
        self.view
    }

    /// Applies a change set: `changed` ids whose live facts are now `fresh`
    /// (an id absent from `fresh` left the live set). `false` means the change
    /// breaks the one-owner-per-edge rule and the caller must build afresh.
    pub fn patch(&mut self, changed: &[String], fresh: Vec<GraphFacts>) -> bool {
        let mut owners: HashSet<Owner> = HashSet::new();
        let mut entities: HashSet<String> = HashSet::new();
        for id in changed {
            if let Some(old) = self.unindex(id) {
                if let Some(t) = thread_of(&old) {
                    owners.insert(Owner::Thread(t.0, t.1));
                }
                if let Some((e, _)) = self.entity_of(&old) {
                    entities.insert(e);
                }
                entities.extend(self.relation_nodes(&old).into_iter().map(|(n, _, _)| n));
            }
            self.view.nodes.remove(id);
        }
        for f in fresh {
            if let Some(t) = thread_of(&f) {
                owners.insert(Owner::Thread(t.0, t.1));
            }
            if let Some((e, _)) = self.entity_of(&f) {
                entities.insert(e);
            }
            entities.extend(self.relation_nodes(&f).into_iter().map(|(n, _, _)| n));
            self.view.nodes.insert(f.id.clone(), memory_node(&f));
            self.index(f);
        }
        for id in changed {
            owners.insert(Owner::Fact(id.clone()));
            for src in self.by_target.get(id).into_iter().flatten() {
                owners.insert(Owner::Fact(src.clone()));
            }
        }
        let mut touched = HashSet::new();
        for owner in owners {
            for id in self.owned.remove(&owner).unwrap_or_default() {
                if let Some(edge) = self.edges.remove(&id) {
                    self.unlink(&edge, &id, &mut touched);
                }
            }
            let fresh = self.owner_edges(&owner);
            if fresh.iter().any(|e| self.edges.contains_key(&edge_id(e))) {
                return false;
            }
            self.place(owner, fresh, &mut touched);
        }
        for e in entities {
            self.set_entity(&e);
        }
        self.relink(touched);
        true
    }

    fn index(&mut self, f: GraphFacts) {
        if let Some((e, _)) = self.entity_of(&f) {
            self.by_entity.entry(e).or_default().insert(f.id.clone());
        }
        for (n, _, _) in self.relation_nodes(&f) {
            self.by_relto.entry(n).or_default().insert(f.id.clone());
        }
        for t in targets(&f) {
            self.by_target
                .entry(t.clone())
                .or_default()
                .insert(f.id.clone());
        }
        if let Some(t) = thread_of(&f) {
            self.by_thread.entry(t).or_default().insert(f.id.clone());
        }
        self.facts.insert(f.id.clone(), f);
    }

    fn unindex(&mut self, id: &str) -> Option<GraphFacts> {
        let f = self.facts.remove(id)?;
        if let Some((e, _)) = self.entity_of(&f) {
            drop_member(&mut self.by_entity, &e, id);
        }
        for (n, _, _) in self.relation_nodes(&f) {
            drop_member(&mut self.by_relto, &n, id);
        }
        for t in targets(&f) {
            drop_member(&mut self.by_target, t, id);
        }
        if let Some(t) = thread_of(&f) {
            drop_member(&mut self.by_thread, &t, id);
        }
        Some(f)
    }

    fn entity_of(&self, f: &GraphFacts) -> Option<(String, Option<EntitySubtype>)> {
        let raw = f.entity.as_deref()?;
        let table = self.aliases.as_ref();
        let by_table = |r: &str| table.map_or_else(|| r.to_owned(), |t| t.resolve(r));
        let resolve = table.map(|_| &by_table as &dyn Fn(&str) -> String);
        let vocab = self.vocabs.for_namespace(&f.namespace);
        let subtype = classify_entity_subtype_in(vocab, raw)
            .or_else(|| classify_entity_subtype_in(vocab, &resolved_entity_ref(raw, resolve)));
        Some((entity_node_id(raw, resolve), subtype))
    }

    fn relation_nodes(&self, f: &GraphFacts) -> Vec<(String, Option<EntitySubtype>, String)> {
        if f.entity.is_none() {
            return Vec::new();
        }
        let table = self.aliases.as_ref();
        let by_table = |r: &str| table.map_or_else(|| r.to_owned(), |t| t.resolve(r));
        let resolve = table.map(|_| &by_table as &dyn Fn(&str) -> String);
        let vocab = self.vocabs.for_namespace(&f.namespace);
        f.relations
            .iter()
            .map(|(label, target)| {
                let subtype = classify_entity_subtype_in(vocab, target).or_else(|| {
                    classify_entity_subtype_in(vocab, &resolved_entity_ref(target, resolve))
                });
                (entity_node_id(target, resolve), subtype, label.clone())
            })
            .collect()
    }

    fn owner_edges(&self, owner: &Owner) -> Vec<GraphEdge> {
        let mut out: BTreeMap<String, GraphEdge> = BTreeMap::new();
        let mut add = |edge: GraphEdge| {
            if edge.from == edge.to {
                return;
            }
            let key = edge_id(&edge);
            if out.get(&key).is_none_or(|p| p.confidence < edge.confidence) {
                out.insert(key, edge);
            }
        };
        match owner {
            Owner::Fact(id) => {
                let Some(f) = self.facts.get(id) else {
                    return Vec::new();
                };
                if let Some((e, _)) = self.entity_of(f) {
                    for (to, _, label) in self.relation_nodes(f) {
                        let mut edge =
                            GraphEdge::relation(e.clone(), to, &label, id, self.defs.get(&label))
                                .confident(f.confidence);
                        if !edge.is_timeless() {
                            edge = edge.between(f.valid_at.clone(), f.invalid_at.clone());
                        }
                        add(edge);
                    }
                    add(GraphEdge::new(id.clone(), e, EdgeKind::About));
                }
                for (kind, target) in &f.links {
                    let Some(t) = self.facts.get(target) else {
                        continue;
                    };
                    let mut edge = GraphEdge::new(
                        id.clone(),
                        target.clone(),
                        match kind {
                            MemoryLinkKind::Supports => EdgeKind::Supports,
                            MemoryLinkKind::Contradicts => EdgeKind::Contradicts,
                            MemoryLinkKind::Elaborates => EdgeKind::Elaborates,
                            MemoryLinkKind::Corrects => EdgeKind::Corrects,
                        },
                    )
                    .confident(f.confidence);
                    edge.bidirectional =
                        *kind == MemoryLinkKind::Contradicts && t.namespace == f.namespace;
                    add(edge);
                }
                if let Some(s) = f.superseded_by.as_deref()
                    && self.facts.contains_key(s)
                {
                    add(GraphEdge::new(s, id.clone(), EdgeKind::Supersedes));
                }
            }
            Owner::Thread(ns, thread) => {
                let mut bucket: Vec<&GraphFacts> = self
                    .by_thread
                    .get(&(ns.clone(), thread.clone()))
                    .into_iter()
                    .flatten()
                    .filter_map(|id| self.facts.get(id))
                    .collect();
                bucket.sort_by(|a, b| {
                    let (at, bt) = (a.created_ms.unwrap_or(0.0), b.created_ms.unwrap_or(0.0));
                    if at != bt {
                        return at.partial_cmp(&bt).unwrap_or(std::cmp::Ordering::Equal);
                    }
                    a.id.cmp(&b.id)
                });
                for (i, f) in bucket.iter().enumerate() {
                    for step in 1..=THREAD_NEIGHBOUR_SPAN {
                        let Some(next) = bucket.get(i + step) else {
                            break;
                        };
                        add(
                            GraphEdge::new(f.id.clone(), next.id.clone(), EdgeKind::CoOccurs)
                                .confident(1.0 / (step as f64 + 1.0)),
                        );
                    }
                }
            }
        }
        out.into_values().collect()
    }

    fn place(&mut self, owner: Owner, edges: Vec<GraphEdge>, touched: &mut HashSet<String>) {
        let mut ids = Vec::with_capacity(edges.len());
        for edge in edges {
            let id = edge_id(&edge);
            touched.insert(edge.from.clone());
            self.incident
                .entry(edge.from.clone())
                .or_default()
                .insert(id.clone());
            if edge.bidirectional {
                touched.insert(edge.to.clone());
                self.incident
                    .entry(edge.to.clone())
                    .or_default()
                    .insert(id.clone());
            }
            self.edges.insert(id.clone(), edge);
            ids.push(id);
        }
        if !ids.is_empty() {
            self.owned.insert(owner, ids);
        }
    }

    fn unlink(&mut self, edge: &GraphEdge, id: &str, touched: &mut HashSet<String>) {
        for node in [&edge.from, &edge.to] {
            touched.insert(node.clone());
            drop_member(&mut self.incident, node, id);
        }
    }

    fn set_entity(&mut self, e: &str) {
        let named: Vec<&GraphFacts> = self
            .by_entity
            .get(e)
            .into_iter()
            .flatten()
            .filter_map(|id| self.facts.get(id))
            .collect();
        let pointed: Vec<&GraphFacts> = self
            .by_relto
            .get(e)
            .into_iter()
            .flatten()
            .filter_map(|id| self.facts.get(id))
            .collect();
        if named.is_empty() && pointed.is_empty() {
            self.view.nodes.remove(e);
            return;
        }
        let rank = |ns: &str| self.set.iter().position(|s| s == ns).unwrap_or(usize::MAX);
        let mut namespace: Option<&str> = None;
        let mut declared = Vec::new();
        for f in named.iter().chain(&pointed) {
            if namespace.is_none_or(|ns| rank(&f.namespace) < rank(ns)) {
                namespace = Some(&f.namespace);
            }
        }
        for f in &named {
            if let Some((_, Some(s))) = self.entity_of(f) {
                declared.push(s);
            }
        }
        for f in &pointed {
            for (n, subtype, _) in self.relation_nodes(f) {
                if n == e
                    && let Some(s) = subtype
                {
                    declared.push(s);
                }
            }
        }
        let subtype = majority_subtype(&declared);
        let base = if subtype.as_ref().is_some_and(EntitySubtype::is_actor) {
            ACTOR_IMPORTANCE
        } else {
            ENTITY_IMPORTANCE
        };
        let mut node = entity_node(e, namespace.unwrap_or_default());
        node.importance = (base + MENTION_STEP * named.len().saturating_sub(1) as f64).min(1.0);
        node.subtype = subtype;
        self.view.nodes.insert(e.to_owned(), node);
    }

    fn relink(&mut self, touched: HashSet<String>) {
        for node in touched {
            match self.incident.get(&node).filter(|s| !s.is_empty()) {
                Some(ids) => {
                    let list = ids
                        .iter()
                        .filter_map(|id| self.edges.get(id))
                        .cloned()
                        .collect();
                    self.view.adjacency.insert(node, list);
                }
                None => {
                    self.view.adjacency.remove(&node);
                }
            }
        }
    }
}

fn drop_member<K: std::hash::Hash + Eq + Clone + std::borrow::Borrow<Q>, Q>(
    map: &mut HashMap<K, BTreeSet<String>>,
    key: &Q,
    id: &str,
) where
    Q: std::hash::Hash + Eq + ?Sized,
{
    if let Some(set) = map.get_mut(key) {
        set.remove(id);
        if set.is_empty() {
            map.remove(key);
        }
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
