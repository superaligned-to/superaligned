//! Projection definitions: which part of a graph an algorithm runs on.
//!
//! A definition names the node types, the edge types with one weight per
//! type, and a temporal constraint. Weights are numbers per type, never
//! expressions. Resolving a definition over the nodes and edges of one graph
//! revision is a pure function: the same definition over the same revision
//! yields the same subgraph, in the same order, every time. No clock is read;
//! a temporal constraint carries its own instants.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::core::graph::types::{Edge, Node};
use crate::core::temporal::{is_interval_valid_as_of, parse_instant};

/// The longest name a projection can carry.
pub const MAX_NAME: usize = 64;

/// Which nodes and edges a projection keeps by when they were valid.
#[derive(Clone, Debug, PartialEq)]
pub enum Temporal {
    /// No constraint.
    Any,
    /// Valid at one instant, as written in the definition.
    AsOf(String),
    /// Valid at some point in `[from, to)`. A missing bound is open.
    Within {
        from: Option<String>,
        to: Option<String>,
    },
}

/// What a projection selects. `edge_types` maps an edge type to its weight.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionDefinition {
    pub node_types: BTreeSet<String>,
    pub edge_types: BTreeMap<String, f64>,
    pub temporal: Temporal,
}

/// A weighted edge of a resolved subgraph.
#[derive(Clone, Debug, PartialEq)]
pub struct WeightedEdge {
    pub id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub weight: f64,
}

/// A node of a resolved subgraph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubgraphNode {
    pub id: String,
    pub kind: String,
}

/// The subgraph a projection resolves to: nodes and edges sorted by id.
#[derive(Clone, Debug, PartialEq)]
pub struct Subgraph {
    pub nodes: Vec<SubgraphNode>,
    pub edges: Vec<WeightedEdge>,
}

/// Whether `name` can name a projection: 1 to 64 characters of lowercase
/// letters, digits, `_` and `-`, starting with a letter or digit.
#[must_use]
pub fn name_is_valid(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    name.len() <= MAX_NAME
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn type_names(value: &Value) -> Result<BTreeSet<String>, String> {
    let items = value
        .as_array()
        .ok_or("node_types must be an array of strings")?;
    let mut out = BTreeSet::new();
    for item in items {
        let name = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("node_types must hold non-empty strings")?;
        out.insert(name.to_owned());
    }
    if out.is_empty() {
        return Err("node_types must name at least one node type".to_owned());
    }
    Ok(out)
}

fn edge_weights(value: &Value) -> Result<BTreeMap<String, f64>, String> {
    let map = value
        .as_object()
        .ok_or("edge_types must be an object of edge type to numeric weight")?;
    let mut out = BTreeMap::new();
    for (name, weight) in map {
        let name = name.trim();
        if name.is_empty() {
            return Err("edge_types must not hold an empty type name".to_owned());
        }
        if !weight.is_number() {
            return Err(format!(
                "edge_types.{name} must be a number: weights are numbers per type, not expressions"
            ));
        }
        let w = weight
            .as_f64()
            .filter(|w| w.is_finite() && *w >= 0.0)
            .ok_or_else(|| format!("edge_types.{name} must be a finite non-negative number"))?;
        let w = if w == 0.0 { 0.0 } else { w };
        if out.insert(name.to_owned(), w).is_some() {
            return Err(format!("edge_types names {name} twice"));
        }
    }
    Ok(out)
}

fn instant_field(obj: &Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if parse_instant(s).is_none() {
                return Err(format!("temporal.{field} is not an ISO-8601 instant: {s}"));
            }
            Ok(Some(s.to_owned()))
        }
        Some(_) => Err(format!("temporal.{field} must be a string")),
    }
}

fn reject_unknown(obj: &Map<String, Value>, allowed: &[&str], ctx: &str) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{ctx} has unknown field {key}"));
        }
    }
    Ok(())
}

impl Temporal {
    fn parse(value: Option<&Value>) -> Result<Self, String> {
        let obj = match value {
            None | Some(Value::Null) => return Ok(Self::Any),
            Some(Value::Object(obj)) => obj,
            Some(_) => return Err("temporal must be an object".to_owned()),
        };
        let kind = obj
            .get("kind")
            .and_then(Value::as_str)
            .ok_or("temporal.kind must be \"any\", \"as_of\" or \"within\"")?;
        match kind {
            "any" => {
                reject_unknown(obj, &["kind"], "temporal")?;
                Ok(Self::Any)
            }
            "as_of" => {
                reject_unknown(obj, &["kind", "at"], "temporal")?;
                let at = instant_field(obj, "at")?.ok_or("temporal.at is required for as_of")?;
                Ok(Self::AsOf(at))
            }
            "within" => {
                reject_unknown(obj, &["kind", "from", "to"], "temporal")?;
                let from = instant_field(obj, "from")?;
                let to = instant_field(obj, "to")?;
                if from.is_none() && to.is_none() {
                    return Err("temporal.from or temporal.to is required for within".to_owned());
                }
                if let (Some(a), Some(b)) = (&from, &to)
                    && let (Some(a), Some(b)) = (parse_instant(a), parse_instant(b))
                    && a >= b
                {
                    return Err("temporal.from must be before temporal.to".to_owned());
                }
                Ok(Self::Within { from, to })
            }
            other => Err(format!(
                "unknown temporal kind {other:?}; expected \"any\", \"as_of\" or \"within\""
            )),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Any => json!({ "kind": "any" }),
            Self::AsOf(at) => json!({ "kind": "as_of", "at": at }),
            Self::Within { from, to } => {
                let mut out = Map::new();
                out.insert("kind".to_owned(), json!("within"));
                if let Some(from) = from {
                    out.insert("from".to_owned(), json!(from));
                }
                if let Some(to) = to {
                    out.insert("to".to_owned(), json!(to));
                }
                Value::Object(out)
            }
        }
    }

    fn admits(&self, valid_at: Option<&str>, invalid_at: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::AsOf(at) => {
                parse_instant(at).is_none_or(|ms| is_interval_valid_as_of(valid_at, invalid_at, ms))
            }
            Self::Within { from, to } => {
                // The interval [valid_at, invalid_at) meets [from, to) unless
                // valid_at is unparseable, the interval is empty, it ends at
                // or before `from`, or it starts at or after `to`.
                let valid_ms = match valid_at {
                    None => None,
                    Some(v) => match parse_instant(v) {
                        Some(ms) => Some(ms),
                        None => return false,
                    },
                };
                let invalid_ms = invalid_at.and_then(parse_instant);
                if let (Some(start), Some(end)) = (valid_ms, invalid_ms)
                    && start >= end
                {
                    return false;
                }
                if let (Some(start), Some(to_ms)) =
                    (valid_ms, to.as_deref().and_then(parse_instant))
                    && start >= to_ms
                {
                    return false;
                }
                if let (Some(from_ms), Some(end)) =
                    (from.as_deref().and_then(parse_instant), invalid_ms)
                    && end <= from_ms
                {
                    return false;
                }
                true
            }
        }
    }
}

impl ProjectionDefinition {
    /// Reads a definition from its JSON form.
    ///
    /// # Errors
    ///
    /// Names the first field that is missing, of the wrong shape, unknown, or
    /// not a plain number where a weight belongs.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let obj = value
            .as_object()
            .ok_or("a projection definition must be a JSON object")?;
        reject_unknown(obj, &["node_types", "edge_types", "temporal"], "definition")?;
        let node_types = type_names(obj.get("node_types").ok_or("node_types is required")?)?;
        let edge_types = match obj.get("edge_types") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(v) => edge_weights(v)?,
        };
        let temporal = Temporal::parse(obj.get("temporal"))?;
        Ok(Self {
            node_types,
            edge_types,
            temporal,
        })
    }

    /// The canonical JSON form: sorted types, an explicit temporal constraint.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let weights: Map<String, Value> = self
            .edge_types
            .iter()
            .map(|(k, w)| (k.clone(), json!(w)))
            .collect();
        json!({
            "node_types": self.node_types.iter().collect::<Vec<_>>(),
            "edge_types": weights,
            "temporal": self.temporal.to_value(),
        })
    }

    /// The subgraph of `nodes` and `edges`: nodes of a named type that the
    /// temporal constraint admits, and edges of a named type, admitted by it,
    /// whose two ends are both kept. Records (nodes with content) are nodes
    /// like any other. Output is sorted by id.
    #[must_use]
    pub fn resolve(&self, nodes: &[Node], edges: &[Edge]) -> Subgraph {
        let mut kept: BTreeMap<&str, &str> = BTreeMap::new();
        for node in nodes {
            if self.node_types.contains(&node.kind)
                && self
                    .temporal
                    .admits(node.valid_at.as_deref(), node.invalid_at.as_deref())
            {
                kept.insert(node.id.as_str(), node.kind.as_str());
            }
        }
        let mut weighted: BTreeMap<&str, WeightedEdge> = BTreeMap::new();
        for edge in edges {
            let Some(weight) = self.edge_types.get(&edge.kind) else {
                continue;
            };
            if kept.contains_key(edge.from.as_str())
                && kept.contains_key(edge.to.as_str())
                && self
                    .temporal
                    .admits(edge.valid_at.as_deref(), edge.invalid_at.as_deref())
            {
                weighted.insert(
                    edge.id.as_str(),
                    WeightedEdge {
                        id: edge.id.clone(),
                        kind: edge.kind.clone(),
                        from: edge.from.clone(),
                        to: edge.to.clone(),
                        weight: *weight,
                    },
                );
            }
        }
        Subgraph {
            nodes: kept
                .into_iter()
                .map(|(id, kind)| SubgraphNode {
                    id: id.to_owned(),
                    kind: kind.to_owned(),
                })
                .collect(),
            edges: weighted.into_values().collect(),
        }
    }
}

fn feed(hash: &mut Sha256, field: &str) {
    hash.update((field.len() as u64).to_le_bytes());
    hash.update(field.as_bytes());
}

impl Subgraph {
    /// SHA-256 over the sorted nodes and edges, as lowercase hex. Two
    /// resolutions of the same projection at the same revision share it.
    #[must_use]
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        for n in &self.nodes {
            hash.update(b"n");
            feed(&mut hash, &n.id);
            feed(&mut hash, &n.kind);
        }
        for e in &self.edges {
            let w = if e.weight == 0.0 { 0.0 } else { e.weight };
            hash.update(b"e");
            feed(&mut hash, &e.id);
            feed(&mut hash, &e.kind);
            feed(&mut hash, &e.from);
            feed(&mut hash, &e.to);
            hash.update(w.to_bits().to_le_bytes());
        }
        hash.finalize()
            .iter()
            .fold(String::with_capacity(64), |mut out, byte| {
                out.push_str(&format!("{byte:02x}"));
                out
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, kind: &str, valid_at: Option<&str>, invalid_at: Option<&str>) -> Node {
        Node {
            id: id.to_owned(),
            kind: kind.to_owned(),
            valid_at: valid_at.map(str::to_owned),
            invalid_at: invalid_at.map(str::to_owned),
            ..Node::default()
        }
    }

    fn edge(id: &str, kind: &str, from: &str, to: &str) -> Edge {
        Edge {
            id: id.to_owned(),
            kind: kind.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
            ..Edge::default()
        }
    }

    fn definition(value: &Value) -> ProjectionDefinition {
        ProjectionDefinition::parse(value).unwrap_or_else(|e| panic!("valid definition: {e}"))
    }

    #[test]
    fn a_definition_round_trips_in_canonical_form() {
        let def = definition(&json!({
            "node_types": ["b", "a", "a"],
            "edge_types": { "KNOWS": 2, "LIKES": 0.5 },
        }));
        let value = def.to_value();
        assert_eq!(value["node_types"], json!(["a", "b"]));
        assert_eq!(value["temporal"], json!({ "kind": "any" }));
        assert_eq!(definition(&value), def);
    }

    #[test]
    fn a_weight_must_be_a_non_negative_number_not_an_expression() {
        for bad in [
            json!("1 + 1"),
            json!(null),
            json!([1]),
            json!({ "x": 1 }),
            json!(-0.5),
        ] {
            let err = match ProjectionDefinition::parse(&json!({
                "node_types": ["a"],
                "edge_types": { "E": bad }
            })) {
                Ok(_) => panic!("expected refusal for {bad}"),
                Err(e) => e,
            };
            assert!(err.contains("edge_types.E"), "{err}");
        }
        let zero = definition(&json!({ "node_types": ["a"], "edge_types": { "E": -0.0 } }));
        assert_eq!(zero.edge_types.get("E").copied(), Some(0.0));
        assert!(zero.edge_types["E"].is_sign_positive());
    }

    #[test]
    fn malformed_definitions_name_the_field() {
        for (value, needle) in [
            (json!([]), "JSON object"),
            (json!({}), "node_types is required"),
            (json!({ "node_types": [] }), "at least one"),
            (json!({ "node_types": [1] }), "non-empty strings"),
            (
                json!({ "node_types": ["a"], "extra": 1 }),
                "unknown field extra",
            ),
            (
                json!({ "node_types": ["a"], "temporal": { "kind": "now" } }),
                "unknown temporal kind",
            ),
            (
                json!({ "node_types": ["a"], "temporal": { "kind": "as_of" } }),
                "temporal.at",
            ),
            (
                json!({ "node_types": ["a"], "temporal": { "kind": "as_of", "at": "soon" } }),
                "not an ISO-8601",
            ),
            (
                json!({ "node_types": ["a"], "temporal": { "kind": "within" } }),
                "temporal.from or temporal.to",
            ),
            (
                json!({ "node_types": ["a"], "temporal": { "kind": "within", "from": "2025-02-01", "to": "2025-01-01" } }),
                "before",
            ),
        ] {
            let err = match ProjectionDefinition::parse(&value) {
                Ok(_) => panic!("expected refusal for {value}"),
                Err(e) => e,
            };
            assert!(err.contains(needle), "{err} should contain {needle}");
        }
    }

    #[test]
    fn names_are_lowercase_slugs() {
        assert!(name_is_valid("pagerank-people_2"));
        for bad in ["", "-x", "_x", "Up", "a b", "a/b", &"a".repeat(65)] {
            assert!(!name_is_valid(bad), "{bad:?}");
        }
    }

    #[test]
    fn resolving_keeps_named_types_and_edges_between_kept_nodes() {
        let def = definition(&json!({
            "node_types": ["person"],
            "edge_types": { "knows": 3.0 },
        }));
        let nodes = [
            node("p2", "person", None, None),
            node("p1", "person", None, None),
            node("c1", "company", None, None),
        ];
        let edges = [
            edge("e2", "knows", "p2", "p1"),
            edge("e1", "knows", "p1", "p2"),
            edge("e3", "works_at", "p1", "c1"),
            edge("e4", "knows", "p1", "c1"),
        ];
        let sub = def.resolve(&nodes, &edges);
        let ids: Vec<_> = sub.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["p1", "p2"]);
        let eids: Vec<_> = sub.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(eids, ["e1", "e2"]);
        assert!(
            sub.edges
                .iter()
                .all(|e| (e.weight - 3.0).abs() < f64::EPSILON)
        );
    }

    #[test]
    fn resolving_is_independent_of_input_order() {
        let def = definition(&json!({ "node_types": ["a"], "edge_types": { "r": 1 } }));
        let nodes = [node("1", "a", None, None), node("2", "a", None, None)];
        let edges = [edge("x", "r", "1", "2"), edge("y", "r", "2", "1")];
        let forward = def.resolve(&nodes, &edges);
        let mut rn = nodes.to_vec();
        rn.reverse();
        let mut re = edges.to_vec();
        re.reverse();
        let backward = def.resolve(&rn, &re);
        assert_eq!(forward, backward);
        assert_eq!(forward.digest(), backward.digest());
        assert_eq!(forward.digest().len(), 64);
    }

    #[test]
    fn the_temporal_constraint_filters_nodes_and_edges() {
        let nodes = [
            node("old", "a", Some("2020-01-01"), Some("2021-01-01")),
            node("new", "a", Some("2024-01-01"), None),
            node("eternal", "a", None, None),
        ];
        let mut e = edge("e", "r", "new", "eternal");
        e.valid_at = Some("2025-01-01".to_owned());
        let edges = [e];

        let as_of = definition(&json!({
            "node_types": ["a"], "edge_types": { "r": 1 },
            "temporal": { "kind": "as_of", "at": "2020-06-01" },
        }));
        let ids: Vec<_> = as_of
            .resolve(&nodes, &edges)
            .nodes
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(ids, ["eternal", "old"]);

        let within = definition(&json!({
            "node_types": ["a"], "edge_types": { "r": 1 },
            "temporal": { "kind": "within", "from": "2020-06-01", "to": "2024-06-01" },
        }));
        let sub = within.resolve(&nodes, &edges);
        let ids: Vec<_> = sub.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["eternal", "new", "old"]);
        assert!(sub.edges.is_empty(), "the edge starts after the window");

        let later = definition(&json!({
            "node_types": ["a"], "edge_types": { "r": 1 },
            "temporal": { "kind": "within", "from": "2022-01-01" },
        }));
        let sub = later.resolve(&nodes, &edges);
        let ids: Vec<_> = sub.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["eternal", "new"]);
        assert_eq!(sub.edges.len(), 1);
    }
}
