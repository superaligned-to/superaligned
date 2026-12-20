use crate::core::graph::types::Node;
use crate::core::types::{MemoryFile, MemoryFrontmatter};
use serde_json::{Map, Value};
use tokio_postgres::row::Row;

use crate::store::port::StoreError;

pub(super) const NODE_COLUMNS: &str =
    "id, type, properties::text, content, valid_at, invalid_at, provenance::text";

pub(super) const COUNTER_COLUMNS: &str = "access_count, last_accessed, recurrence_count, first_seen, last_seen, delivered_count, judged_count, used_count, misleading_count";

pub(super) const RECORDS: &str = "nodes left join node_counters on node_id = id where revision_to is null and content is not null";

const PROVENANCE: [&str; 5] = [
    "source",
    "sources",
    "actor",
    "ontology_graph",
    "ontology_revision",
];

const MAX_SAFE: f64 = 9_007_199_254_740_992.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Counters {
    pub(super) access_count: Option<i64>,
    pub(super) last_accessed: Option<String>,
    pub(super) recurrence_count: Option<i64>,
    pub(super) first_seen: Option<String>,
    pub(super) last_seen: Option<String>,
    pub(super) delivered_count: Option<i64>,
    pub(super) judged_count: Option<i64>,
    pub(super) used_count: Option<i64>,
    pub(super) misleading_count: Option<i64>,
}

fn whole(val: &Value) -> Option<i64> {
    val.as_f64()
        .filter(|x| x.fract() == 0.0 && x.abs() < MAX_SAFE)
        .map(|x| x as i64)
}

fn text(val: &Value) -> Option<String> {
    val.as_str().map(str::to_owned)
}

fn recurrence(val: &Value) -> Option<(Option<i64>, Option<String>, Option<String>)> {
    let fields = val.as_object().filter(|fields| !fields.is_empty())?;
    let mut out = (None, None, None);
    for (key, val) in fields {
        match key.as_str() {
            "count" => out.0 = Some(whole(val)?),
            "firstSeen" => out.1 = Some(text(val)?),
            "lastSeen" => out.2 = Some(text(val)?),
            _ => return None,
        }
    }
    Some(out)
}

fn usage(val: &Value) -> Option<[i64; 4]> {
    let fields = val.as_object().filter(|fields| !fields.is_empty())?;
    let mut delivered = 0i64;
    let mut judged = 0i64;
    let mut used = 0i64;
    let mut misleading = 0i64;
    for (key, val) in fields {
        let n = whole(val).filter(|&n| n >= 0)?;
        match key.as_str() {
            "delivered" => delivered = n,
            "judged" => judged = n,
            "used" => used = n,
            "misleading" => misleading = n,
            _ => return None,
        }
    }
    if delivered == 0 && judged == 0 && used == 0 && misleading == 0 {
        return None;
    }
    Some([delivered, judged, used, misleading])
}

impl Counters {
    pub(super) fn read(fm: &MemoryFrontmatter) -> Self {
        let (recurrence_count, first_seen, last_seen) = fm
            .get("recurrence")
            .and_then(recurrence)
            .unwrap_or_default();
        let (delivered_count, judged_count, used_count, misleading_count) =
            match fm.get("usage").and_then(usage) {
                Some([d, j, u, m]) => (Some(d), Some(j), Some(u), Some(m)),
                None => (None, None, None, None),
            };
        Self {
            access_count: fm.get("accessCount").and_then(whole),
            last_accessed: fm.get("lastAccessed").and_then(text),
            recurrence_count,
            first_seen,
            last_seen,
            delivered_count,
            judged_count,
            used_count,
            misleading_count,
        }
    }

    pub(super) fn of(row: &Row, at: usize) -> Self {
        Self {
            access_count: row.get(at),
            last_accessed: row.get(at + 1),
            recurrence_count: row.get(at + 2),
            first_seen: row.get(at + 3),
            last_seen: row.get(at + 4),
            delivered_count: row.get(at + 5),
            judged_count: row.get(at + 6),
            used_count: row.get(at + 7),
            misleading_count: row.get(at + 8),
        }
    }

    fn recurs(&self) -> bool {
        self.recurrence_count.is_some() || self.first_seen.is_some() || self.last_seen.is_some()
    }

    fn has_usage(&self) -> bool {
        self.delivered_count.unwrap_or(0) > 0
            || self.judged_count.unwrap_or(0) > 0
            || self.used_count.unwrap_or(0) > 0
            || self.misleading_count.unwrap_or(0) > 0
    }

    pub(super) fn apply(&self, fm: &mut MemoryFrontmatter) {
        if let Some(n) = self.access_count {
            fm.set("accessCount", n);
        }
        if let Some(at) = &self.last_accessed {
            fm.set("lastAccessed", at.clone());
        }
        if self.recurs() {
            let mut fields = Map::new();
            if let Some(n) = self.recurrence_count {
                fields.insert("count".to_owned(), Value::from(n));
            }
            if let Some(at) = &self.first_seen {
                fields.insert("firstSeen".to_owned(), Value::from(at.clone()));
            }
            if let Some(at) = &self.last_seen {
                fields.insert("lastSeen".to_owned(), Value::from(at.clone()));
            }
            fm.set("recurrence", Value::Object(fields));
        }
        if self.has_usage() {
            let mut fields = Map::new();
            fields.insert(
                "delivered".to_owned(),
                Value::from(self.delivered_count.unwrap_or(0)),
            );
            fields.insert(
                "judged".to_owned(),
                Value::from(self.judged_count.unwrap_or(0)),
            );
            fields.insert("used".to_owned(), Value::from(self.used_count.unwrap_or(0)));
            fields.insert(
                "misleading".to_owned(),
                Value::from(self.misleading_count.unwrap_or(0)),
            );
            fm.set("usage", Value::Object(fields));
        }
    }
}

fn take_text(props: &mut Map<String, Value>, key: &str) -> Option<String> {
    let val = props.get(key).and_then(text)?;
    props.remove(key);
    Some(val)
}

pub(super) fn split(fm: &MemoryFrontmatter, content: &str) -> (Node, Counters) {
    let counters = Counters::read(fm);
    let mut props: Map<String, Value> = fm
        .entries()
        .map(|(key, val)| (key.to_owned(), val.clone()))
        .collect();
    let id = take_text(&mut props, "id").unwrap_or_default();
    let kind = match props.get("category") {
        Some(Value::String(name)) if !name.is_empty() => {
            take_text(&mut props, "category").unwrap_or_default()
        }
        _ => String::new(),
    };
    let valid_at = take_text(&mut props, "valid_at");
    let invalid_at = take_text(&mut props, "invalid_at");
    let mut provenance = Map::new();
    for key in PROVENANCE {
        if let Some(val) = props.remove(key) {
            provenance.insert(key.to_owned(), val);
        }
    }
    if counters.access_count.is_some() {
        props.remove("accessCount");
    }
    if counters.last_accessed.is_some() {
        props.remove("lastAccessed");
    }
    if counters.recurs() {
        props.remove("recurrence");
    }
    if counters.has_usage() {
        props.remove("usage");
    }
    let node = Node {
        id,
        kind,
        properties: props,
        content: Some(content.to_owned()),
        valid_at,
        invalid_at,
        provenance,
    };
    (node, counters)
}

pub(super) fn frontmatter(node: Node, counters: &Counters) -> MemoryFrontmatter {
    let mut fm = MemoryFrontmatter::from_entries(node.properties);
    for (key, val) in node.provenance {
        fm.set(key, val);
    }
    fm.set("id", node.id);
    if !node.kind.is_empty() {
        fm.set("category", node.kind);
    }
    if let Some(at) = node.valid_at {
        fm.set("valid_at", at);
    }
    if let Some(at) = node.invalid_at {
        fm.set("invalid_at", at);
    }
    counters.apply(&mut fm);
    fm
}

pub(super) fn file_of(locator: String, mut node: Node, counters: &Counters) -> MemoryFile {
    MemoryFile {
        locator,
        content: node.content.take().unwrap_or_default(),
        frontmatter: frontmatter(node, counters),
    }
}

pub(super) fn object(text: &str) -> Result<Map<String, Value>, StoreError> {
    serde_json::from_str(text).map_err(|err| StoreError::message(err.to_string()))
}

pub(super) fn json(fields: &Map<String, Value>) -> Result<String, StoreError> {
    serde_json::to_string(fields).map_err(|err| StoreError::message(err.to_string()))
}

pub(super) fn node_of(row: &Row) -> Result<Node, StoreError> {
    Ok(Node {
        id: row.get(0),
        kind: row.get(1),
        properties: object(&row.get::<_, String>(2))?,
        content: row.get(3),
        valid_at: row.get(4),
        invalid_at: row.get(5),
        provenance: object(&row.get::<_, String>(6))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(fields: &Map<String, Value>) -> Vec<&str> {
        let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    fn fm(text: &str) -> MemoryFrontmatter {
        MemoryFrontmatter::from_entries(object(text).unwrap_or_else(|err| panic!("{err}")))
    }

    #[test]
    fn a_record_splits_into_node_columns_properties_and_counters() {
        let record = fm(
            r#"{"id":"mem-1","category":"fact","created":"2026-03-01T00:00:00.000Z","namespace":"team",
            "valid_at":"2026-02-01T00:00:00.000Z","invalid_at":"2026-05-01T00:00:00.000Z",
            "source":"test","sources":[{"sessionKey":"s","observedAt":"t"}],
            "accessCount":3,"lastAccessed":"2026-04-01T00:00:00.000Z",
            "recurrence":{"count":2,"firstSeen":"a","lastSeen":"b"},
            "usage":{"delivered":6,"judged":5,"used":1,"misleading":2},
            "links":[{"kind":"supports","targetId":"mem-2"}]}"#,
        );
        let (node, counters) = split(&record, "body");
        assert_eq!(node.id, "mem-1");
        assert_eq!(node.kind, "fact");
        assert_eq!(node.content.as_deref(), Some("body"));
        assert_eq!(node.valid_at.as_deref(), Some("2026-02-01T00:00:00.000Z"));
        assert_eq!(node.invalid_at.as_deref(), Some("2026-05-01T00:00:00.000Z"));
        assert_eq!(keys(&node.provenance), ["source", "sources"]);
        assert_eq!(keys(&node.properties), ["created", "links", "namespace"]);
        assert_eq!(
            counters,
            Counters {
                access_count: Some(3),
                last_accessed: Some("2026-04-01T00:00:00.000Z".to_owned()),
                recurrence_count: Some(2),
                first_seen: Some("a".to_owned()),
                last_seen: Some("b".to_owned()),
                delivered_count: Some(6),
                judged_count: Some(5),
                used_count: Some(1),
                misleading_count: Some(2),
            }
        );
        assert_eq!(frontmatter(node, &counters), record);
    }

    #[test]
    fn a_field_of_another_shape_stays_a_property_and_reads_back_unchanged() {
        for text in [
            r#"{"id":"m"}"#,
            r#"{"id":"m","category":""}"#,
            r#"{"id":"m","category":7,"valid_at":5,"invalid_at":null}"#,
            r#"{"id":"m","accessCount":2.5,"lastAccessed":9,"recurrence":{}}"#,
            r#"{"id":"m","accessCount":"3","recurrence":{"count":1,"extra":true}}"#,
            r#"{"id":"m","recurrence":{"count":"1"}}"#,
            r#"{"id":"m","recurrence":{"firstSeen":null}}"#,
            r#"{"id":"m","accessCount":0,"recurrence":{"lastSeen":"b"}}"#,
            r#"{"id":"m","usage":{}}"#,
            r#"{"id":"m","usage":{"delivered":1,"extra":true}}"#,
            r#"{"id":"m","usage":{"delivered":-1}}"#,
            r#"{"id":"m","usage":{"delivered":0,"judged":0,"used":0,"misleading":0}}"#,
            r#"{"id":"m","source":7,"sources":null}"#,
        ] {
            let record = fm(text);
            let (node, counters) = split(&record, "");
            assert_eq!(frontmatter(node, &counters), record, "{text}");
        }
        let (node, counters) = split(&fm(r#"{"id":"m","category":7,"accessCount":2.5}"#), "");
        assert_eq!(node.kind, "");
        assert_eq!(counters, Counters::default());
        assert_eq!(keys(&node.properties), ["accessCount", "category"]);
    }

    #[test]
    fn a_stored_counter_replaces_a_property_of_the_same_name() {
        let (node, _) = split(&fm(r#"{"id":"m","accessCount":"3"}"#), "");
        let bumped = Counters {
            access_count: Some(1),
            ..Counters::default()
        };
        let read = frontmatter(node, &bumped);
        assert_eq!(read.get("accessCount"), Some(&Value::from(1)));
    }
}
