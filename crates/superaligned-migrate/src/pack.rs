use std::collections::{BTreeMap, HashSet};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::MigrateError;
use crate::hash::{operations_hash, sha256_hex};
use crate::http::{EndpointConfig, MigrateHttpClient, RetryPolicy};
use crate::ops::{
    MAX_BATCH_BYTES, SnapshotFilter, build_add_edge_op, build_add_node_op,
    build_all_memory_link_ops, build_write_memory_op, extract_result_id,
    next_byte_bounded_batch_end, prepare_graph_data,
};

pub const PACK_VERSION_V1: u32 = 1;
pub const PACK_VERSION: u32 = 2;
pub const PACK_APPLY_CHUNK_SIZE: usize = 100;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ExportNode {
    pub id: String,
    pub category: String,
    pub content: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalid_at: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub provenance: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub properties: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ContextPack {
    pub version: u32,
    pub name: String,
    pub graph: String,
    pub exported_at: String,
    pub sha256: String,
    pub nodes: Vec<ExportNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<Value>,
    #[serde(default)]
    pub edges: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ontology: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackImportReport {
    pub entities_imported: usize,
    pub entities_deduplicated: usize,
    pub memories_imported: usize,
    pub memories_deduplicated: usize,
    pub edges_imported: usize,
    pub edges_deduplicated: usize,
    pub edges_skipped: usize,
    pub refused: usize,
    pub first_refusal: Option<String>,
}

impl PackImportReport {
    const fn accepted(&self) -> usize {
        self.entities_imported
            + self.entities_deduplicated
            + self.memories_imported
            + self.memories_deduplicated
            + self.edges_imported
            + self.edges_deduplicated
    }

    fn nothing_imported(&self) -> MigrateError {
        MigrateError::InvalidArgument {
            message: format!(
                "nothing was imported: {}",
                self.first_refusal.as_deref().unwrap_or_default()
            ),
        }
    }
}

fn str_field(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = obj.get(*k).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[must_use]
pub fn normalize_export_node(raw: &Value) -> Option<ExportNode> {
    let obj = raw.as_object()?;
    let id = str_field(obj, &["id"])?;
    let props = obj
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let provenance = obj
        .get("provenance")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let content = str_field(obj, &["content", "label"])
        .or_else(|| str_field(&props, &["content", "name", "title"]))
        .unwrap_or_default();
    let category = str_field(obj, &["type", "category"])
        .or_else(|| str_field(&props, &["category"]))
        .unwrap_or_else(|| "fact".to_owned());
    let status = str_field(obj, &["status"])
        .or_else(|| str_field(&props, &["status"]))
        .unwrap_or_else(|| "active".to_owned());
    let origin = str_field(obj, &["origin"]).or_else(|| str_field(&props, &["origin"]));
    let workspace = str_field(obj, &["workspace"]).or_else(|| str_field(&props, &["workspace"]));
    let entity_ref = str_field(obj, &["about", "entity_ref"])
        .or_else(|| str_field(&props, &["about", "entity_ref", "entityRef"]));
    let created_at = str_field(obj, &["created_at", "createdAt", "recorded_at"])
        .or_else(|| str_field(&props, &["created", "created_at", "recorded_at"]));
    let valid_at = str_field(obj, &["valid_at"]);
    let invalid_at = str_field(obj, &["invalid_at"]);
    Some(ExportNode {
        id,
        category,
        content,
        status,
        origin,
        workspace,
        entity_ref,
        created_at,
        valid_at,
        invalid_at,
        provenance,
        properties: props,
    })
}

pub fn compute_pack_checksum(
    nodes: &[ExportNode],
    edges: &[Value],
) -> Result<String, MigrateError> {
    let canonical =
        serde_json::to_string(&json!({ "nodes": nodes, "edges": edges })).map_err(|e| {
            MigrateError::Json {
                message: format!("pack checksum serialize failed: {e}"),
            }
        })?;
    Ok(sha256_hex(&canonical))
}

pub fn compute_pack_checksum_v2(
    nodes: &[ExportNode],
    entities: &[Value],
    edges: &[Value],
    ontology: Option<&Value>,
) -> Result<String, MigrateError> {
    if entities.is_empty() && ontology.is_none() {
        return compute_pack_checksum(nodes, edges);
    }
    let canonical = serde_json::to_string(&json!({
        "nodes": nodes,
        "entities": entities,
        "edges": edges,
        "ontology": ontology,
    }))
    .map_err(|e| MigrateError::Json {
        message: format!("pack checksum serialize failed: {e}"),
    })?;
    Ok(sha256_hex(&canonical))
}

pub fn verify_pack(pack: &ContextPack) -> Result<(), MigrateError> {
    if pack.version != PACK_VERSION_V1 && pack.version != PACK_VERSION {
        return Err(MigrateError::InvalidArgument {
            message: format!(
                "unsupported pack version {} (expected {PACK_VERSION_V1} or {PACK_VERSION})",
                pack.version
            ),
        });
    }
    if pack.version == PACK_VERSION_V1 && (!pack.entities.is_empty() || pack.ontology.is_some()) {
        return Err(MigrateError::InvalidArgument {
            message: "v1 context pack must not contain entities or ontology fields".to_owned(),
        });
    }
    for (idx, ent) in pack.entities.iter().enumerate() {
        let Some(obj) = ent.as_object() else {
            return Err(MigrateError::InvalidArgument {
                message: format!("pack entities[{idx}] must be a JSON object"),
            });
        };
        if obj.contains_key("content") {
            return Err(MigrateError::InvalidArgument {
                message: format!("pack entities[{idx}] must not contain a content field"),
            });
        }
    }
    let expected = if pack.version == PACK_VERSION_V1 {
        compute_pack_checksum(&pack.nodes, &pack.edges)?
    } else {
        compute_pack_checksum_v2(
            &pack.nodes,
            &pack.entities,
            &pack.edges,
            pack.ontology.as_ref(),
        )?
    };
    if expected != pack.sha256 {
        return Err(MigrateError::ChecksumMismatch {
            expected,
            actual: pack.sha256.clone(),
        });
    }
    Ok(())
}

pub async fn fetch_export_nodes(
    ep: &EndpointConfig,
    graph: &str,
    retry: RetryPolicy,
) -> Result<Vec<ExportNode>, MigrateError> {
    ep.validate()?;
    let client = MigrateHttpClient::new(retry)?;
    let raw_nodes = client.list_all_nodes(ep, graph).await?;
    Ok(raw_nodes.iter().filter_map(normalize_export_node).collect())
}

pub async fn export_pack(
    ep: &EndpointConfig,
    graph: &str,
    name: Option<&str>,
    include_candidates: bool,
    include_history: bool,
    retry: RetryPolicy,
) -> Result<ContextPack, MigrateError> {
    ep.validate()?;
    let client = MigrateHttpClient::new(retry)?;
    let raw_nodes = client.list_all_nodes(ep, graph).await?;
    let raw_edges = client.list_all_edges(ep, graph).await?;

    let filter = SnapshotFilter {
        include_candidates,
        include_history,
        now: Utc::now(),
    };
    let prepared = prepare_graph_data(&raw_nodes, &raw_edges, &filter);

    let nodes: Vec<ExportNode> = prepared
        .memories
        .iter()
        .map(|m| {
            let status = m
                .properties
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("active")
                .to_owned();
            let origin = m
                .properties
                .get("origin")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let workspace = m
                .properties
                .get("workspace")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let entity_ref = m
                .properties
                .get("entityRef")
                .or_else(|| m.properties.get("entity_ref"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let created_at = m
                .properties
                .get("created")
                .or_else(|| m.properties.get("created_at"))
                .or_else(|| m.properties.get("recorded_at"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            ExportNode {
                id: m.local_id.clone(),
                category: m.kind.clone(),
                content: m.content.clone(),
                status,
                origin,
                workspace,
                entity_ref,
                created_at,
                valid_at: m.valid_at.clone(),
                invalid_at: m.invalid_at.clone(),
                provenance: m.provenance.clone(),
                properties: m.properties.clone(),
            }
        })
        .collect();

    let entities: Vec<Value> = prepared
        .entities
        .iter()
        .map(|e| {
            let mut obj = Map::new();
            obj.insert("id".to_owned(), json!(e.local_id));
            obj.insert("type".to_owned(), json!(e.kind));
            obj.insert("properties".to_owned(), Value::Object(e.properties.clone()));
            if let Some(ref v) = e.valid_at {
                obj.insert("valid_at".to_owned(), json!(v));
            }
            if let Some(ref v) = e.invalid_at {
                obj.insert("invalid_at".to_owned(), json!(v));
            }
            if !e.provenance.is_empty() {
                obj.insert("provenance".to_owned(), Value::Object(e.provenance.clone()));
            }
            Value::Object(obj)
        })
        .collect();

    let edges: Vec<Value> = prepared
        .edges
        .iter()
        .map(|e| {
            let mut obj = Map::new();
            obj.insert("id".to_owned(), json!(e.local_id));
            obj.insert("type".to_owned(), json!(e.kind));
            obj.insert("from".to_owned(), json!(e.from));
            obj.insert("to".to_owned(), json!(e.to));
            obj.insert("properties".to_owned(), Value::Object(e.properties.clone()));
            if let Some(ref v) = e.valid_at {
                obj.insert("valid_at".to_owned(), json!(v));
            }
            if let Some(ref v) = e.invalid_at {
                obj.insert("invalid_at".to_owned(), json!(v));
            }
            if !e.provenance.is_empty() {
                obj.insert("provenance".to_owned(), Value::Object(e.provenance.clone()));
            }
            Value::Object(obj)
        })
        .collect();

    let checksum = compute_pack_checksum_v2(&nodes, &entities, &edges, None)?;
    let version = if entities.is_empty() {
        PACK_VERSION_V1
    } else {
        PACK_VERSION
    };

    Ok(ContextPack {
        version,
        name: name.unwrap_or(graph).to_owned(),
        graph: graph.to_owned(),
        exported_at: Utc::now().to_rfc3339(),
        sha256: checksum,
        nodes,
        entities,
        edges,
        ontology: None,
    })
}

fn export_node_to_raw_value(node: &ExportNode) -> Value {
    let mut props = node.properties.clone();
    props
        .entry("status".to_owned())
        .or_insert_with(|| json!(node.status));
    if let Some(ref o) = node.origin {
        props.entry("origin".to_owned()).or_insert_with(|| json!(o));
    }
    if let Some(ref w) = node.workspace {
        props
            .entry("workspace".to_owned())
            .or_insert_with(|| json!(w));
    }
    if let Some(ref e) = node.entity_ref {
        props
            .entry("entityRef".to_owned())
            .or_insert_with(|| json!(e));
    }
    if let Some(ref c) = node.created_at {
        props
            .entry("created".to_owned())
            .or_insert_with(|| json!(c));
    }

    let mut obj = Map::new();
    obj.insert("id".to_owned(), json!(node.id));
    obj.insert("type".to_owned(), json!(node.category));
    obj.insert("content".to_owned(), json!(node.content));
    obj.insert("properties".to_owned(), Value::Object(props));
    if let Some(ref v) = node.valid_at {
        obj.insert("valid_at".to_owned(), json!(v));
    }
    if let Some(ref v) = node.invalid_at {
        obj.insert("invalid_at".to_owned(), json!(v));
    }
    if !node.provenance.is_empty() {
        obj.insert(
            "provenance".to_owned(),
            Value::Object(node.provenance.clone()),
        );
    }
    Value::Object(obj)
}

struct PackTarget<'a> {
    client: MigrateHttpClient,
    ep: &'a EndpointConfig,
    graph: &'a str,
    key: String,
    scrub_pii: bool,
}

#[derive(Default)]
struct Sent {
    ids: Vec<Option<String>>,
    created: usize,
    kept: usize,
}

impl Sent {
    const fn accepted(&self) -> usize {
        self.created + self.kept
    }

    fn accept(&mut self, len: usize, results: Option<&Vec<Value>>) {
        let Some(results) = results else {
            self.created += len;
            self.ids.extend(std::iter::repeat_n(None, len));
            return;
        };
        for idx in 0..len {
            let got = results.get(idx).and_then(extract_result_id);
            match &got {
                Some((_, true)) => self.kept += 1,
                Some((_, false)) => self.created += 1,
                None => {}
            }
            self.ids.push(got.map(|(id, _)| id));
        }
    }
}

impl PackTarget<'_> {
    async fn send(
        &self,
        phase: &str,
        ops: &[Value],
        report: &mut PackImportReport,
    ) -> Result<Sent, MigrateError> {
        let mut sent = Sent::default();
        let mut cursor = 0usize;
        while cursor < ops.len() {
            let end =
                next_byte_bounded_batch_end(ops, cursor, PACK_APPLY_CHUNK_SIZE, MAX_BATCH_BYTES);
            let chunk = &ops[cursor..end];
            let key = format!(
                "{}{phase}{cursor}_{end}:{}",
                self.key,
                operations_hash(chunk)
            );
            self.apply(&key, chunk, &mut sent, report).await?;
            if report.refused >= PACK_APPLY_CHUNK_SIZE && report.accepted() + sent.accepted() == 0 {
                return Err(report.nothing_imported());
            }
            cursor = end;
        }
        Ok(sent)
    }

    async fn apply(
        &self,
        idem_prefix: &str,
        ops: &[Value],
        sent: &mut Sent,
        report: &mut PackImportReport,
    ) -> Result<(), MigrateError> {
        let mut stack: Vec<(usize, usize, String)> = vec![(0, ops.len(), idem_prefix.to_owned())];
        while let Some((lo, hi, key)) = stack.pop() {
            let slice = &ops[lo..hi];
            let body = json!({
                "idempotency_key": key,
                "operations": slice,
            });
            match self
                .client
                .apply_batch(self.ep, self.graph, &body, self.scrub_pii)
                .await
            {
                Ok(resp) => {
                    sent.accept(slice.len(), resp.get("results").and_then(Value::as_array));
                }
                Err(err)
                    if slice.len() > 1
                        && (err.is_refusal()
                            || err.is_too_slow()
                            || matches!(err, MigrateError::PayloadTooLarge { .. })) =>
                {
                    let mid = lo + slice.len() / 2;
                    stack.push((mid, hi, format!("{idem_prefix}:r{mid}_{hi}")));
                    stack.push((lo, mid, format!("{idem_prefix}:l{lo}_{mid}")));
                }
                Err(err) if err.is_refusal() => {
                    report.refused += 1;
                    report.first_refusal.get_or_insert_with(|| err.to_string());
                    sent.ids.push(None);
                }
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    async fn send_edges(
        &self,
        phase: &str,
        edges: &[&Value],
        id_map: &BTreeMap<String, String>,
        report: &mut PackImportReport,
    ) -> Result<(), MigrateError> {
        let ops: Vec<Value> = edges
            .iter()
            .filter_map(|raw| pack_edge_op(raw, id_map))
            .collect();
        report.edges_skipped += edges.len() - ops.len();
        let sent = self.send(phase, &ops, report).await?;
        report.edges_imported += sent.created;
        report.edges_deduplicated += sent.kept;
        Ok(())
    }
}

fn pack_edge_op(raw: &Value, id_map: &BTreeMap<String, String>) -> Option<Value> {
    if crate::ops::is_derived_record(raw)
        || crate::ops::is_co_occurs_edge(raw)
        || crate::ops::is_links_mirror_edge(raw)
    {
        return None;
    }
    let text = |key: &str| raw.get(key).and_then(Value::as_str);
    let object = |key: &str| {
        raw.get(key)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    let kind = text("type").map(str::trim).filter(|s| !s.is_empty())?;
    build_add_edge_op(
        &crate::ops::PreparedEdge {
            local_id: String::new(),
            kind: kind.to_owned(),
            from: text("from")?.to_owned(),
            to: text("to")?.to_owned(),
            properties: object("properties"),
            valid_at: text("valid_at").map(str::to_owned),
            invalid_at: text("invalid_at").map(str::to_owned),
            provenance: object("provenance"),
        },
        id_map,
    )
}

pub async fn import_pack(
    ep: &EndpointConfig,
    graph: &str,
    pack: &ContextPack,
    scrub_pii: bool,
    retry: RetryPolicy,
) -> Result<PackImportReport, MigrateError> {
    ep.validate()?;
    verify_pack(pack)?;

    let mut raw_nodes: Vec<Value> = Vec::new();
    if pack.version != PACK_VERSION_V1 {
        raw_nodes.extend(pack.entities.iter().cloned());
    }
    raw_nodes.extend(pack.nodes.iter().map(export_node_to_raw_value));

    let prepared = prepare_graph_data(
        &raw_nodes,
        &pack.edges,
        &SnapshotFilter {
            include_candidates: true,
            include_history: true,
            now: Utc::now(),
        },
    );

    let sha16 = &pack.sha256[..16.min(pack.sha256.len())];
    let target = PackTarget {
        client: MigrateHttpClient::new(retry)?,
        ep,
        graph,
        key: format!("pack:{graph}:{sha16}:"),
        scrub_pii,
    };
    let mut id_map: BTreeMap<String, String> = BTreeMap::new();
    let mut report = PackImportReport::default();

    let entity_ops: Vec<Value> = prepared.entities.iter().map(build_add_node_op).collect();
    let sent = target.send("entities:", &entity_ops, &mut report).await?;
    report.entities_imported = sent.created;
    report.entities_deduplicated = sent.kept;
    for (ent, id) in prepared.entities.iter().zip(sent.ids) {
        if let Some(id) = id {
            id_map.insert(ent.local_id.clone(), id);
        }
    }

    let entity_ids: HashSet<&str> = prepared
        .entities
        .iter()
        .map(|e| e.local_id.as_str())
        .collect();
    let (entity_edges, memory_edges): (Vec<&Value>, Vec<&Value>) =
        pack.edges.iter().partition(|edge| {
            ["from", "to"].iter().all(|end| {
                edge.get(end)
                    .and_then(Value::as_str)
                    .is_some_and(|id| entity_ids.contains(id))
            })
        });
    target
        .send_edges("entity:edges:", &entity_edges, &id_map, &mut report)
        .await?;

    let mut pack_meta = Map::new();
    pack_meta.insert("pack_name".to_owned(), json!(pack.name));
    pack_meta.insert("pack_sha256".to_owned(), json!(pack.sha256));

    let mem_ops: Vec<Value> = prepared
        .memories
        .iter()
        .map(|mem| build_write_memory_op(mem, &id_map, Some(&pack_meta)))
        .collect();
    let sent = target.send("", &mem_ops, &mut report).await?;
    report.memories_imported = sent.created;
    report.memories_deduplicated = sent.kept;
    for (mem, id) in prepared.memories.iter().zip(sent.ids) {
        if let Some(id) = id {
            id_map.insert(mem.local_id.clone(), id);
        }
    }

    let link_ops = build_all_memory_link_ops(&prepared.memories, &id_map);
    target.send("links:", &link_ops, &mut report).await?;
    target
        .send_edges("memory:edges:", &memory_edges, &id_map, &mut report)
        .await?;

    if report.refused > 0 && report.accepted() == 0 {
        return Err(report.nothing_imported());
    }
    Ok(report)
}

#[must_use]
pub fn render_markdown(graph: &str, nodes: &[ExportNode]) -> String {
    let mut grouped: BTreeMap<String, Vec<&ExportNode>> = BTreeMap::new();
    for n in nodes {
        grouped.entry(n.category.clone()).or_default().push(n);
    }
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("graph: {graph}\n"));
    out.push_str(&format!("memories: {}\n", nodes.len()));
    out.push_str("---\n\n");
    out.push_str(&format!("# Superaligned Memory Export ({graph})\n\n"));
    for (category, items) in grouped {
        out.push_str(&format!("## {category}\n\n"));
        for item in items {
            let mut meta = vec![format!("id:{}", item.id), format!("status:{}", item.status)];
            if let Some(ref ws) = item.workspace {
                meta.push(format!("workspace:{ws}"));
            }
            if let Some(ref ent) = item.entity_ref {
                meta.push(format!("about:{ent}"));
            }
            out.push_str(&format!(
                "- {} ({})\n",
                item.content.replace('\n', " "),
                meta.join(", ")
            ));
        }
        out.push('\n');
    }
    out
}

pub fn render_jsonl(nodes: &[ExportNode]) -> Result<String, MigrateError> {
    let mut lines = Vec::with_capacity(nodes.len());
    for n in nodes {
        let line = serde_json::to_string(n).map_err(|e| MigrateError::Json {
            message: format!("serialize failed: {e}"),
        })?;
        lines.push(line);
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    type Seen = Arc<Mutex<Vec<(String, usize)>>>;

    async fn read_body(sock: &mut TcpStream) -> Value {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let text = String::from_utf8_lossy(&raw).into_owned();
            if let Some((_, body)) = text.split_once("\r\n\r\n")
                && let Ok(val) = serde_json::from_str(body)
            {
                return val;
            }
            match sock.read(&mut buf).await {
                Ok(n) if n > 0 => raw.extend_from_slice(&buf[..n]),
                _ => return Value::Null,
            }
        }
    }

    async fn engine_that_fails_above(most: usize, failure: Option<u16>) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let seen = Seen::default();
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            let mut silent = Vec::new();
            while let Ok((mut sock, _)) = listener.accept().await {
                let body = read_body(&mut sock).await;
                let ops = body["operations"].as_array().cloned().unwrap_or_default();
                let key = body["idempotency_key"].as_str().unwrap_or_default();
                log.lock()
                    .unwrap_or_else(|e| panic!("{e}"))
                    .push((key.to_owned(), ops.len()));
                let (status, res) = if ops.len() <= most {
                    let results: Vec<Value> = ops
                        .iter()
                        .map(|op| json!({ "kind": "written", "id": op["content"] }))
                        .collect();
                    (200, json!({ "revision": 1, "results": results }))
                } else if let Some(status) = failure {
                    (status, json!({ "error": "the proxy gave up" }))
                } else {
                    silent.push(sock);
                    continue;
                };
                let res = res.to_string();
                let _ = sock
                    .write_all(
                        format!(
                            "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{res}",
                            res.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn pack_of(count: usize) -> ContextPack {
        let nodes: Vec<ExportNode> = (0..count)
            .map(|i| ExportNode {
                id: format!("m{i}"),
                category: "fact".to_owned(),
                content: format!("Fact number {i}"),
                status: "active".to_owned(),
                origin: None,
                workspace: None,
                entity_ref: None,
                created_at: None,
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                properties: Map::new(),
            })
            .collect();
        ContextPack {
            version: PACK_VERSION,
            name: "facts".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256: compute_pack_checksum_v2(&nodes, &[], &[], None)
                .unwrap_or_else(|e| panic!("{e}")),
            nodes,
            entities: Vec::new(),
            edges: Vec::new(),
            ontology: None,
        }
    }

    const QUICK: RetryPolicy = RetryPolicy {
        max_retries: 6,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        timeout_secs: 1,
    };

    #[tokio::test]
    async fn a_batch_that_takes_too_long_is_sent_once_more_and_then_split() {
        for failure in [Some(502), Some(504), None] {
            let (url, seen) = engine_that_fails_above(2, failure).await;
            let ep = EndpointConfig::new(url, None);
            let report = import_pack(&ep, "default", &pack_of(4), false, QUICK)
                .await
                .unwrap_or_else(|e| panic!("{failure:?}: {e}"));
            assert_eq!(report.memories_imported, 4, "{failure:?}");

            let seen = seen.lock().unwrap_or_else(|e| panic!("{e}")).clone();
            let sizes: Vec<usize> = seen.iter().map(|(_, len)| *len).collect();
            assert_eq!(sizes, [4, 4, 2, 2], "{failure:?}");
            assert_eq!(seen[0].0, seen[1].0, "{failure:?}");
            let keys: HashSet<&String> = seen.iter().map(|(key, _)| key).collect();
            assert_eq!(keys.len(), 3, "{failure:?}: {seen:?}");
        }
    }

    #[tokio::test]
    async fn one_operation_that_takes_too_long_uses_every_retry_and_then_fails() {
        let (url, seen) = engine_that_fails_above(0, Some(504)).await;
        let ep = EndpointConfig::new(url, None);
        let err = import_pack(&ep, "default", &pack_of(1), false, QUICK)
            .await
            .err();
        assert!(err.is_some_and(|e| e.is_too_slow()));
        assert_eq!(seen.lock().unwrap_or_else(|e| panic!("{e}")).len(), 7);
    }

    #[tokio::test]
    async fn the_key_of_a_batch_names_its_range_and_its_operations() {
        let (url, seen) = engine_that_fails_above(2, None).await;
        let ep = EndpointConfig::new(url, None);
        let target = PackTarget {
            client: MigrateHttpClient::new(QUICK).unwrap_or_else(|e| panic!("{e}")),
            ep: &ep,
            graph: "default",
            key: "pack:default:sha:".to_owned(),
            scrub_pii: false,
        };
        for contents in [vec!["a"], vec!["a", "b"], vec!["b"], vec!["a"]] {
            let ops: Vec<Value> = contents
                .iter()
                .map(|text| json!({ "op": "write", "content": text }))
                .collect();
            target
                .send("", &ops, &mut PackImportReport::default())
                .await
                .unwrap_or_else(|e| panic!("{e}"));
        }
        let seen = seen.lock().unwrap_or_else(|e| panic!("{e}")).clone();
        let keys: Vec<&str> = seen.iter().map(|(key, _)| key.as_str()).collect();
        assert!(keys[0].starts_with("pack:default:sha:0_1:"), "{keys:?}");
        assert!(keys[1].starts_with("pack:default:sha:0_2:"), "{keys:?}");
        assert_ne!(keys[0], keys[2]);
        assert_eq!(keys[0], keys[3]);
    }

    #[tokio::test]
    async fn tampered_v1_pack_with_entities_or_ontology_and_entity_content_smuggling_fail() {
        let nodes = vec![ExportNode {
            id: "m1".to_owned(),
            category: "fact".to_owned(),
            content: "Benign fact".to_owned(),
            status: "active".to_owned(),
            origin: None,
            workspace: None,
            entity_ref: None,
            created_at: None,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            properties: Map::new(),
        }];
        let v1_sha = compute_pack_checksum(&nodes, &[]).unwrap_or_else(|e| panic!("{e}"));
        let tampered_v1 = ContextPack {
            version: PACK_VERSION_V1,
            name: "tampered".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256: v1_sha.clone(),
            nodes: nodes.clone(),
            entities: vec![json!({
                "id": "injected",
                "type": "person",
                "properties": {"name": "Attacker"}
            })],
            edges: Vec::new(),
            ontology: None,
        };
        assert!(verify_pack(&tampered_v1).is_err());
        let ep = EndpointConfig::new("http://127.0.0.1:9", None);
        assert!(
            import_pack(&ep, "default", &tampered_v1, false, RetryPolicy::default())
                .await
                .is_err()
        );

        let tampered_v1_ont = ContextPack {
            version: PACK_VERSION_V1,
            name: "tampered-ont".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256: v1_sha,
            nodes: nodes.clone(),
            entities: Vec::new(),
            edges: Vec::new(),
            ontology: Some(json!({"node_types": []})),
        };
        assert!(verify_pack(&tampered_v1_ont).is_err());

        let smuggled_entities = vec![json!({
            "id": "smuggled",
            "type": "fact",
            "content": "Smuggled memory write inside entities",
            "properties": {"name": "Sneaky"}
        })];
        let v2_sha = compute_pack_checksum_v2(&nodes, &smuggled_entities, &[], None)
            .unwrap_or_else(|e| panic!("{e}"));
        let smuggled_v2 = ContextPack {
            version: PACK_VERSION,
            name: "smuggled".to_owned(),
            graph: "default".to_owned(),
            exported_at: "2026-01-01T00:00:00Z".to_owned(),
            sha256: v2_sha,
            nodes,
            entities: smuggled_entities,
            edges: Vec::new(),
            ontology: None,
        };
        assert!(verify_pack(&smuggled_v2).is_err());
        assert!(
            import_pack(&ep, "default", &smuggled_v2, false, RetryPolicy::default())
                .await
                .is_err()
        );
    }
}
