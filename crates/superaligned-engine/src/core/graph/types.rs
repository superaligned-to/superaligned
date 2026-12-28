use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::core::types::MemoryFrontmatter;
use crate::core::vocab::Vocabulary;

pub const SUPERSEDES: &str = "supersedes";
pub const RELATION: &str = "relation";

#[derive(Clone, Debug, PartialEq)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub bidirectional: bool,
    pub confidence: f64,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub label: Option<String>,
    pub origin: Option<String>,
    pub weight: Option<f64>,
    pub timeless: Option<bool>,
}

impl GraphEdge {
    #[must_use]
    pub fn new(from: impl Into<String>, to: impl Into<String>, kind: &str) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            kind: kind.to_owned(),
            bidirectional: true,
            confidence: 1.0,
            valid_at: None,
            invalid_at: None,
            label: None,
            origin: None,
            weight: None,
            timeless: None,
        }
    }

    #[must_use]
    pub fn relation(
        from: impl Into<String>,
        to: impl Into<String>,
        label: &str,
        origin: &str,
    ) -> Self {
        let mut edge = Self::new(from, to, RELATION);
        edge.label = Some(label.to_owned());
        edge.origin = Some(origin.to_owned());
        edge
    }

    #[must_use]
    pub fn stamped(mut self, vocab: &Vocabulary) -> Self {
        let def = self.label.as_deref().and_then(|l| vocab.labelled(l));
        self.weight = Some(def.map_or_else(|| vocab.weight(&self.kind), |d| d.weight));
        self.timeless = Some(def.map_or_else(|| vocab.timeless(&self.kind), |d| d.timeless));
        self
    }

    #[must_use]
    pub fn weight_of(&self) -> f64 {
        self.weight.unwrap_or(0.5)
    }

    #[must_use]
    pub fn is_timeless(&self) -> bool {
        self.timeless.unwrap_or(false)
    }

    #[must_use]
    pub fn one_way(mut self) -> Self {
        self.bidirectional = false;
        self
    }

    #[must_use]
    pub fn confident(mut self, confidence: f64) -> Self {
        self.confidence = confidence;
        self
    }

    #[must_use]
    pub fn between(mut self, valid_at: Option<String>, invalid_at: Option<String>) -> Self {
        self.valid_at = valid_at;
        self.invalid_at = invalid_at;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeKind {
    Memory,
    Entity,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphNode {
    pub id: String,
    pub kind: NodeKind,
    pub namespace: String,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub importance: f64,
    pub subtype: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub properties: Map<String, Value>,
    pub content: Option<String>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edge {
    pub id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphStats {
    pub revision: i64,
    pub nodes: u64,
    pub edges: u64,
    pub untyped_nodes: u64,
    pub node_types: BTreeMap<String, u64>,
    pub edge_types: BTreeMap<String, u64>,
    pub agents: BTreeMap<String, u64>,
    pub node_statuses: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GraphGcReport {
    pub orphan_turns_pruned: u64,
    pub co_occurs_edges_removed: u64,
    pub duplicate_nodes_merged: u64,
    pub prefixed_nodes_normalized: u64,
    pub edges_rewired: u64,
    pub edges_deduplicated: u64,
    pub memories_promoted: u64,
    pub empty_memories_closed: u64,
}

impl GraphGcReport {
    #[must_use]
    pub fn has_changes(&self) -> bool {
        self.orphan_turns_pruned > 0
            || self.co_occurs_edges_removed > 0
            || self.duplicate_nodes_merged > 0
            || self.prefixed_nodes_normalized > 0
            || self.memories_promoted > 0
            || self.empty_memories_closed > 0
    }
}

pub const ENTITY_PREFIX: &str = "entity:";

#[must_use]
pub fn entity_node_id(entity_ref: &str, resolve: Option<&dyn Fn(&str) -> String>) -> String {
    format!(
        "{ENTITY_PREFIX}{}",
        resolved_entity_ref(entity_ref, resolve)
    )
}

#[must_use]
pub fn resolved_entity_ref(entity_ref: &str, resolve: Option<&dyn Fn(&str) -> String>) -> String {
    let normalized = entity_ref.trim().to_lowercase();
    match resolve {
        Some(resolve) => resolve(&normalized),
        None => normalized,
    }
}

#[must_use]
pub fn edge_id(edge: &GraphEdge) -> String {
    match (&edge.label, &edge.origin) {
        (Some(label), Some(origin)) => format!(
            "{}\u{0}{}:{}:{}\u{0}{}",
            edge.from, edge.kind, label, origin, edge.to
        ),
        _ => format!("{}\u{0}{}\u{0}{}", edge.from, edge.kind, edge.to),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeInterval {
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
}

#[must_use]
pub fn node_interval_of(fm: &MemoryFrontmatter) -> NodeInterval {
    NodeInterval {
        valid_at: fm.valid_at().map(str::to_owned),
        invalid_at: fm.invalid_at().map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_ids_fold_case_and_whitespace_and_follow_the_merge_table() {
        assert_eq!(entity_node_id("Acme", None), "entity:acme");
        assert_eq!(entity_node_id("  ACME  ", None), "entity:acme");
        let resolve = |ref_: &str| ref_.replace("project:", "");
        assert_eq!(
            entity_node_id("project:orbit", Some(&resolve)),
            "entity:orbit"
        );
        assert_eq!(resolved_entity_ref(" Orbit ", None), "orbit");
    }

    #[test]
    fn the_edge_id_is_the_node_wire_join_in_kind_order() {
        let edge = GraphEdge::new("a", "b", "supports");
        assert_eq!(edge_id(&edge), "a\u{0}supports\u{0}b");
        let other = GraphEdge::new("b", "a", "supports");
        assert_ne!(edge_id(&edge), edge_id(&other), "direction is identity");
    }

    #[test]
    fn a_node_interval_carries_only_the_bounds_a_record_declares() {
        let mut fm = crate::core::types::MemoryFrontmatter::new(
            "m1",
            "fact",
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "team",
        );
        assert_eq!(node_interval_of(&fm).valid_at, None);
        fm.set("valid_at", "2026-03-01T00:00:00.000Z");
        assert_eq!(
            node_interval_of(&fm).valid_at.as_deref(),
            Some("2026-03-01T00:00:00.000Z")
        );
        assert_eq!(node_interval_of(&fm).invalid_at, None);
    }

    #[test]
    fn a_relation_edge_is_identified_by_its_label_and_origin() {
        let a = GraphEdge::relation("x", "y", "depends_on", "m1");
        let b = GraphEdge::relation("x", "y", "depends_on", "m2");
        let c = GraphEdge::relation("x", "y", "owned_by", "m1");
        assert_ne!(edge_id(&a), edge_id(&b));
        assert_ne!(edge_id(&a), edge_id(&c));
        assert_eq!(edge_id(&a), edge_id(&a.clone()));
        assert_eq!(a.kind, RELATION);
        let a = a.stamped(&crate::core::vocab::defaults());
        assert_eq!(a.weight_of(), 0.5);
        assert!(!a.is_timeless());
    }
}
