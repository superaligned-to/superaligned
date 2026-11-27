use bfm_core::access::{CatalogScope, Erase, GraphName, Lifecycle, OntologyAdmin, Read, Write};
use bfm_core::graph::types::{Edge, Node};
use bfm_core::ontology::{CreateGraphOntology, GraphOntology, OntologyDocument};
use bfm_core::temporal::{is_interval_valid_as_of, parse_instant};
use bfm_core::types::SupersessionCause;
use bfm_service::embeddings::EmbeddingSpace;
use bfm_service::fault::Fault;
use bfm_service::profile::{OntologyFormat, render_ontology_payload};
use bfm_service::service::{
    BatchAddEdgeOp, BatchAddLinksOp, BatchAddNodeOp, BatchCloseEdgeOp, BatchCloseNodeOp,
    BatchMutation, BatchRetractOp, BatchSetEdgeOp, BatchSetNodeOp, BatchUpdateAttributesOp,
    BatchWriteOp, MutationBatchRequest, WriteCondition,
};
use bfm_store::port::StorageLike;
use bfm_store::postgres::Graph;
use serde_json::{Map, Value, json};

use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

fn ontology_binding_json(binding: &GraphOntology) -> Value {
    match binding {
        GraphOntology::Unset => json!({ "mode": "unset" }),
        GraphOntology::None => json!({ "mode": "none" }),
        GraphOntology::Metamodel => json!({ "mode": "metamodel" }),
        GraphOntology::Pinned(r) => json!({
            "mode": "pinned",
            "graph": r.graph,
            "revision": r.revision,
        }),
    }
}

fn graph_json(graph: &Graph, revision: Option<i64>) -> Value {
    let mut out = Map::new();
    out.insert("name".to_owned(), Value::String(graph.name.clone()));
    out.insert(
        "ontology".to_owned(),
        ontology_binding_json(&graph.ontology_ref),
    );
    if let Some(rev) = revision {
        out.insert("revision".to_owned(), Value::from(rev));
    }
    Value::Object(out)
}

fn node_json(node: &Node) -> Value {
    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(node.id.clone()));
    out.insert("type".to_owned(), Value::String(node.kind.clone()));
    out.insert(
        "properties".to_owned(),
        Value::Object(node.properties.clone()),
    );
    if let Some(content) = &node.content {
        out.insert("content".to_owned(), Value::String(content.clone()));
    }
    if let Some(valid_at) = &node.valid_at {
        out.insert("valid_at".to_owned(), Value::String(valid_at.clone()));
    }
    if let Some(invalid_at) = &node.invalid_at {
        out.insert("invalid_at".to_owned(), Value::String(invalid_at.clone()));
    }
    out.insert(
        "provenance".to_owned(),
        Value::Object(node.provenance.clone()),
    );
    Value::Object(out)
}

fn edge_json(edge: &Edge) -> Value {
    let mut out = Map::new();
    out.insert("id".to_owned(), Value::String(edge.id.clone()));
    out.insert("type".to_owned(), Value::String(edge.kind.clone()));
    out.insert("from".to_owned(), Value::String(edge.from.clone()));
    out.insert("to".to_owned(), Value::String(edge.to.clone()));
    out.insert(
        "properties".to_owned(),
        Value::Object(edge.properties.clone()),
    );
    if let Some(valid_at) = &edge.valid_at {
        out.insert("valid_at".to_owned(), Value::String(valid_at.clone()));
    }
    if let Some(invalid_at) = &edge.invalid_at {
        out.insert("invalid_at".to_owned(), Value::String(invalid_at.clone()));
    }
    out.insert(
        "provenance".to_owned(),
        Value::Object(edge.provenance.clone()),
    );
    Value::Object(out)
}

fn parse_revision_param(raw: Option<&str>) -> Result<Option<i64>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let rev = raw
        .parse::<i64>()
        .map_err(|_| Fail::range(format!("invalid revision: {raw}")))?;
    if rev < 0 {
        return Err(Fail::range(format!(
            "revision must be non-negative, got {rev}"
        )));
    }
    Ok(Some(rev))
}

fn parse_as_of_param(raw: Option<&str>) -> Result<Option<f64>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let ms = parse_instant(raw)
        .ok_or_else(|| Fail::range(format!("invalid as_of ISO-8601 timestamp: {raw}")))?;
    Ok(Some(ms))
}

fn parse_limit_param(raw: Option<&str>) -> Result<Option<usize>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let limit = raw
        .parse::<usize>()
        .map_err(|_| Fail::range(format!("invalid limit: {raw}")))?;
    if limit == 0 {
        return Err(Fail::range("limit must be greater than 0"));
    }
    Ok(Some(limit))
}

fn parse_create_ontology(body: &Value) -> Result<CreateGraphOntology, Fail> {
    match body.get("ontology") {
        None | Some(Value::Null) => Ok(CreateGraphOntology::Default),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(CreateGraphOntology::Default),
            "none" => Ok(CreateGraphOntology::None),
            "metamodel" => Ok(CreateGraphOntology::Metamodel),
            other => Err(Fail::range(format!(
                "invalid ontology mode {other:?}; expected \"default\", \"none\", \"metamodel\", or {{\"graph\", \"revision\"?}}"
            ))),
        },
        Some(Value::Object(map)) => {
            let graph = map
                .get("graph")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Fail::range("ontology.graph must be a non-empty string"))?
                .to_owned();
            let revision = match map.get("revision") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let rev = v
                        .as_i64()
                        .ok_or_else(|| Fail::range("ontology.revision must be an integer"))?;
                    if rev < 0 {
                        return Err(Fail::range("ontology.revision must be non-negative"));
                    }
                    Some(rev)
                }
            };
            Ok(CreateGraphOntology::Ref { graph, revision })
        }
        Some(_) => Err(Fail::range(
            "ontology must be \"default\", \"none\", \"metamodel\", or an object {\"graph\", \"revision\"?}",
        )),
    }
}

fn req_str<'a>(obj: &'a Map<String, Value>, field: &str, ctx: &str) -> Result<&'a str, Fail> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::range(format!("{ctx}: {field} must be a non-empty string")))
}

fn opt_str(obj: &Map<String, Value>, field: &str) -> Result<Option<String>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(Fail::range(format!("{field} must be a string"))),
    }
}

fn opt_object(obj: &Map<String, Value>, field: &str) -> Result<Map<String, Value>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err(Fail::range(format!("{field} must be an object"))),
    }
}

fn opt_string_vec(obj: &Map<String, Value>, field: &str) -> Result<Option<Vec<String>>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| Fail::range(format!("{field} elements must be strings")))?;
                out.push(s.to_owned());
            }
            Ok(Some(out))
        }
        Some(_) => Err(Fail::range(format!("{field} must be an array of strings"))),
    }
}

fn parse_cause(raw: Option<&str>) -> Result<Option<SupersessionCause>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = match raw {
        "direct" => SupersessionCause::Direct,
        "correction" => SupersessionCause::Correction,
        "dependency" => SupersessionCause::Dependency,
        other => {
            return Err(Fail::range(format!("unknown supersession cause: {other}")));
        }
    };
    Ok(Some(parsed))
}

fn parse_write_condition(val: Option<&Value>) -> Result<WriteCondition, Fail> {
    match val {
        None | Some(Value::Null) => Ok(WriteCondition::Always),
        Some(Value::String(s)) => match s.as_str() {
            "always" => Ok(WriteCondition::Always),
            "if_absent_by_hash" => Ok(WriteCondition::IfAbsentByHash),
            "supersede_by_key" => Ok(WriteCondition::SupersedeByKey { cause: None }),
            other => Err(Fail::range(format!("unknown write condition: {other}"))),
        },
        Some(Value::Object(m)) => {
            if let Some(sub) = m.get("supersede_by_key") {
                let cause = parse_cause(
                    sub.as_object()
                        .and_then(|o| o.get("cause"))
                        .and_then(Value::as_str),
                )?;
                return Ok(WriteCondition::SupersedeByKey { cause });
            }
            if m.get("kind").and_then(Value::as_str) == Some("supersede_by_key") {
                let cause = parse_cause(m.get("cause").and_then(Value::as_str))?;
                return Ok(WriteCondition::SupersedeByKey { cause });
            }
            Err(Fail::range("invalid write condition object"))
        }
        Some(_) => Err(Fail::range("invalid write condition")),
    }
}

fn parse_batch_op(item: &Value, index: usize, c: &Call<'_>) -> Result<BatchMutation, Fail> {
    let ctx = format!("operations[{index}]");
    let obj = item
        .as_object()
        .ok_or_else(|| Fail::range(format!("{ctx}: must be an object")))?;
    let op = req_str(obj, "op", &ctx)?;
    match op {
        "add_node" => Ok(BatchMutation::AddNode(BatchAddNodeOp {
            ref_id: opt_str(obj, "ref_id")?,
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
        })),
        "set_node" => Ok(BatchMutation::SetNode(BatchSetNodeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
        })),
        "close_node" => Ok(BatchMutation::CloseNode(BatchCloseNodeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
        })),
        "add_edge" => Ok(BatchMutation::AddEdge(BatchAddEdgeOp {
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            from: req_str(obj, "from", &ctx)?.to_owned(),
            to: req_str(obj, "to", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
        })),
        "set_edge" => Ok(BatchMutation::SetEdge(BatchSetEdgeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            from: req_str(obj, "from", &ctx)?.to_owned(),
            to: req_str(obj, "to", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
        })),
        "close_edge" => Ok(BatchMutation::CloseEdge(BatchCloseEdgeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
        })),
        "write" => {
            let content = req_str(obj, "content", &ctx)?.to_owned();
            let category = req_str(obj, "category", &ctx)?.to_owned();
            let mut w = BatchWriteOp::new(&content, &category);
            w.subject = opt_str(obj, "subject")?;
            w.session_key = opt_str(obj, "session_key")?;
            w.entity_ref = opt_str(obj, "entity_ref")?;
            w.tags = opt_string_vec(obj, "tags")?;
            w.valid_at = opt_str(obj, "valid_at")?;
            w.observed_at = opt_str(obj, "observed_at")?;
            w.confidence =
                match obj.get("confidence") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_f64().ok_or_else(|| {
                        Fail::range(format!("{ctx}: confidence must be a number"))
                    })?),
                };
            w.workspace = opt_str(obj, "workspace")?;
            w.document_ref = opt_str(obj, "document_ref")?;
            w.chunk_hash = opt_str(obj, "chunk_hash")?;
            w.sources = obj.get("sources").cloned().filter(|v| !v.is_null());
            w.links = obj.get("links").cloned().filter(|v| !v.is_null());
            w.agent = c.agent.cloned();
            w.condition = parse_write_condition(obj.get("condition"))?;
            Ok(BatchMutation::Write(w))
        }
        "retract" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let cause = parse_cause(obj.get("cause").and_then(Value::as_str))?
                .unwrap_or(SupersessionCause::Direct);
            let mut r = BatchRetractOp::new(target_id, cause);
            r.reason = opt_str(obj, "reason")?;
            r.session_key = opt_str(obj, "session_key")?;
            r.trigger = opt_str(obj, "trigger")?;
            Ok(BatchMutation::Retract(r))
        }
        "add_links" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let links = obj
                .get("links")
                .filter(|v| v.is_array())
                .cloned()
                .ok_or_else(|| Fail::range(format!("{ctx}: links must be an array")))?;
            Ok(BatchMutation::AddLinks(BatchAddLinksOp {
                target_id,
                links,
            }))
        }
        "update_attributes" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let patch = obj
                .get("patch")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| Fail::range(format!("{ctx}: patch must be an object")))?;
            Ok(BatchMutation::UpdateAttributes(BatchUpdateAttributesOp {
                target_id,
                patch,
                agent: c.agent.cloned(),
            }))
        }
        other => Err(Fail::range(format!("{ctx}: unknown op {other:?}"))),
    }
}

fn parse_mutate_request(c: &Call<'_>) -> Result<MutationBatchRequest, Fail> {
    let body = c
        .body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
    let raw_ops = body
        .get("operations")
        .and_then(Value::as_array)
        .ok_or_else(|| Fail::range("operations must be a non-empty array"))?;
    let mut operations = Vec::with_capacity(raw_ops.len());
    for (idx, item) in raw_ops.iter().enumerate() {
        operations.push(parse_batch_op(item, idx, c)?);
    }
    Ok(MutationBatchRequest {
        idempotency_key: opt_str(body, "idempotency_key")?,
        session_key: opt_str(body, "session_key")?,
        operations,
    })
}

fn parse_vector(val: Option<&Value>, field: &str) -> Result<Vec<f64>, Fail> {
    let arr = val
        .and_then(Value::as_array)
        .ok_or_else(|| Fail::range(format!("{field} must be an array of numbers")))?;
    if arr.is_empty() {
        return Err(Fail::range(format!("{field} must not be empty")));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let v = item
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| Fail::range(format!("{field} must contain finite numbers")))?;
        out.push(v);
    }
    Ok(out)
}

fn parse_embedding_space(val: Option<&Value>, vec_len: usize) -> Result<EmbeddingSpace, Fail> {
    let obj = val
        .and_then(Value::as_object)
        .ok_or_else(|| Fail::range("space must be an object"))?;
    let id = req_str(obj, "id", "space")?.to_owned();
    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| id.clone(), str::to_owned);
    let dimensions = match obj.get("dimensions") {
        None | Some(Value::Null) => {
            u32::try_from(vec_len).map_err(|_| Fail::range("vector dimensions out of range"))?
        }
        Some(v) => {
            let n = v
                .as_u64()
                .ok_or_else(|| Fail::range("space.dimensions must be a positive integer"))?;
            u32::try_from(n).map_err(|_| Fail::range("space.dimensions out of range"))?
        }
    };
    let revision = obj
        .get("revision")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(EmbeddingSpace {
        id,
        model,
        dimensions,
        revision,
    })
}

fn parse_ontology_import(c: &Call<'_>) -> Result<(OntologyFormat, String), Fail> {
    let query_format = match c.url.get("format") {
        None => None,
        Some(raw) => Some(
            OntologyFormat::parse(raw)
                .ok_or_else(|| Fail::range(format!("unsupported ontology format: {raw}")))?,
        ),
    };
    let body = c
        .body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be an object or TOML payload"))?;
    if let Some(payload) = body.get("payload").and_then(Value::as_str) {
        let fmt = match body.get("format").and_then(Value::as_str) {
            Some(raw) => OntologyFormat::parse(raw)
                .ok_or_else(|| Fail::range(format!("unsupported ontology format: {raw}")))?,
            None => query_format.unwrap_or(OntologyFormat::Json),
        };
        return Ok((fmt, payload.to_owned()));
    }
    if body.contains_key("node_types") || body.contains_key("edge_types") {
        let text = serde_json::to_string(c.body)
            .map_err(|e| Fail::range(format!("invalid ontology JSON: {e}")))?;
        return Ok((OntologyFormat::Json, text));
    }
    Err(Fail::range(
        "ontology import requires either a JSON ontology document or {\"format\", \"payload\"}",
    ))
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/graphs" => {
            async {
                let _admin = c
                    .admin()
                    .ok_or_else(|| Fail::new(403, "missing catalog scope: admin"))?;
                let list = b
                    .graphs
                    .graphs()
                    .list()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?;
                let items: Vec<Value> = list.iter().map(|g| graph_json(g, None)).collect();
                Ok(Out::Json(json!({ "graphs": items })))
            }
            .await
        }
        "POST /v1/graphs" => {
            async {
                if !c.access.catalog.has(CatalogScope::GraphCreate)
                    && !c.access.catalog.has(CatalogScope::Admin)
                {
                    return Err(Fail::new(403, "missing catalog scope: graph-create"));
                }
                let name = c
                    .body
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Fail::range("name must be a non-empty string"))?;
                if GraphName::parse(name).is_none() {
                    return Err(Fail::range(format!("invalid graph name: {name}")));
                }
                let ontology = parse_create_ontology(c.body)?;
                let created = b.graphs.create_graph(name, ontology).await.map_err(fault)?;
                Ok(Out::Coded(201, graph_json(&created, Some(0))))
            }
            .await
        }
        "GET /v1/graphs/{graph}" => {
            async {
                let _read = c.permit::<Read>()?;
                let meta = b
                    .graphs
                    .graphs()
                    .get(graph_name)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .ok_or_else(|| Fail::new(404, format!("graph {graph_name} does not exist")))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let rev = svc
                    .storage()
                    .graph_revision()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .unwrap_or(0);
                Ok(Out::Json(graph_json(&meta, Some(rev))))
            }
            .await
        }
        "DELETE /v1/graphs/{graph}" => {
            async {
                let _admin = c
                    .admin()
                    .ok_or_else(|| Fail::new(403, "missing catalog scope: admin"))?;
                let deleted = b.graphs.drop_graph(graph_name).await.map_err(fault)?;
                if !deleted {
                    return Err(Fail::new(404, format!("graph {graph_name} does not exist")));
                }
                Ok(Out::Json(json!({
                    "name": graph_name,
                    "deleted": true,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/nodes" => {
            async {
                let _read = c.permit::<Read>()?;
                let revision = parse_revision_param(c.url.get("revision"))?;
                let as_of = parse_as_of_param(c.url.get("as_of"))?;
                let kind_filter = c.url.get("type").map(str::trim).filter(|s| !s.is_empty());
                let limit = parse_limit_param(c.url.get("limit"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let current_rev = svc
                    .storage()
                    .graph_revision()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .unwrap_or(0);
                let mut nodes = svc
                    .storage()
                    .nodes_at(revision)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?;
                if let Some(kind) = kind_filter {
                    nodes.retain(|n| n.kind == kind);
                }
                if let Some(ms) = as_of {
                    nodes.retain(|n| {
                        is_interval_valid_as_of(n.valid_at.as_deref(), n.invalid_at.as_deref(), ms)
                    });
                }
                if let Some(cap) = limit {
                    nodes.truncate(cap);
                }
                let items: Vec<Value> = nodes.iter().map(node_json).collect();
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "revision": revision.unwrap_or(current_rev),
                    "nodes": items,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/nodes/{id}" => {
            async {
                let _read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("node id is required"))?;
                let revision = parse_revision_param(c.url.get("revision"))?;
                let as_of = parse_as_of_param(c.url.get("as_of"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let nodes = svc
                    .storage()
                    .nodes_at(revision)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?;
                let found = nodes.into_iter().find(|n| {
                    n.id == id
                        && as_of.is_none_or(|ms| {
                            is_interval_valid_as_of(
                                n.valid_at.as_deref(),
                                n.invalid_at.as_deref(),
                                ms,
                            )
                        })
                });
                let node = found.ok_or_else(|| Fail::new(404, format!("node {id} not found")))?;
                Ok(Out::Json(node_json(&node)))
            }
            .await
        }
        "DELETE /v1/graphs/{graph}/nodes/{id}" => {
            async {
                let erase = c.permit::<Erase>()?;
                let id = c.id.ok_or_else(|| Fail::range("node id is required"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let erased = svc.erase_node(erase, id).await.map_err(fault)?;
                if !erased {
                    return Err(Fail::new(404, format!("node {id} not found")));
                }
                Ok(Out::Json(json!({
                    "id": id,
                    "erased": true,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/edges" => {
            async {
                let _read = c.permit::<Read>()?;
                let revision = parse_revision_param(c.url.get("revision"))?;
                let as_of = parse_as_of_param(c.url.get("as_of"))?;
                let kind_filter = c.url.get("type").map(str::trim).filter(|s| !s.is_empty());
                let from_filter = c.url.get("from").map(str::trim).filter(|s| !s.is_empty());
                let to_filter = c.url.get("to").map(str::trim).filter(|s| !s.is_empty());
                let limit = parse_limit_param(c.url.get("limit"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let current_rev = svc
                    .storage()
                    .graph_revision()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .unwrap_or(0);
                let mut edges = svc
                    .storage()
                    .edges_at(revision)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?;
                if let Some(kind) = kind_filter {
                    edges.retain(|e| e.kind == kind);
                }
                if let Some(from) = from_filter {
                    edges.retain(|e| e.from == from);
                }
                if let Some(to) = to_filter {
                    edges.retain(|e| e.to == to);
                }
                if let Some(ms) = as_of {
                    edges.retain(|e| {
                        is_interval_valid_as_of(e.valid_at.as_deref(), e.invalid_at.as_deref(), ms)
                    });
                }
                if let Some(cap) = limit {
                    edges.truncate(cap);
                }
                let items: Vec<Value> = edges.iter().map(edge_json).collect();
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "revision": revision.unwrap_or(current_rev),
                    "edges": items,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/edges/{id}" => {
            async {
                let _read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("edge id is required"))?;
                let revision = parse_revision_param(c.url.get("revision"))?;
                let as_of = parse_as_of_param(c.url.get("as_of"))?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let edges = svc
                    .storage()
                    .edges_at(revision)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?;
                let found = edges.into_iter().find(|e| {
                    e.id == id
                        && as_of.is_none_or(|ms| {
                            is_interval_valid_as_of(
                                e.valid_at.as_deref(),
                                e.invalid_at.as_deref(),
                                ms,
                            )
                        })
                });
                let edge = found.ok_or_else(|| Fail::new(404, format!("edge {id} not found")))?;
                Ok(Out::Json(edge_json(&edge)))
            }
            .await
        }
        "POST /v1/graphs/{graph}/mutate" => {
            async {
                let write = c.permit::<Write>()?;
                let lifecycle = c.permit::<Lifecycle>().ok();
                let req = parse_mutate_request(c)?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let outcome = svc
                    .mutate_batch(Some(write), lifecycle, &req)
                    .await
                    .map_err(fault)?;
                let rev = svc
                    .storage()
                    .graph_revision()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .unwrap_or(0);
                Ok(Out::Json(json!({
                    "revision": rev,
                    "idempotent_replay": outcome.idempotent_replay,
                    "results": outcome.results,
                })))
            }
            .await
        }
        "PUT /v1/graphs/{graph}/nodes/{id}/vectors" => {
            async {
                let write = c.permit::<Write>()?;
                let id = c.id.ok_or_else(|| Fail::range("node id is required"))?;
                let vector = parse_vector(c.body.get("vector"), "vector")?;
                let space = parse_embedding_space(c.body.get("space"), vector.len())?;
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                svc.put_vector(write, id, &space, &vector)
                    .await
                    .map_err(fault)?;
                Ok(Out::Json(json!({
                    "id": id,
                    "space": space.id,
                    "dimensions": space.dimensions,
                })))
            }
            .await
        }
        "POST /v1/graphs/{graph}/vectors/search" => {
            async {
                let read = c.permit::<Read>()?;
                let space_id = c
                    .body
                    .get("space")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Fail::range("space must be a non-empty string"))?;
                let vector = parse_vector(c.body.get("vector"), "vector")?;
                let limit = match c.body.get("limit") {
                    None | Some(Value::Null) => 10_usize,
                    Some(v) => {
                        let n = v
                            .as_u64()
                            .ok_or_else(|| Fail::range("limit must be a positive integer"))?;
                        if n == 0 || n > 1000 {
                            return Err(Fail::range("limit must be between 1 and 1000"));
                        }
                        usize::try_from(n).unwrap_or(1000)
                    }
                };
                let svc = b.graphs.get(graph_name).await.map_err(fault)?;
                let hits = svc
                    .nearest(read, space_id, &vector, limit)
                    .await
                    .map_err(fault)?;
                let items: Vec<Value> = hits
                    .into_iter()
                    .map(|h| json!({ "id": h.id, "score": h.score }))
                    .collect();
                Ok(Out::Json(json!({
                    "space": space_id,
                    "hits": items,
                })))
            }
            .await
        }
        "GET /v1/graphs/{graph}/ontology" => {
            async {
                let _read = c.permit::<Read>()?;
                let format = match c.url.get("format") {
                    None => OntologyFormat::Json,
                    Some(raw) => OntologyFormat::parse(raw).ok_or_else(|| {
                        Fail::range(format!("unsupported ontology format: {raw}"))
                    })?,
                };
                let revision = parse_revision_param(c.url.get("revision"))?;
                let meta = b
                    .graphs
                    .graphs()
                    .get(graph_name)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .ok_or_else(|| Fail::new(404, format!("graph {graph_name} does not exist")))?;
                let doc = match &meta.ontology_ref {
                    GraphOntology::Metamodel => b
                        .graphs
                        .export_ontology_document(graph_name, revision)
                        .await
                        .map_err(fault)?,
                    GraphOntology::Pinned(r) => {
                        let ont_graph = GraphName::parse(&r.graph).ok_or_else(|| {
                            Fail::new(500, format!("invalid ontology graph name: {}", r.graph))
                        })?;
                        let _ont_read = c.access.permit::<Read>(&ont_graph)?;
                        if let Some(req_rev) = revision
                            && req_rev != r.revision
                        {
                            return Err(Fail::range(format!(
                                "graph {graph_name} is pinned to ontology revision {}, cannot export revision {req_rev}",
                                r.revision
                            )));
                        }
                        b.graphs
                            .export_ontology_document(&r.graph, Some(r.revision))
                            .await
                            .map_err(fault)?
                    }
                    GraphOntology::None | GraphOntology::Unset => OntologyDocument {
                        name: Some(graph_name.to_owned()),
                        node_types: Vec::new(),
                        edge_types: Vec::new(),
                    },
                };
                match format {
                    OntologyFormat::Json => {
                        let val = serde_json::to_value(&doc)
                            .map_err(|e| Fail::other(format!("serialize ontology: {e}")))?;
                        Ok(Out::Json(val))
                    }
                    OntologyFormat::ProfileToml => {
                        let text = render_ontology_payload(OntologyFormat::ProfileToml, &doc)
                            .map_err(Fail::other)?;
                        Ok(Out::Text(200, "application/toml", text))
                    }
                }
            }
            .await
        }
        "POST /v1/graphs/{graph}/ontology/import" => {
            async {
                let admin = c.permit::<OntologyAdmin>()?;
                let (format, payload) = parse_ontology_import(c)?;
                let outcome = b
                    .graphs
                    .import_ontology_as_admin(graph_name, format, &payload, admin)
                    .await
                    .map_err(fault)?;
                let val = serde_json::to_value(&outcome)
                    .map_err(|e| Fail::other(format!("serialize ontology import outcome: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}
