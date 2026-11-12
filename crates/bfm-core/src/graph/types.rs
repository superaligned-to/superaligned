//! The graph's closed vocabulary and node/edge types (ported from
//! `apps/server/src/graph/types.ts`).
//!
//! A small, closed edge vocabulary. Every type here answers a different
//! question during traversal, which is what makes per-type weights mean
//! anything; a catch-all "related to" would connect everything to everything
//! and turn the weights back into noise.
//!
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::entity_type::EntitySubtype;
use crate::js_text::{js_to_lowercase, js_trim};
use crate::types::MemoryFrontmatter;

pub const EDGE_KINDS: [EdgeKind; 7] = [
    EdgeKind::About,
    EdgeKind::Supports,
    EdgeKind::Contradicts,
    EdgeKind::Elaborates,
    EdgeKind::Corrects,
    EdgeKind::CoOccurs,
    EdgeKind::Supersedes,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    About,
    Supports,
    Contradicts,
    Elaborates,
    Corrects,
    CoOccurs,
    Supersedes,
    Relation,
}

impl EdgeKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            EdgeKind::About => "about",
            EdgeKind::Supports => "supports",
            EdgeKind::Contradicts => "contradicts",
            EdgeKind::Elaborates => "elaborates",
            EdgeKind::Corrects => "corrects",
            EdgeKind::CoOccurs => "co_occurs",
            EdgeKind::Supersedes => "supersedes",
            EdgeKind::Relation => "relation",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "about" => EdgeKind::About,
            "supports" => EdgeKind::Supports,
            "contradicts" => EdgeKind::Contradicts,
            "elaborates" => EdgeKind::Elaborates,
            "corrects" => EdgeKind::Corrects,
            "co_occurs" => EdgeKind::CoOccurs,
            "supersedes" => EdgeKind::Supersedes,
            "relation" => EdgeKind::Relation,
            _ => return None,
        })
    }
}

/// How much relevance survives one hop of each kind. A contradiction is worth
/// following because it changes the answer; a co-occurrence is the weakest
/// thing worth keeping at all.
#[must_use]
pub const fn edge_weight(kind: EdgeKind) -> f64 {
    match kind {
        EdgeKind::About => 0.7,
        EdgeKind::Supports => 0.8,
        EdgeKind::Contradicts => 0.85,
        EdgeKind::Elaborates => 0.75,
        EdgeKind::Corrects => 0.9,
        EdgeKind::CoOccurs => 0.35,
        EdgeKind::Supersedes => 0.6,
        EdgeKind::Relation => 0.5,
    }
}

/// Whether the relationship itself has a lifespan.
///
/// Every kind here is a statement about records rather than about the world,
/// so all of them are timeless; a world relationship of the "worked at" kind
/// is the case that would need the other branch and none is derived yet. The
/// table stays a table (rather than a constant `true`) so the day one arrives
/// it has a home.
#[must_use]
pub const fn is_timeless_kind(_kind: EdgeKind) -> bool {
    match _kind {
        EdgeKind::About
        | EdgeKind::Supports
        | EdgeKind::Contradicts
        | EdgeKind::Elaborates
        | EdgeKind::Corrects
        | EdgeKind::CoOccurs
        | EdgeKind::Supersedes => true,
        EdgeKind::Relation => false,
    }
}

/// The recorded timelessness table, in the same shape the Node const has.
#[must_use]
pub fn edge_timeless() -> [(EdgeKind, bool); 7] {
    EDGE_KINDS.map(|kind| (kind, is_timeless_kind(kind)))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RelationDef {
    pub weight: f64,
    pub timeless: bool,
}

pub type RelationDefs = BTreeMap<String, RelationDef>;

impl GraphEdge {
    #[must_use]
    pub fn new(from: impl Into<String>, to: impl Into<String>, kind: EdgeKind) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            kind,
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
        def: Option<&RelationDef>,
    ) -> Self {
        let mut edge = Self::new(from, to, EdgeKind::Relation);
        edge.label = Some(label.to_owned());
        edge.origin = Some(origin.to_owned());
        edge.weight = def.map(|d| d.weight);
        edge.timeless = def.map(|d| d.timeless);
        edge
    }

    #[must_use]
    pub fn weight_of(&self) -> f64 {
        self.weight.unwrap_or_else(|| edge_weight(self.kind))
    }

    #[must_use]
    pub fn is_timeless(&self) -> bool {
        self.timeless.unwrap_or_else(|| is_timeless_kind(self.kind))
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
    pub subtype: Option<EntitySubtype>,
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
    let normalized = js_to_lowercase(js_trim(entity_ref));
    match resolve {
        Some(resolve) => resolve(&normalized),
        None => normalized,
    }
}

#[must_use]
pub fn is_entity_node(id: &str) -> bool {
    id.starts_with(ENTITY_PREFIX)
}

/// Stable identity for an edge, so a rebuild does not accumulate duplicates.
#[must_use]
pub fn edge_id(edge: &GraphEdge) -> String {
    match (&edge.label, &edge.origin) {
        (Some(label), Some(origin)) => format!(
            "{}\u{0}{}:{}:{}\u{0}{}",
            edge.from,
            edge.kind.as_str(),
            label,
            origin,
            edge.to
        ),
        _ => format!("{}\u{0}{}\u{0}{}", edge.from, edge.kind.as_str(), edge.to),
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
    fn the_edge_vocabulary_is_closed_and_ordered() {
        assert_eq!(EDGE_KINDS.len(), 7);
        assert_eq!(
            EDGE_KINDS.map(EdgeKind::as_str),
            [
                "about",
                "supports",
                "contradicts",
                "elaborates",
                "corrects",
                "co_occurs",
                "supersedes"
            ]
        );
        for kind in EDGE_KINDS {
            assert_eq!(EdgeKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(EdgeKind::parse("related_to"), None);
    }

    #[test]
    fn the_weights_are_the_recorded_table() {
        assert_eq!(edge_weight(EdgeKind::About), 0.7);
        assert_eq!(edge_weight(EdgeKind::Supports), 0.8);
        assert_eq!(edge_weight(EdgeKind::Contradicts), 0.85);
        assert_eq!(edge_weight(EdgeKind::Elaborates), 0.75);
        assert_eq!(edge_weight(EdgeKind::Corrects), 0.9);
        assert_eq!(edge_weight(EdgeKind::CoOccurs), 0.35);
        assert_eq!(edge_weight(EdgeKind::Supersedes), 0.6);
    }

    #[test]
    fn every_declared_kind_has_a_timelessness_answer() {
        let table = edge_timeless();
        assert_eq!(table.len(), EDGE_KINDS.len());
        for (kind, timeless) in table {
            assert!(
                timeless,
                "{} is timeless in the recorded table",
                kind.as_str()
            );
        }
    }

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
        assert!(is_entity_node("entity:acme"));
        assert!(!is_entity_node("mem-1"));
    }

    #[test]
    fn the_edge_id_is_the_node_wire_join_in_kind_order() {
        let edge = GraphEdge::new("a", "b", EdgeKind::Supports);
        assert_eq!(edge_id(&edge), "a\u{0}supports\u{0}b");
        let other = GraphEdge::new("b", "a", EdgeKind::Supports);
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
            subtype: Some(EntitySubtype::Project),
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
        let mut fm = crate::types::MemoryFrontmatter::new(
            "m1",
            crate::types::MemoryCategory::Fact,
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
        let a = GraphEdge::relation("x", "y", "depends_on", "m1", None);
        let b = GraphEdge::relation("x", "y", "depends_on", "m2", None);
        let c = GraphEdge::relation("x", "y", "owned_by", "m1", None);
        assert_ne!(edge_id(&a), edge_id(&b));
        assert_ne!(edge_id(&a), edge_id(&c));
        assert_eq!(edge_id(&a), edge_id(&a.clone()));
        assert_eq!(a.kind, EdgeKind::Relation);
        assert_eq!(EdgeKind::parse("relation"), Some(EdgeKind::Relation));
        assert_eq!(a.weight_of(), edge_weight(EdgeKind::Relation));
        assert!(!a.is_timeless());
    }

    #[test]
    fn an_edge_without_a_relation_serialises_as_it_always_did() {
        let plain = serde_json::to_string(&GraphEdge::new("a", "b", EdgeKind::About))
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            plain,
            "{\"from\":\"a\",\"to\":\"b\",\"kind\":\"about\",\"bidirectional\":true,\"confidence\":1.0}"
        );
        let relation =
            serde_json::to_string(&GraphEdge::relation("a", "b", "depends_on", "m1", None))
                .unwrap_or_else(|error| panic!("{error}"));
        assert!(relation.contains("\"label\":\"depends_on\""));
        assert!(relation.contains("\"origin\":\"m1\""));
        let back: GraphEdge =
            serde_json::from_str(&plain).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(back, GraphEdge::new("a", "b", EdgeKind::About));
    }
}
