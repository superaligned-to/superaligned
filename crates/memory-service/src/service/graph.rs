use std::collections::BTreeMap;

use memory_core::access::AccessContext;
use memory_core::graph::store::{facts_as_of, facts_view};
use memory_core::graph::types::{GraphEdge, NodeKind, edge_id, edge_weight};
use memory_core::js_json::JsonValue;
use memory_core::source::MemorySource as _;
use memory_core::temporal::parse_as_of_timestamp;
use memory_core::types::MemoryFile;
use memory_store::port::StorageLike;

use crate::fault::Fault;
use crate::sha1::sha1_hex;

use super::MemoryService;

fn s(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn graph_view(
        &self,
        context: &AccessContext<'_>,
        as_of: Option<&str>,
    ) -> Result<JsonValue, Fault> {
        if !self.graph {
            return Err(Fault::bad_request("the graph is not wired"));
        }
        let read = context.read_namespaces;
        let namespace = context.write_namespace;

        let as_of_ms = match as_of {
            None => None,
            Some(raw) => {
                Some(parse_as_of_timestamp(Some(raw)).map_err(|e| Fault::range(e.message()))?)
            }
        };
        let proj = self
            .projections
            .get(&*self.storage, &self.data_dir, read, true)
            .await?;
        let past;
        let view = match as_of_ms {
            None => proj
                .graph
                .as_ref()
                .ok_or_else(|| Fault::internal("the projection has no graph"))?,
            Some(ms) => {
                past = facts_view(&facts_as_of(&proj.facts, read, ms), Some(&proj.aliases));
                &past
            }
        };
        let parts: Vec<_> = read.iter().map(|ns| proj.snap.memories(ns)).collect();
        let corpus: Vec<&MemoryFile> = parts.iter().flat_map(|p| p.iter()).collect();
        let by_id: BTreeMap<&str, &MemoryFile> = corpus
            .iter()
            .filter_map(|m| m.frontmatter.id().map(|id| (id, *m)))
            .collect();
        let mut earliest: Option<&str> = None;
        for file in &corpus {
            if let Some(created) = file.frontmatter.created()
                && earliest.is_none_or(|e| utf16_cmp(created, e).is_lt())
            {
                earliest = Some(created);
            }
        }
        let mut nodes: Vec<(String, JsonValue)> = Vec::new();
        for n in view.nodes.values() {
            let mut f: Vec<(String, JsonValue)> = vec![
                ("id".to_owned(), s(&n.id)),
                (
                    "kind".to_owned(),
                    s(match n.kind {
                        NodeKind::Memory => "memory",
                        NodeKind::Entity => "entity",
                    }),
                ),
            ];
            if let Some(sub) = n.subtype {
                f.push(("subtype".to_owned(), s(sub.as_str())));
            }
            f.push(("importance".to_owned(), JsonValue::Number(n.importance)));
            f.push(("namespace".to_owned(), s(&n.namespace)));
            if let Some(v) = &n.valid_at {
                f.push(("validAt".to_owned(), s(v)));
            }
            if let Some(v) = &n.invalid_at {
                f.push(("invalidAt".to_owned(), s(v)));
            }
            if let Some(file) = by_id.get(n.id.as_str()) {
                let fm = &file.frontmatter;
                f.push(("content".to_owned(), s(&file.content)));
                if let Some(v) = fm.get("category") {
                    f.push(("category".to_owned(), v.clone()));
                }
                if let Some(v) = fm.get("created") {
                    f.push(("created".to_owned(), v.clone()));
                }
                if let Some(v) = fm.get("supersededBy") {
                    f.push(("supersededBy".to_owned(), v.clone()));
                }
                if let Some(v) = fm.get("tags")
                    && v.as_array().is_some_and(|a| !a.is_empty())
                {
                    f.push(("tags".to_owned(), v.clone()));
                }
                if let Some(v) = fm.get("threadId") {
                    f.push(("threadId".to_owned(), v.clone()));
                }
                if let Some(v) = fm.get("documentRef") {
                    f.push(("documentRef".to_owned(), v.clone()));
                }
                if let Some(v) = fm.get("agent") {
                    f.push(("agent".to_owned(), v.clone()));
                }
            }
            nodes.push((n.id.clone(), JsonValue::Object(f)));
        }
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut edges: Vec<(String, JsonValue)> = Vec::new();
        for bucket in view.adjacency.values() {
            for e in bucket {
                let key = edge_id(e);
                if !seen.insert(key.clone()) {
                    continue;
                }
                edges.push((key, edge_json(e)));
            }
        }
        nodes.sort_by(|a, b| utf16_cmp(&a.0, &b.0));
        edges.sort_by(|a, b| {
            if utf16_cmp(&a.0, &b.0).is_lt() {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            }
        });
        let nodes = JsonValue::Array(nodes.into_iter().map(|(_, v)| v).collect());
        let edges = JsonValue::Array(edges.into_iter().map(|(_, v)| v).collect());
        let digest_src = JsonValue::Object(vec![
            ("nodes".to_owned(), nodes.clone()),
            ("edges".to_owned(), edges.clone()),
        ])
        .to_json_string();
        let version = sha1_hex(digest_src.as_bytes())[..16].to_owned();
        let mut out: Vec<(String, JsonValue)> = vec![("namespace".to_owned(), s(namespace))];
        out.push((
            "namespaces".to_owned(),
            JsonValue::Array(read.iter().map(|n| s(n)).collect()),
        ));
        out.push(("version".to_owned(), s(&version)));
        if let Some(e) = earliest {
            out.push(("earliest".to_owned(), s(e)));
        }
        if let Some(a) = as_of {
            out.push(("asOf".to_owned(), s(a)));
        }
        out.push(("nodes".to_owned(), nodes));
        out.push(("edges".to_owned(), edges));
        Ok(JsonValue::Object(out))
    }
}

fn edge_json(e: &GraphEdge) -> JsonValue {
    JsonValue::Object(vec![
        ("from".to_owned(), s(&e.from)),
        ("to".to_owned(), s(&e.to)),
        ("kind".to_owned(), s(e.kind.as_str())),
        ("weight".to_owned(), JsonValue::Number(edge_weight(e.kind))),
        ("confidence".to_owned(), JsonValue::Number(e.confidence)),
    ])
}
