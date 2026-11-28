//! Node visibility, text extraction, and structured filters for the query routes.
//!
//! A node is a search result only while it is current: not retracted
//! (archived or forgotten, which no instant restores) and inside its validity
//! interval at the instant asked about. Both rules are the memory predicates,
//! applied to the node's properties, so a record and a memory never disagree.

use std::borrow::Cow;
use std::cmp::Ordering;

use serde_json::{Map, Value};

use crate::core::graph::types::Node;
use crate::core::temporal::{is_current, is_indexable};
use crate::core::types::MemoryFrontmatter;

const LIFECYCLE_STAMP_KEYS: [&str; 6] = [
    "archivedAt",
    "forgottenAt",
    "supersededAt",
    "supersededBy",
    "supersessionCause",
    "retractionReason",
];

fn frontmatter_of(node: &Node) -> MemoryFrontmatter {
    let mut fm = MemoryFrontmatter::from_entries(
        node.properties
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    if let Some(valid_at) = &node.valid_at {
        fm.set("valid_at", valid_at.clone());
    }
    if let Some(invalid_at) = &node.invalid_at {
        fm.set("invalid_at", invalid_at.clone());
    }
    fm
}

/// Whether `node` may appear in a result computed as of `as_of_ms`.
#[must_use]
pub fn is_visible(node: &Node, as_of_ms: f64) -> bool {
    is_current(&frontmatter_of(node), as_of_ms)
}

/// Whether `node` belongs in a search index at all, at any instant.
#[must_use]
pub fn is_searchable(node: &Node) -> bool {
    is_indexable(&frontmatter_of(node))
}

fn collect_strings(val: &Value, parts: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_owned());
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_strings(item, parts);
            }
        }
        Value::Object(map) => {
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            for key in keys {
                if let Some(child) = map.get(key) {
                    collect_strings(child, parts);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Text indexed by BM25 for `node`: memory records use `content`; entity/graph
/// nodes without `content` index the deterministic concatenation of string
/// values in `properties` (excluding lifecycle stamps).
#[must_use]
pub fn text_of(node: &Node) -> Option<Cow<'_, str>> {
    if let Some(content) = node.content.as_deref() {
        return Some(Cow::Borrowed(content));
    }
    let mut keys: Vec<&str> = node
        .properties
        .keys()
        .map(String::as_str)
        .filter(|k| !LIFECYCLE_STAMP_KEYS.contains(k))
        .collect();
    keys.sort_unstable();
    let mut parts = Vec::new();
    for key in keys {
        if let Some(val) = node.properties.get(key) {
            collect_strings(val, &mut parts);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(Cow::Owned(parts.join(" ")))
    }
}

/// One comparison against a property.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmp {
    Eq(Value),
    Ne(Value),
    Gt(Value),
    Gte(Value),
    Lt(Value),
    Lte(Value),
    In(Vec<Value>),
    Exists(bool),
    Prefix(String),
}

/// All comparisons on one property path; every one must hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    pub path: String,
    pub cmps: Vec<Cmp>,
}

fn parse_op(op: &str, value: &Value) -> Result<Cmp, String> {
    Ok(match op {
        "$eq" => Cmp::Eq(value.clone()),
        "$ne" => Cmp::Ne(value.clone()),
        "$gt" => Cmp::Gt(value.clone()),
        "$gte" => Cmp::Gte(value.clone()),
        "$lt" => Cmp::Lt(value.clone()),
        "$lte" => Cmp::Lte(value.clone()),
        "$in" => Cmp::In(
            value
                .as_array()
                .ok_or_else(|| "$in needs an array".to_owned())?
                .clone(),
        ),
        "$exists" => Cmp::Exists(
            value
                .as_bool()
                .ok_or_else(|| "$exists needs a boolean".to_owned())?,
        ),
        "$prefix" => Cmp::Prefix(
            value
                .as_str()
                .ok_or_else(|| "$prefix needs a string".to_owned())?
                .to_owned(),
        ),
        other => return Err(format!("unknown filter operator {other}")),
    })
}

/// Parses a `where` object: `{"name": "Ada"}` is equality, and
/// `{"age": {"$gte": 30, "$lt": 40}}` combines operators.
///
/// # Errors
///
/// Names the property and operator that is not understood.
pub fn parse_where(filter: &Map<String, Value>) -> Result<Vec<Condition>, String> {
    let mut out = Vec::with_capacity(filter.len());
    for (path, spec) in filter {
        if path.trim().is_empty() {
            return Err("where: property path must not be empty".to_owned());
        }
        let cmps = match spec {
            Value::Object(ops) if ops.keys().any(|k| k.starts_with('$')) => ops
                .iter()
                .map(|(op, value)| {
                    parse_op(op, value).map_err(|why| format!("where.{path}: {why}"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            other => vec![Cmp::Eq(other.clone())],
        };
        out.push(Condition {
            path: path.clone(),
            cmps,
        });
    }
    Ok(out)
}

/// The value at `path`: an exact key first, then dotted descent.
#[must_use]
pub fn lookup<'a>(properties: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    if let Some(value) = properties.get(path) {
        return Some(value);
    }
    let mut parts = path.split('.');
    let mut cur = properties.get(parts.next()?)?;
    for part in parts {
        cur = cur.as_object()?.get(part)?;
    }
    Some(cur)
}

fn compare_numbers(x: &serde_json::Number, y: &serde_json::Number) -> Option<Ordering> {
    if let (Some(a), Some(b)) = (x.as_i64(), y.as_i64()) {
        return Some(a.cmp(&b));
    }
    if let (Some(a), Some(b)) = (x.as_u64(), y.as_u64()) {
        return Some(a.cmp(&b));
    }
    x.as_f64()?.partial_cmp(&y.as_f64()?)
}

/// Numbers compare with numbers and strings with strings; anything else has no
/// order, so a range comparison across types never matches.
#[must_use]
pub fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => compare_numbers(x, y),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => compare_numbers(x, y) == Some(Ordering::Equal),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(l, r)| values_equal(l, r))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|yv| values_equal(v, yv)))
        }
        _ => a == b,
    }
}

fn holds(found: Option<&Value>, cmp: &Cmp) -> bool {
    match cmp {
        Cmp::Exists(want) => found.is_some_and(|v| !v.is_null()) == *want,
        Cmp::Eq(want) => found.is_some_and(|v| values_equal(v, want)),
        Cmp::Ne(want) => found.is_none_or(|v| !values_equal(v, want)),
        Cmp::In(set) => found.is_some_and(|v| set.iter().any(|item| values_equal(v, item))),
        Cmp::Prefix(p) => found
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with(p.as_str())),
        Cmp::Gt(w) => found.and_then(|v| compare(v, w)) == Some(Ordering::Greater),
        Cmp::Gte(w) => matches!(
            found.and_then(|v| compare(v, w)),
            Some(Ordering::Greater | Ordering::Equal)
        ),
        Cmp::Lt(w) => found.and_then(|v| compare(v, w)) == Some(Ordering::Less),
        Cmp::Lte(w) => matches!(
            found.and_then(|v| compare(v, w)),
            Some(Ordering::Less | Ordering::Equal)
        ),
    }
}

/// Whether `properties` satisfies every condition.
#[must_use]
pub fn matches(properties: &Map<String, Value>, conditions: &[Condition]) -> bool {
    conditions.iter().all(|c| {
        let found = lookup(properties, &c.path);
        c.cmps.iter().all(|cmp| holds(found, cmp))
    })
}

fn sort_rank(value: Option<&Value>) -> u8 {
    match value {
        Some(Value::Number(_)) => 0,
        Some(Value::String(_)) => 1,
        Some(Value::Bool(_)) => 2,
        None | Some(Value::Null | Value::Array(_) | Value::Object(_)) => 3,
    }
}

/// Orders by a property, a missing or incomparable value last in either
/// direction, then by id so a page never reshuffles.
#[must_use]
pub fn order(a: &Node, b: &Node, by: &str, descending: bool) -> Ordering {
    let (x, y) = (lookup(&a.properties, by), lookup(&b.properties, by));
    let (rx, ry) = (sort_rank(x), sort_rank(y));
    let primary = match rx.cmp(&ry) {
        Ordering::Equal if rx < 3 => match (x, y).0.zip(y).and_then(|(l, r)| compare(l, r)) {
            Some(o) if descending => o.reverse(),
            Some(o) => o,
            None => Ordering::Equal,
        },
        Ordering::Equal => Ordering::Equal,
        diff => diff,
    };
    primary.then_with(|| a.id.cmp(&b.id))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn node(id: &str, props: Value) -> Node {
        Node {
            id: id.to_owned(),
            kind: "person".to_owned(),
            properties: props.as_object().cloned().unwrap_or_default(),
            ..Node::default()
        }
    }

    fn cond(v: Value) -> Vec<Condition> {
        parse_where(v.as_object().unwrap_or_else(|| panic!("object")))
            .unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn equality_and_operators_filter_properties() {
        let n = node(
            "1",
            json!({"name": "Ada", "age": 36, "geo": {"city": "London"}}),
        );
        assert!(matches(&n.properties, &cond(json!({"name": "Ada"}))));
        assert!(!matches(&n.properties, &cond(json!({"name": "Bob"}))));
        assert!(matches(
            &n.properties,
            &cond(json!({"age": {"$gte": 30, "$lt": 40}}))
        ));
        assert!(!matches(&n.properties, &cond(json!({"age": {"$gt": 36}}))));
        assert!(matches(
            &n.properties,
            &cond(json!({"geo.city": {"$prefix": "Lon"}}))
        ));
        assert!(matches(
            &n.properties,
            &cond(json!({"name": {"$in": ["Ada", "Eve"]}, "x": {"$exists": false}}))
        ));
        assert!(matches(&n.properties, &cond(json!({"x": {"$ne": 1}}))));
    }

    #[test]
    fn a_range_across_types_never_matches() {
        let n = node("1", json!({"age": "old"}));
        assert!(!matches(&n.properties, &cond(json!({"age": {"$gt": 3}}))));
    }

    #[test]
    fn an_unknown_operator_names_itself() {
        let err = parse_where(
            json!({"a": {"$nope": 1}})
                .as_object()
                .unwrap_or_else(|| panic!("object")),
        )
        .err()
        .unwrap_or_default();
        assert!(err.contains("$nope") && err.contains("where.a"), "{err}");
    }

    #[test]
    fn retracted_and_out_of_window_nodes_are_not_visible() {
        let mut live = node("1", json!({}));
        assert!(is_visible(&live, 0.0));
        live.invalid_at = Some("2020-01-01T00:00:00Z".to_owned());
        assert!(!is_visible(&live, 1_900_000_000_000.0));
        assert!(is_visible(&live, 1_500_000_000_000.0));
        let gone = node("2", json!({"status": "forgotten"}));
        assert!(!is_visible(&gone, 1.0) && !is_searchable(&gone));
        let superseded = node("3", json!({"status": "superseded"}));
        assert!(is_searchable(&superseded));
    }

    #[test]
    fn ordering_puts_missing_last_and_breaks_ties_by_id() {
        let a = node("a", json!({"n": 1}));
        let b = node("b", json!({"n": 2}));
        let c = node("c", json!({}));
        let d = node("d", json!({"n": null}));
        let e = node("e", json!({"n": "str"}));
        let mut v = [&d, &c, &e, &a, &b];
        v.sort_by(|x, y| order(x, y, "n", true));
        assert_eq!(
            v.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            ["b", "a", "e", "c", "d"]
        );
    }

    #[test]
    fn numeric_equality_treats_int_and_float_the_same() {
        let n = node("1", json!({"age": 36}));
        assert!(matches(&n.properties, &cond(json!({"age": 36.0}))));
        assert!(matches(
            &n.properties,
            &cond(json!({"age": {"$in": [35.0, 36.0]}}))
        ));
        assert!(!matches(
            &n.properties,
            &cond(json!({"age": {"$ne": 36.0}}))
        ));
    }

    #[test]
    fn empty_property_path_is_rejected() {
        let err = parse_where(
            json!({" ": 1})
                .as_object()
                .unwrap_or_else(|| panic!("object")),
        )
        .err()
        .unwrap_or_default();
        assert!(err.contains("empty"), "{err}");
    }

    #[test]
    fn text_of_reads_content_or_property_strings_without_lifecycle_stamps() {
        let mut record = node("r1", json!({"ignored": "meta"}));
        record.content = Some("rust compiler notes".to_owned());
        assert_eq!(text_of(&record).as_deref(), Some("rust compiler notes"));

        let entity = node(
            "e1",
            json!({
                "name": "Ada Lovelace",
                "tags": ["math", "computing"],
                "nested": {"city": "London"},
                "retractionReason": "old mistake",
                "age": 36
            }),
        );
        assert_eq!(
            text_of(&entity).as_deref(),
            Some("Ada Lovelace London math computing")
        );

        let empty = node("e2", json!({"count": 5}));
        assert_eq!(text_of(&empty), None);
    }
}
