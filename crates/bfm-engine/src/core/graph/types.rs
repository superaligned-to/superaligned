//! The graph's node and edge types.
//!
//! Every edge kind answers a different question during traversal, which is
//! what makes per-kind weights mean anything; a catch-all "related to" would
//! connect everything to everything and turn the weights back into noise. The
//! kinds, their weights and timelessness come from the vocabulary; the engine
//! names only its lifecycle and generic relation edges.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::core::types::MemoryFrontmatter;
use crate::core::vocab::Vocabulary;

pub const SUPERSEDES: &str = "supersedes";
pub const RELATION: &str = "relation";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: String,
    /// Traversable in both directions. Co-occurrence is.
    pub bidirectional: bool,
    /// How sure we are the edge exists at all, distinct from how much it is
    /// worth.
    pub confidence: f64,
    /// Event-time lower bound for the relationship itself. Derived when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<String>,
    /// Event-time upper bound, exclusive. Derived when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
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

    /// Writes the vocabulary's weight and timelessness onto the edge; a label
    /// the vocabulary defines overrides its kind's.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeKind {
    Memory,
    Entity,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    /// Entity nodes have no memory behind them; they exist to join memories.
    pub kind: NodeKind,
    pub namespace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<String>,
    pub importance: f64,
    /// The declared kind of an entity node, when its refs say so. Appended
    /// last, matching the `{...node, subtype}` the Node builder writes, and
    /// absent when untyped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtype: Option<String>,
}

/// A node as a graph stores it. `kind` is its type in the graph's ontology;
/// the id is minted and says nothing about the kind.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub properties: Map<String, Value>,
    /// The text of a record; entity nodes carry none.
    pub content: Option<String>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

/// An edge as a graph stores it, between two nodes of the same graph.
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

pub const ENTITY_PREFIX: &str = "entity:";

/// `resolve` folds aliased names onto one identity. Without it two spellings of
/// the same thing are two nodes, which is how `orbit` and
/// `project:orbit` sat unconnected in a graph that had every fact to link
/// them.
#[must_use]
pub fn entity_node_id(entity_ref: &str, resolve: Option<&dyn Fn(&str) -> String>) -> String {
    format!(
        "{ENTITY_PREFIX}{}",
        resolved_entity_ref(entity_ref, resolve)
    )
}

/// The canonical spelling behind an entity node id, for classification.
#[must_use]
pub fn resolved_entity_ref(entity_ref: &str, resolve: Option<&dyn Fn(&str) -> String>) -> String {
    let normalized = entity_ref.trim().to_lowercase();
    match resolve {
        Some(resolve) => resolve(&normalized),
        None => normalized,
    }
}

/// Stable identity for an edge, so a rebuild does not accumulate duplicates.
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
    fn a_node_serialises_without_absent_interval_or_subtype_keys() {
        let node = GraphNode {
            id: "m1".to_owned(),
            kind: NodeKind::Memory,
            namespace: "team".to_owned(),
            valid_at: None,
            invalid_at: None,
            importance: 0.4,
            subtype: None,
        };
        assert_eq!(
            serde_json::to_string(&node).unwrap_or_else(|error| panic!("{error}")),
            "{\"id\":\"m1\",\"kind\":\"memory\",\"namespace\":\"team\",\"importance\":0.4}"
        );
        let entity = GraphNode {
            subtype: Some("project".to_owned()),
            kind: NodeKind::Entity,
            ..node
        };
        assert_eq!(
            serde_json::to_string(&entity).unwrap_or_else(|error| panic!("{error}")),
            "{\"id\":\"m1\",\"kind\":\"entity\",\"namespace\":\"team\",\"importance\":0.4,\"subtype\":\"project\"}"
        );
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

    #[test]
    fn an_edge_without_a_relation_serialises_as_it_always_did() {
        let plain = serde_json::to_string(&GraphEdge::new("a", "b", "about"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            plain,
            "{\"from\":\"a\",\"to\":\"b\",\"kind\":\"about\",\"bidirectional\":true,\"confidence\":1.0}"
        );
        let relation = serde_json::to_string(&GraphEdge::relation("a", "b", "depends_on", "m1"))
            .unwrap_or_else(|error| panic!("{error}"));
        assert!(relation.contains("\"label\":\"depends_on\""));
        assert!(relation.contains("\"origin\":\"m1\""));
        let back: GraphEdge =
            serde_json::from_str(&plain).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(back, GraphEdge::new("a", "b", "about"));
    }
}
