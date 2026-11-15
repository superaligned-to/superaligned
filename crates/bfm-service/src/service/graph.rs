use std::collections::BTreeMap;

use bfm_core::access::AccessContext;
use bfm_core::graph::store::{facts_as_of, facts_view};
use bfm_core::graph::types::{GraphEdge, NodeKind, edge_id};
use bfm_core::json::num;
use bfm_core::source::MemorySource as _;
use bfm_core::temporal::parse_as_of_timestamp;
use bfm_core::types::MemoryFile;
use bfm_store::port::StorageLike;
use serde_json::Value;

use crate::fault::Fault;
use crate::sha1::sha1_hex;

use super::MemoryService;

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn graph_view(
        &self,
        context: &AccessContext<'_>,
        as_of: Option<&str>,
    ) -> Result<Value, Fault> {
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
            .get(&*self.storage, &self.data_dir, read)
            .await?;
        let past;
        let view = match as_of_ms {
            None => proj.graph(),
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
        let mut nodes: Vec<(String, Value)> = Vec::new();
        for n in view.nodes.values() {
            let mut f: Vec<(String, Value)> = vec![
                ("id".to_owned(), s(&n.id)),
                (
                    "kind".to_owned(),
                    s(match n.kind {
                        NodeKind::Memory => "memory",
                        NodeKind::Entity => "entity",
                    }),
                ),
            ];
            if let Some(sub) = &n.subtype {
                f.push(("subtype".to_owned(), s(sub.as_str())));
            }
            f.push(("importance".to_owned(), num(n.importance)));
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
            nodes.push((n.id.clone(), Value::Object(f.into_iter().collect())));
        }
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut edges: Vec<(String, Value)> = Vec::new();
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
        let nodes = Value::Array(nodes.into_iter().map(|(_, v)| v).collect());
        let edges = Value::Array(edges.into_iter().map(|(_, v)| v).collect());
        let digest_src = Value::Object(
            vec![
                ("nodes".to_owned(), nodes.clone()),
                ("edges".to_owned(), edges.clone()),
            ]
            .into_iter()
            .collect(),
        )
        .to_string();
        let version = sha1_hex(digest_src.as_bytes())[..16].to_owned();
        let mut out: Vec<(String, Value)> = vec![("namespace".to_owned(), s(namespace))];
        out.push((
            "namespaces".to_owned(),
            Value::Array(read.iter().map(|n| s(n)).collect()),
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
        Ok(Value::Object(out.into_iter().collect()))
    }
}

fn edge_json(e: &GraphEdge) -> Value {
    Value::Object(
        vec![
            ("from".to_owned(), s(&e.from)),
            ("to".to_owned(), s(&e.to)),
            ("kind".to_owned(), s(e.kind.as_str())),
            ("weight".to_owned(), num(e.weight_of())),
            ("confidence".to_owned(), num(e.confidence)),
        ]
        .into_iter()
        .collect(),
    )
}
