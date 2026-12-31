use crate::core::access::{
    Access, CatalogScope, Erase, GraphName, Lifecycle, OntologyAdmin, Read, Write,
};
use crate::core::content_hash::sha256_hex;
use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{CreateGraphOntology, GraphOntology, OntologyDocument};
use crate::core::search::nodes::is_visible;
use crate::core::temporal::{is_interval_valid_as_of, parse_instant};
use crate::core::types::{MemoryOrigin, MemoryStatus, SupersessionCause};
use crate::service::fault::Fault;
use crate::service::ontology::parse_ontology_spec;
use crate::service::service::{
    ApplyOutcome, ApplyRequest, BatchAddEdgeOp, BatchAddLinksOp, BatchAddNodeOp, BatchCloseEdgeOp,
    BatchCloseNodeOp, BatchOp, BatchRetractOp, BatchSetEdgeOp, BatchSetNodeOp,
    BatchUpdateAttributesOp, BatchUpdateLifecycleOp, BatchWriteOp, EdgeCondition, MAX_BATCH_OPS,
    MAX_DEDUP_FIELD_NAME_LEN, MAX_DEDUP_FIELDS, NodeCondition, WriteCondition,
};
use crate::store::port::StorageLike;
use crate::store::postgres::Graph;
use serde_json::{Map, Value, json};

use super::{ServiceBackend, fail_of};
use crate::server::seam::{Call, Fail, Out};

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
        "schema".to_owned(),
        ontology_binding_json(&graph.ontology_ref),
    );
    out.insert(
        "ontology".to_owned(),
        ontology_binding_json(&graph.ontology_ref),
    );
    out.insert("is_default".to_owned(), Value::Bool(graph.is_default));
    if let Some(rev) = revision {
        out.insert("revision".to_owned(), Value::from(rev));
    }
    Value::Object(out)
}

pub(super) fn node_json(node: &Node) -> Value {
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

async fn checked_revision<S: StorageLike>(storage: &S, revision: Option<i64>) -> Result<i64, Fail> {
    let cur = storage
        .graph_revision()
        .await
        .map_err(|e| fail_of(&Fault::from(e)))?;
    if let (Some(cur), Some(req)) = (cur, revision)
        && req > cur
    {
        return Err(Fail::range(format!(
            "revision {req} is out of range (current: {cur})"
        )));
    }
    Ok(cur.unwrap_or(0))
}

pub(super) fn parse_as_of_param(raw: Option<&str>) -> Result<Option<f64>, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let ms = parse_instant(raw)
        .ok_or_else(|| Fail::range(format!("invalid as_of ISO-8601 timestamp: {raw}")))?;
    Ok(Some(ms))
}

const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 1000;
const MAX_LIST_OFFSET: usize = 1_000_000;

fn parse_limit_param(raw: Option<&str>) -> Result<usize, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_LIST_LIMIT);
    };
    let limit = raw
        .parse::<usize>()
        .map_err(|_| Fail::range(format!("invalid limit: {raw}")))?;
    if limit == 0 || limit > MAX_LIST_LIMIT {
        return Err(Fail::range(format!(
            "limit must be between 1 and {MAX_LIST_LIMIT}"
        )));
    }
    Ok(limit)
}

async fn page_as_of<T, F, Fut>(
    limit: usize,
    offset: usize,
    mut fetch: F,
    keep: impl Fn(&T) -> bool,
) -> Result<Vec<T>, Fail>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<Vec<T>, Fail>>,
{
    let mut kept = Vec::new();
    let mut skipped = 0;
    let mut scanned = 0;
    loop {
        let page = fetch(scanned).await?;
        let n = page.len();
        scanned += n;
        for x in page {
            if !keep(&x) {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            kept.push(x);
        }
        if n < MAX_LIST_LIMIT || kept.len() > limit {
            return Ok(kept);
        }
    }
}

fn parse_offset_param(raw: Option<&str>) -> Result<usize, Fail> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    let offset = raw
        .parse::<usize>()
        .map_err(|_| Fail::range(format!("invalid offset: {raw}")))?;
    if offset > MAX_LIST_OFFSET {
        return Err(Fail::range(format!(
            "offset must be between 0 and {MAX_LIST_OFFSET}"
        )));
    }
    Ok(offset)
}

fn parse_ontology_value(val: &Value, allow_metamodel: bool) -> Result<CreateGraphOntology, Fail> {
    let parsed = match val {
        Value::String(s) => parse_ontology_spec(s).map_err(Fail::range)?,
        Value::Object(map) => {
            let graph = map
                .get("graph")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Fail::range("schema.graph must be a non-empty string"))?;
            if GraphName::parse(graph).is_none() {
                return Err(Fail::range(format!("invalid schema graph name: {graph}")));
            }
            let revision = match map.get("revision") {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let rev = v
                        .as_i64()
                        .ok_or_else(|| Fail::range("schema.revision must be an integer"))?;
                    if rev < 0 {
                        return Err(Fail::range("schema.revision must be non-negative"));
                    }
                    Some(rev)
                }
            };
            CreateGraphOntology::Ref {
                graph: graph.to_owned(),
                revision,
            }
        }
        _ => {
            let msg = if allow_metamodel {
                "schema must be \"default\", \"none\", \"metamodel\", \"<profile>\", \"<profile>@<rev>\", or an object {\"graph\", \"revision\"?}"
            } else {
                "schema must be \"default\", \"none\", \"<profile>\", \"<profile>@<rev>\", or an object {\"graph\", \"revision\"?}"
            };
            return Err(Fail::range(msg));
        }
    };
    if !allow_metamodel && matches!(parsed, CreateGraphOntology::Metamodel) {
        return Err(Fail::range(
            "cannot convert an existing graph into a metamodel schema graph",
        ));
    }
    Ok(parsed)
}

fn schema_field(body: &Value) -> Result<Option<&Value>, Fail> {
    let given = |field: &str| body.get(field).filter(|v| !v.is_null());
    match (given("schema"), given("ontology")) {
        (Some(schema), Some(ontology)) if schema != ontology => Err(Fail::range(
            "schema and ontology must match when both are given",
        )),
        (schema, ontology) => Ok(schema.or(ontology)),
    }
}

fn parse_create_ontology(body: &Value) -> Result<CreateGraphOntology, Fail> {
    match schema_field(body)? {
        None => Ok(CreateGraphOntology::Default),
        Some(v) => parse_ontology_value(v, true),
    }
}

fn parse_bind_ontology(body: &Value) -> Result<CreateGraphOntology, Fail> {
    match schema_field(body)? {
        None => Err(Fail::range("schema is required")),
        Some(v) => parse_ontology_value(v, false),
    }
}

pub(super) fn req_str<'a>(
    obj: &'a Map<String, Value>,
    field: &str,
    ctx: &str,
) -> Result<&'a str, Fail> {
    obj.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::range(format!("{ctx}: {field} must be a non-empty string")))
}

pub(super) fn opt_str(obj: &Map<String, Value>, field: &str) -> Result<Option<String>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(Fail::range(format!("{field} must be a string"))),
    }
}

pub(super) fn opt_bool(obj: &Map<String, Value>, field: &str) -> Result<Option<bool>, Fail> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(_) => Err(Fail::range(format!("{field} must be a boolean"))),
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

fn parse_node_condition(val: Option<&Value>, ctx: &str) -> Result<NodeCondition, Fail> {
    match val {
        None | Some(Value::Null) => Ok(NodeCondition::Always),
        Some(Value::String(s)) => match s.as_str() {
            "always" => Ok(NodeCondition::Always),
            "if_absent_by_name" => Ok(NodeCondition::IfAbsentByName),
            other => Err(Fail::range(format!(
                "{ctx}: unknown node condition: {other}"
            ))),
        },
        Some(Value::Object(m)) => {
            if let Some(sub) = m.get("if_absent_by_fields") {
                let fields = parse_condition_fields(sub, ctx)?;
                return Ok(NodeCondition::IfAbsentByFields { fields });
            }
            match m.get("kind").and_then(Value::as_str) {
                Some("always") => Ok(NodeCondition::Always),
                Some("if_absent_by_name") => Ok(NodeCondition::IfAbsentByName),
                Some("if_absent_by_fields") => {
                    let raw = m.get("fields").ok_or_else(|| {
                        Fail::range(format!(
                            "{ctx}: condition.fields must be a non-empty array of strings"
                        ))
                    })?;
                    let fields = parse_condition_fields(raw, ctx)?;
                    Ok(NodeCondition::IfAbsentByFields { fields })
                }
                _ => Err(Fail::range(format!("{ctx}: invalid node condition object"))),
            }
        }
        Some(_) => Err(Fail::range(format!("{ctx}: invalid node condition"))),
    }
}

fn parse_condition_fields(val: &Value, ctx: &str) -> Result<Vec<String>, Fail> {
    let arr = val.as_array().ok_or_else(|| {
        Fail::range(format!(
            "{ctx}: if_absent_by_fields must be a non-empty array of strings"
        ))
    })?;
    if arr.is_empty() {
        return Err(Fail::range(format!(
            "{ctx}: if_absent_by_fields must not be empty"
        )));
    }
    if arr.len() > MAX_DEDUP_FIELDS {
        return Err(Fail::range(format!(
            "{ctx}: if_absent_by_fields accepts at most {MAX_DEDUP_FIELDS} fields"
        )));
    }
    let mut fields = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Fail::range(format!(
                    "{ctx}: if_absent_by_fields elements must be non-empty strings"
                ))
            })?;
        if s.chars().count() > MAX_DEDUP_FIELD_NAME_LEN {
            return Err(Fail::range(format!(
                "{ctx}: if_absent_by_fields field name exceeds {MAX_DEDUP_FIELD_NAME_LEN} characters"
            )));
        }
        if !fields.iter().any(|existing| existing == s) {
            fields.push(s.to_owned());
        }
    }
    Ok(fields)
}

fn parse_edge_condition(val: Option<&Value>, ctx: &str) -> Result<EdgeCondition, Fail> {
    match val {
        None | Some(Value::Null) => Ok(EdgeCondition::Always),
        Some(Value::String(s)) => match s.as_str() {
            "always" => Ok(EdgeCondition::Always),
            "if_absent" => Ok(EdgeCondition::IfAbsent),
            other => Err(Fail::range(format!(
                "{ctx}: unknown edge condition: {other}"
            ))),
        },
        Some(Value::Object(m)) => match m.get("kind").and_then(Value::as_str) {
            Some("always") => Ok(EdgeCondition::Always),
            Some("if_absent") => Ok(EdgeCondition::IfAbsent),
            _ => Err(Fail::range(format!("{ctx}: invalid edge condition object"))),
        },
        Some(_) => Err(Fail::range(format!("{ctx}: invalid edge condition"))),
    }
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

fn parse_batch_relations(
    obj: &Map<String, Value>,
    ctx: &str,
) -> Result<Vec<(String, String)>, Fail> {
    let Some(raw) = obj.get("relations").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = raw
        .as_array()
        .ok_or_else(|| Fail::range(format!("{ctx}: relations must be an array")))?;
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        match item {
            Value::Object(map) => {
                let label = map
                    .get("label")
                    .or_else(|| map.get("type"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Fail::range(format!(
                            "{ctx}: relations[{i}] requires non-empty \"label\" or \"type\""
                        ))
                    })?;
                let target = map
                    .get("target")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Fail::range(format!(
                            "{ctx}: relations[{i}].target must be a non-empty string"
                        ))
                    })?;
                out.push((label.to_owned(), target.to_owned()));
            }
            Value::Array(pair) => {
                if pair.len() != 2 {
                    return Err(Fail::range(format!(
                        "{ctx}: relations[{i}] tuple must have exactly 2 strings"
                    )));
                }
                let label = pair[0]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Fail::range(format!(
                            "{ctx}: relations[{i}][0] must be a non-empty string"
                        ))
                    })?;
                let target = pair[1]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        Fail::range(format!(
                            "{ctx}: relations[{i}][1] must be a non-empty string"
                        ))
                    })?;
                out.push((label.to_owned(), target.to_owned()));
            }
            _ => {
                return Err(Fail::range(format!(
                    "{ctx}: relations[{i}] must be an object or [label, target] pair"
                )));
            }
        }
    }
    Ok(out)
}

fn parse_batch_op(item: &Value, index: usize) -> Result<BatchOp, Fail> {
    let ctx = format!("operations[{index}]");
    let obj = item
        .as_object()
        .ok_or_else(|| Fail::range(format!("{ctx}: must be an object")))?;
    let op = req_str(obj, "op", &ctx)?;
    match op {
        "add_node" => Ok(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: opt_str(obj, "ref_id")?,
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
            condition: parse_node_condition(obj.get("condition"), &ctx)?,
        })),
        "set_node" => Ok(BatchOp::SetNode(BatchSetNodeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
        })),
        "close_node" => Ok(BatchOp::CloseNode(BatchCloseNodeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
        })),
        "add_edge" => Ok(BatchOp::AddEdge(BatchAddEdgeOp {
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            from: req_str(obj, "from", &ctx)?.to_owned(),
            to: req_str(obj, "to", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
            condition: parse_edge_condition(obj.get("condition"), &ctx)?,
        })),
        "set_edge" => Ok(BatchOp::SetEdge(BatchSetEdgeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
            kind: req_str(obj, "type", &ctx)?.to_owned(),
            from: req_str(obj, "from", &ctx)?.to_owned(),
            to: req_str(obj, "to", &ctx)?.to_owned(),
            properties: opt_object(obj, "properties")?,
            valid_at: opt_str(obj, "valid_at")?,
            invalid_at: opt_str(obj, "invalid_at")?,
            provenance: opt_object(obj, "provenance")?,
        })),
        "close_edge" => Ok(BatchOp::CloseEdge(BatchCloseEdgeOp {
            id: req_str(obj, "id", &ctx)?.to_owned(),
        })),
        "write" => {
            let content = req_str(obj, "content", &ctx)?.to_owned();
            let category = match opt_str(obj, "category")? {
                Some(raw) if !raw.trim().is_empty() => raw.trim().to_owned(),
                _ => match opt_str(obj, "type")? {
                    Some(raw) if !raw.trim().is_empty() => raw.trim().to_owned(),
                    _ => {
                        return Err(Fail::range(format!(
                            "{ctx}: category must be a non-empty string"
                        )));
                    }
                },
            };
            let mut w = BatchWriteOp::new(&content, &category);
            w.ref_id = opt_str(obj, "ref_id")?;
            w.subject = opt_str(obj, "subject")?;
            w.session_key = opt_str(obj, "session_key")?;
            w.entity_ref = opt_str(obj, "entity_ref")?;
            if let Some(raw_attrs) = obj.get("structured_attributes").filter(|v| !v.is_null()) {
                let map = raw_attrs.as_object().ok_or_else(|| {
                    Fail::range(format!("{ctx}: structured_attributes must be an object"))
                })?;
                let mut pairs = Vec::with_capacity(map.len());
                let mut bools = Vec::new();
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        pairs.push((k.clone(), s.to_owned()));
                    } else if let Some(b) = v.as_bool() {
                        bools.push((k.clone(), b));
                    } else {
                        return Err(Fail::range(format!(
                            "{ctx}: structured_attributes.{k} must be a string or boolean"
                        )));
                    }
                }
                if !pairs.is_empty() {
                    w.structured_attributes = Some(pairs);
                }
                w.structured_attribute_bools = bools;
            }
            w.tags = opt_string_vec(obj, "tags")?;
            w.valid_at = opt_str(obj, "valid_at")?;
            w.invalid_at = opt_str(obj, "invalid_at")?;
            w.observed_at = opt_str(obj, "observed_at")?;
            w.recorded_at = opt_str(obj, "recorded_at")?;
            w.created_at = opt_str(obj, "created_at")?;
            w.updated_at = opt_str(obj, "updated_at")?;
            w.confidence =
                match obj.get("confidence") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_f64().ok_or_else(|| {
                        Fail::range(format!("{ctx}: confidence must be a number"))
                    })?),
                };
            w.pinned = opt_bool(obj, "pinned")?;
            w.agent = opt_str(obj, "agent")?;
            w.workspace = opt_str(obj, "workspace")?;
            w.document_ref = opt_str(obj, "document_ref")?;
            w.chunk_hash = opt_str(obj, "chunk_hash")?;
            w.sources = obj.get("sources").cloned().filter(|v| !v.is_null());
            w.links = obj.get("links").cloned().filter(|v| !v.is_null());
            w.relations = parse_batch_relations(obj, &ctx)?;
            w.condition = parse_write_condition(obj.get("condition"))?;
            if let Some(raw_origin) = opt_str(obj, "origin")? {
                w.origin = Some(MemoryOrigin::parse(&raw_origin).ok_or_else(|| {
                    Fail::range(format!("{ctx}: origin must be 'explicit' or 'inferred'"))
                })?);
            }
            if let Some(raw_status) = opt_str(obj, "status")? {
                w.status =
                    Some(MemoryStatus::parse(&raw_status).ok_or_else(|| {
                        Fail::range(format!("{ctx}: invalid status {raw_status:?}"))
                    })?);
            }
            w.scope = opt_str(obj, "scope")?;
            w.corroborations = opt_string_vec(obj, "corroborations")?;
            w.derived_from = opt_string_vec(obj, "derived_from")?;
            w.consolidated = obj
                .get("consolidated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(sup) = opt_string_vec(obj, "supersedes")? {
                w.supersedes = sup;
            }
            w.supersession_cause =
                parse_cause(obj.get("supersession_cause").and_then(Value::as_str))?;
            w.retraction_reason = opt_str(obj, "retraction_reason")?;
            w.provenance = opt_object(obj, "provenance")?;
            let mut merged_props = opt_object(obj, "properties")?;
            for (k, v) in opt_object(obj, "extra_properties")? {
                merged_props.insert(k, v);
            }
            if w.pinned.is_none()
                && let Some(flag) = opt_bool(&merged_props, "pinned")?
            {
                w.pinned = Some(flag);
            }
            if w.recorded_at.is_none() {
                w.recorded_at = opt_str(&merged_props, "recorded_at")?;
            }
            if w.created_at.is_none() {
                w.created_at =
                    opt_str(&merged_props, "created_at")?.or(opt_str(&merged_props, "created")?);
            }
            if w.updated_at.is_none() {
                w.updated_at =
                    opt_str(&merged_props, "updated_at")?.or(opt_str(&merged_props, "updated")?);
            }
            if w.agent.is_none() {
                w.agent = opt_str(&merged_props, "agent")?;
            }
            if w.corroborations.is_none() {
                w.corroborations = opt_string_vec(&merged_props, "corroborations")?;
            }
            w.extra_properties = merged_props;
            Ok(BatchOp::Write(w))
        }
        "update_lifecycle" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let status = match opt_str(obj, "status")? {
                None => None,
                Some(raw) => Some(
                    MemoryStatus::parse(&raw)
                        .ok_or_else(|| Fail::range(format!("{ctx}: invalid status {raw:?}")))?,
                ),
            };
            let origin = match opt_str(obj, "origin")? {
                None => None,
                Some(raw) => Some(MemoryOrigin::parse(&raw).ok_or_else(|| {
                    Fail::range(format!("{ctx}: origin must be 'explicit' or 'inferred'"))
                })?),
            };
            let corroborate_session = opt_str(obj, "corroborate_session")?;
            let confirm = obj.get("confirm").and_then(Value::as_bool).unwrap_or(false);
            let pinned = opt_bool(obj, "pinned")?;
            let superseded_by = opt_str(obj, "superseded_by")?;
            let invalid_at = opt_str(obj, "invalid_at")?;
            let cause = parse_cause(obj.get("cause").and_then(Value::as_str))?;
            let reason = opt_str(obj, "reason")?;
            Ok(BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                target_id,
                status,
                origin,
                corroborate_session,
                confirm,
                pinned,
                superseded_by,
                invalid_at,
                cause,
                reason,
            }))
        }
        "retract" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let cause = parse_cause(obj.get("cause").and_then(Value::as_str))?
                .unwrap_or(SupersessionCause::Direct);
            let mut r = BatchRetractOp::new(target_id, cause);
            r.reason = opt_str(obj, "reason")?;
            Ok(BatchOp::Retract(r))
        }
        "add_links" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let links = obj
                .get("links")
                .filter(|v| v.is_array())
                .cloned()
                .ok_or_else(|| Fail::range(format!("{ctx}: links must be an array")))?;
            Ok(BatchOp::AddLinks(BatchAddLinksOp { target_id, links }))
        }
        "update_attributes" => {
            let target_id = req_str(obj, "target_id", &ctx)?.to_owned();
            let patch = obj
                .get("patch")
                .filter(|v| v.is_object())
                .cloned()
                .ok_or_else(|| Fail::range(format!("{ctx}: patch must be an object")))?;
            Ok(BatchOp::UpdateAttributes(BatchUpdateAttributesOp {
                target_id,
                patch,
            }))
        }
        other => Err(Fail::range(format!("{ctx}: unknown op {other:?}"))),
    }
}

fn parse_apply_request(body: &Value) -> Result<ApplyRequest, Fail> {
    let body = body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
    let raw_ops = body
        .get("operations")
        .and_then(Value::as_array)
        .ok_or_else(|| Fail::range("operations must be a non-empty array"))?;
    if raw_ops.len() > MAX_BATCH_OPS {
        return Err(Fail::range(format!(
            "operations must contain at most {MAX_BATCH_OPS} entries"
        )));
    }
    let mut operations = Vec::with_capacity(raw_ops.len());
    for (idx, item) in raw_ops.iter().enumerate() {
        operations.push(parse_batch_op(item, idx)?);
    }
    Ok(ApplyRequest {
        idempotency_key: opt_str(body, "idempotency_key")?,
        session_key: opt_str(body, "session_key")?,
        agent: opt_str(body, "agent")?,
        operations,
    })
}

fn request_hash(body: &Value) -> Option<String> {
    body.get("idempotency_key").filter(|key| !key.is_null())?;
    let mut fields = body.as_object()?.clone();
    fields.shift_remove("idempotency_key");
    let mut canonical = Value::Object(fields);
    canonical.sort_all_objects();
    Some(sha256_hex(&canonical.to_string()))
}

async fn outcome_json(storage: &impl StorageLike, outcome: &ApplyOutcome) -> Result<Value, Fail> {
    let rev = storage
        .graph_revision()
        .await
        .map_err(|e| fail_of(&Fault::from(e)))?
        .unwrap_or(0);
    Ok(json!({
        "revision": rev,
        "idempotent_replay": outcome.idempotent_replay,
        "results": outcome.results,
    }))
}

pub(super) async fn answered(
    b: &ServiceBackend,
    access: &Access,
    graph: &GraphName,
    asked: &Value,
) -> Result<Option<Value>, Fail> {
    let write = access.permit::<Write>(graph)?;
    let (Some(hash), Some(key)) = (request_hash(asked), asked["idempotency_key"].as_str()) else {
        return Ok(None);
    };
    let svc = b.graph_service(graph.as_str()).await?;
    let stored = svc
        .answered(write, key, &hash)
        .await
        .map_err(|f| fail_of(&f))?;
    match stored {
        Some(outcome) => outcome_json(svc.storage(), &outcome).await.map(Some),
        None => Ok(None),
    }
}

pub(super) async fn require_playbook_steps<P>(
    b: &ServiceBackend,
    c: &Call<'_, P>,
) -> Result<(), Fail> {
    let write = c.permit::<Write>()?;
    let req = parse_apply_request(c.body)?;
    b.graph_service(c.graph.as_str())
        .await?
        .require_playbook_steps(write, &req)
        .await
        .map_err(|f| fail_of(&f))
}

fn parse_ontology_import(c: &Call<'_>) -> Result<OntologyDocument, Fail> {
    let body = c
        .body
        .as_object()
        .ok_or_else(|| Fail::range("request body must be a schema document in JSON"))?;
    if !body.contains_key("node_types") && !body.contains_key("edge_types") {
        return Err(Fail::range(
            "schema import requires a schema document in JSON with node_types or edge_types",
        ));
    }
    serde_json::from_value(c.body.clone())
        .map_err(|e| Fail::range(format!("invalid schema JSON: {e}")))
}

pub(super) async fn handle(b: &ServiceBackend, c: &Call<'_>) -> Option<Result<Out, Fail>> {
    let fault = |f: Fault| fail_of(&f);
    let graph_name = c.graph.as_str();
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/graphs" => {
            async {
                let _admin = c
                    .admin()
                    .ok_or_else(|| Fail::new(403, "missing catalog scope: admin"))?;
                b.ensure_ontology_ready().await?;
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
                if matches!(ontology, CreateGraphOntology::Default) {
                    b.ensure_ontology_ready().await?;
                }
                if let CreateGraphOntology::Ref {
                    graph: ref ont_name,
                    ..
                } = ontology
                {
                    let ont_graph = GraphName::parse(ont_name).ok_or_else(|| {
                        Fail::range(format!("invalid schema graph name: {ont_name}"))
                    })?;
                    let _ont_read = c.access.permit::<Read>(&ont_graph)?;
                }
                let created = b.graphs.create_graph(name, ontology).await.map_err(fault)?;
                Ok(Out::Coded(201, graph_json(&created, Some(0))))
            }
            .await
        }
        "GET /v1/graphs/{graph}" => {
            async {
                let _read = c.permit::<Read>()?;
                b.ensure_graph_ontology_ready(graph_name).await?;
                let meta = b
                    .graphs
                    .graphs()
                    .get(graph_name)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .ok_or_else(|| Fail::new(404, format!("graph {graph_name} does not exist")))?;
                let svc = b.graph_service(graph_name).await?;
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
        "PATCH /v1/graphs/{graph}" => {
            async {
                let _admin = c
                    .admin()
                    .ok_or_else(|| Fail::new(403, "missing catalog scope: admin"))?;
                let body = c
                    .body
                    .as_object()
                    .ok_or_else(|| Fail::range("request body must be a JSON object"))?;
                let new_name = match body.get("name") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            return Err(Fail::range("name must be a non-empty string"));
                        }
                        if GraphName::parse(trimmed).is_none() {
                            return Err(Fail::range(format!("invalid graph name: {trimmed}")));
                        }
                        Some(trimmed.to_owned())
                    }
                    Some(_) => return Err(Fail::range("name must be a non-empty string")),
                };
                let is_default = match body.get("is_default") {
                    None | Some(Value::Null) => None,
                    Some(Value::Bool(flag)) => Some(*flag),
                    Some(_) => return Err(Fail::range("is_default must be a boolean")),
                };
                if new_name.is_none() && is_default.is_none() {
                    return Err(Fail::range(
                        "at least one of name or is_default must be provided",
                    ));
                }
                let updated = b
                    .graphs
                    .update_graph(graph_name, new_name.as_deref(), is_default)
                    .await
                    .map_err(fault)?;
                let svc = b.graph_service(&updated.name).await?;
                let rev = svc
                    .storage()
                    .graph_revision()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .unwrap_or(0);
                Ok(Out::Json(graph_json(&updated, Some(rev))))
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
        "GET /v1/graphs/{graph}/stats" => {
            async {
                let _read = c.permit::<Read>()?;
                b.ensure_graph_ontology_ready(graph_name).await?;
                let meta = b
                    .graphs
                    .graphs()
                    .get(graph_name)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .ok_or_else(|| Fail::new(404, format!("graph {graph_name} does not exist")))?;
                let svc = b.graph_service(graph_name).await?;
                let stats = svc
                    .storage()
                    .graph_stats()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "revision": stats.revision,
                    "schema": ontology_binding_json(&meta.ontology_ref),
                    "ontology": ontology_binding_json(&meta.ontology_ref),
                    "nodes": stats.nodes,
                    "edges": stats.edges,
                    "untyped_nodes": stats.untyped_nodes,
                    "node_types": stats.node_types,
                    "edge_types": stats.edge_types,
                    "agents": stats.agents,
                    "node_statuses": stats.node_statuses,
                })))
            }
            .await
        }
        "POST /v1/graphs/{graph}/gc" => {
            async {
                let erase = c.permit::<Erase>()?;
                let dry_run = match c.body {
                    Value::Null => false,
                    Value::Object(map) => match map.get("dry_run") {
                        None | Some(Value::Null) => false,
                        Some(Value::Bool(flag)) => *flag,
                        Some(_) => return Err(Fail::range("dry_run must be a boolean")),
                    },
                    _ => return Err(Fail::range("request body must be a JSON object")),
                };
                let svc = b.graph_service(graph_name).await?;
                let (rev, report) = svc.gc(erase, dry_run).await.map_err(fault)?;
                Ok(Out::Json(json!({
                    "graph": graph_name,
                    "dry_run": dry_run,
                    "revision": rev,
                    "orphan_turns_pruned": report.orphan_turns_pruned,
                    "co_occurs_edges_removed": report.co_occurs_edges_removed,
                    "duplicate_nodes_merged": report.duplicate_nodes_merged,
                    "prefixed_nodes_normalized": report.prefixed_nodes_normalized,
                    "edges_rewired": report.edges_rewired,
                    "edges_deduplicated": report.edges_deduplicated,
                    "memories_promoted": report.memories_promoted,
                    "empty_memories_closed": report.empty_memories_closed,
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
                let offset = parse_offset_param(c.url.get("offset"))?;
                let svc = b.graph_service(graph_name).await?;
                let st = svc.storage();
                let current_rev = checked_revision(st, revision).await?;
                let fetch = |cap: usize, skip: usize| async move {
                    st.list_nodes_filtered(kind_filter, revision, Some(cap), Some(skip))
                        .await
                        .map_err(|e| fault(Fault::from(e)))
                };
                let mut nodes = match as_of {
                    None => fetch(limit + 1, offset).await?,
                    Some(ms) => {
                        page_as_of(
                            limit,
                            offset,
                            |skip| fetch(MAX_LIST_LIMIT, skip),
                            |n| is_visible(n, ms),
                        )
                        .await?
                    }
                };
                let has_more = nodes.len() > limit;
                nodes.truncate(limit);
                let items: Vec<Value> = nodes.iter().map(node_json).collect();
                let mut out = Map::new();
                out.insert("graph".to_owned(), json!(graph_name));
                out.insert(
                    "revision".to_owned(),
                    json!(revision.unwrap_or(current_rev)),
                );
                out.insert("nodes".to_owned(), Value::Array(items));
                out.insert("has_more".to_owned(), Value::Bool(has_more));
                if has_more {
                    out.insert(
                        "next_offset".to_owned(),
                        json!(offset.saturating_add(nodes.len())),
                    );
                }
                Ok(Out::Json(Value::Object(out)))
            }
            .await
        }
        "GET /v1/internal/graphs/{graph}/changes" => {
            async {
                let _read = c.permit::<Read>()?;
                let since = parse_revision_param(c.url.get("since"))?
                    .ok_or_else(|| Fail::range("since is required"))?;
                let kind = c.url.get("kind").unwrap_or("nodes");
                let revision = parse_revision_param(c.url.get("revision"))?;
                let limit = parse_limit_param(c.url.get("limit"))?;
                let offset = parse_offset_param(c.url.get("offset"))?;
                let after = c.url.get("after").filter(|id| !id.is_empty());
                let svc = b.graph_service(graph_name).await?;
                let st = svc.storage();
                let cur = checked_revision(st, revision).await?;
                let rev = revision.unwrap_or(cur);
                let (rows, removed, next_after): (Vec<Value>, _, _) = match kind {
                    "nodes" => st
                        .changed_nodes(since, rev, limit, offset, after)
                        .await
                        .map(|c| (c.rows.iter().map(node_json).collect(), c.removed, c.next_after)),
                    "edges" => st
                        .changed_edges(since, rev, limit, offset, after)
                        .await
                        .map(|c| (c.rows.iter().map(edge_json).collect(), c.removed, c.next_after)),
                    _ => return Err(Fail::range("kind must be nodes or edges")),
                }
                .map_err(|e| fault(Fault::from(e)))?;
                let mut out = json!({
                    "graph": graph_name,
                    "revision": rev,
                    kind: rows,
                    "removed": removed,
                    "has_more": next_after.is_some(),
                });
                if let Some(id) = next_after {
                    out["next_after"] = Value::String(id);
                }
                Ok(Out::Json(out))
            }
            .await
        }
        "GET /v1/graphs/{graph}/nodes/{id}" => {
            async {
                let _read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("node id is required"))?;
                let revision = parse_revision_param(c.url.get("revision"))?;
                let as_of = parse_as_of_param(c.url.get("as_of"))?;
                let svc = b.graph_service(graph_name).await?;
                checked_revision(svc.storage(), revision).await?;
                let found = svc
                    .storage()
                    .node_by_id(id, revision)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .filter(|n| as_of.is_none_or(|ms| is_visible(n, ms)));
                let mut node =
                    found.ok_or_else(|| Fail::new(404, format!("node {id} not found")))?;
                if revision.is_none()
                    && node.content.is_some()
                    && let Some(file) = svc
                        .storage()
                        .get_memory_by_id(id, None)
                        .await
                        .map_err(|e| fault(Fault::from(e)))?
                    && let Some(usage) = file.frontmatter.get("usage")
                {
                    node.properties.insert("usage".to_owned(), usage.clone());
                }
                Ok(Out::Json(node_json(&node)))
            }
            .await
        }
        "DELETE /v1/graphs/{graph}/nodes/{id}" => {
            async {
                let erase = c.permit::<Erase>()?;
                let id = c.id.ok_or_else(|| Fail::range("node id is required"))?;
                let svc = b.graph_service(graph_name).await?;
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
                let offset = parse_offset_param(c.url.get("offset"))?;
                let svc = b.graph_service(graph_name).await?;
                let st = svc.storage();
                let current_rev = checked_revision(st, revision).await?;
                let fetch = |cap: usize, skip: usize| async move {
                    st.list_edges_filtered(
                        kind_filter,
                        from_filter,
                        to_filter,
                        revision,
                        Some(cap),
                        Some(skip),
                    )
                    .await
                    .map_err(|e| fault(Fault::from(e)))
                };
                let mut edges = match as_of {
                    None => fetch(limit + 1, offset).await?,
                    Some(ms) => {
                        page_as_of(
                            limit,
                            offset,
                            |skip| fetch(MAX_LIST_LIMIT, skip),
                            |e: &Edge| {
                                is_interval_valid_as_of(
                                    e.valid_at.as_deref(),
                                    e.invalid_at.as_deref(),
                                    ms,
                                )
                            },
                        )
                        .await?
                    }
                };
                let has_more = edges.len() > limit;
                edges.truncate(limit);
                let items: Vec<Value> = edges.iter().map(edge_json).collect();
                let mut out = Map::new();
                out.insert("graph".to_owned(), json!(graph_name));
                out.insert(
                    "revision".to_owned(),
                    json!(revision.unwrap_or(current_rev)),
                );
                out.insert("edges".to_owned(), Value::Array(items));
                out.insert("has_more".to_owned(), Value::Bool(has_more));
                if has_more {
                    out.insert(
                        "next_offset".to_owned(),
                        json!(offset.saturating_add(edges.len())),
                    );
                }
                Ok(Out::Json(Value::Object(out)))
            }
            .await
        }
        "GET /v1/graphs/{graph}/edges/{id}" => {
            async {
                let _read = c.permit::<Read>()?;
                let id = c.id.ok_or_else(|| Fail::range("edge id is required"))?;
                let revision = parse_revision_param(c.url.get("revision"))?;
                let as_of = parse_as_of_param(c.url.get("as_of"))?;
                let svc = b.graph_service(graph_name).await?;
                checked_revision(svc.storage(), revision).await?;
                let found = svc
                    .storage()
                    .edge_by_id(id, revision)
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .filter(|e| {
                        as_of.is_none_or(|ms| {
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
        "POST /v1/graphs/{graph}/apply" => {
            async {
                let write = c.permit::<Write>()?;
                let lifecycle = c.permit::<Lifecycle>().ok();
                let req = parse_apply_request(c.body)?;
                let svc = b.graph_service(graph_name).await?;
                let outcome = svc
                    .apply_request(
                        Some(write),
                        lifecycle,
                        &req,
                        request_hash(c.asked).as_deref(),
                    )
                    .await
                    .map_err(fault)?;
                outcome_json(svc.storage(), &outcome).await.map(Out::Json)
            }
            .await
        }
        "GET /v1/graphs/{graph}/schema" | "GET /v1/graphs/{graph}/ontology" => {
            async {
                let _read = c.permit::<Read>()?;
                b.ensure_graph_ontology_ready(graph_name).await?;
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
                            Fail::new(500, format!("invalid schema graph name: {}", r.graph))
                        })?;
                        let _ont_read = c.access.permit::<Read>(&ont_graph)?;
                        if let Some(req_rev) = revision
                            && req_rev != r.revision
                        {
                            return Err(Fail::range(format!(
                                "graph {graph_name} is pinned to schema revision {}, cannot export revision {req_rev}",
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
                        ..OntologyDocument::default()
                    },
                };
                let val = serde_json::to_value(&doc)
                    .map_err(|e| Fail::other(format!("serialize schema: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        "PUT /v1/graphs/{graph}/schema" | "PUT /v1/graphs/{graph}/ontology" => {
            async {
                let _admin = c.permit::<OntologyAdmin>()?;
                let ontology = parse_bind_ontology(c.body)?;
                if matches!(ontology, CreateGraphOntology::Default) {
                    b.ensure_ontology_ready().await?;
                }
                if let CreateGraphOntology::Ref {
                    graph: ref ont_name,
                    ..
                } = ontology
                {
                    let ont_graph = GraphName::parse(ont_name).ok_or_else(|| {
                        Fail::range(format!("invalid schema graph name: {ont_name}"))
                    })?;
                    let _ont_read = c.access.permit::<Read>(&ont_graph)?;
                }
                let updated = b
                    .graphs
                    .bind_ontology(graph_name, ontology)
                    .await
                    .map_err(fault)?;
                let svc = b.graph_service(graph_name).await?;
                let rev = svc
                    .storage()
                    .graph_revision()
                    .await
                    .map_err(|e| fault(Fault::from(e)))?
                    .unwrap_or(0);
                Ok(Out::Json(graph_json(&updated, Some(rev))))
            }
            .await
        }
        "POST /v1/graphs/{graph}/schema/import" | "POST /v1/graphs/{graph}/ontology/import" => {
            async {
                let admin = c.permit::<OntologyAdmin>()?;
                let doc = parse_ontology_import(c)?;
                let outcome = b
                    .graphs
                    .import_ontology_as_admin(graph_name, &doc, admin)
                    .await
                    .map_err(fault)?;
                let val = serde_json::to_value(&outcome)
                    .map_err(|e| Fail::other(format!("serialize schema import outcome: {e}")))?;
                Ok(Out::Json(val))
            }
            .await
        }
        _ => return None,
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_limit_and_offset_enforce_schema_bounds() {
        assert_eq!(parse_limit_param(None).ok(), Some(DEFAULT_LIST_LIMIT));
        assert_eq!(parse_limit_param(Some("1")).ok(), Some(1));
        assert_eq!(parse_limit_param(Some("1000")).ok(), Some(1000));
        assert!(parse_limit_param(Some("0")).is_err());
        assert!(parse_limit_param(Some("1001")).is_err());

        assert_eq!(parse_offset_param(None).ok(), Some(0));
        assert_eq!(parse_offset_param(Some("1000000")).ok(), Some(1_000_000));
        assert!(parse_offset_param(Some("1000001")).is_err());
    }

    #[test]
    fn parse_batch_write_accepts_object_and_tuple_relations_and_retraction_reason() {
        let val = json!({
            "op": "write",
            "content": "Alice works at Acme.",
            "category": "fact",
            "entity_ref": "person:alice",
            "retraction_reason": "updated role",
            "relations": [
                {"label": "works_at", "target": "company:acme"},
                {"type": "cofounder_of", "target": "company:acme"},
                ["advises", "company:beta"]
            ]
        });
        let BatchOp::Write(w) = parse_batch_op(&val, 0).unwrap_or_else(|e| panic!("{e:?}")) else {
            panic!("expected Write");
        };
        assert_eq!(w.retraction_reason.as_deref(), Some("updated role"));
        assert_eq!(
            w.relations,
            vec![
                ("works_at".to_owned(), "company:acme".to_owned()),
                ("cofounder_of".to_owned(), "company:acme".to_owned()),
                ("advises".to_owned(), "company:beta".to_owned()),
            ]
        );

        let bad_tuple = json!({
            "op": "write",
            "content": "Bad tuple",
            "category": "fact",
            "relations": [["only_one"]]
        });
        assert!(parse_batch_op(&bad_tuple, 0).is_err());
    }

    #[test]
    fn parse_batch_op_supports_lossless_write_and_node_edge_conditions() {
        let write_val = json!({
            "op": "write",
            "content": "Pinned fact",
            "type": "fact",
            "pinned": true,
            "invalid_at": "2027-01-01T00:00:00.000Z",
            "recorded_at": "2026-01-01T00:00:00.000Z",
            "provenance": {"agent": "claude-code", "source": "observe"},
            "properties": {"custom_a": 1},
            "extra_properties": {"custom_b": "two"}
        });
        let BatchOp::Write(w) = parse_batch_op(&write_val, 0).unwrap_or_else(|e| panic!("{e:?}"))
        else {
            panic!("expected Write");
        };
        assert_eq!(w.category, "fact");
        assert_eq!(w.pinned, Some(true));
        assert_eq!(w.invalid_at.as_deref(), Some("2027-01-01T00:00:00.000Z"));
        assert_eq!(w.recorded_at.as_deref(), Some("2026-01-01T00:00:00.000Z"));
        assert_eq!(
            w.provenance.get("agent").and_then(Value::as_str),
            Some("claude-code")
        );
        assert_eq!(w.extra_properties.get("custom_a"), Some(&json!(1)));
        assert_eq!(w.extra_properties.get("custom_b"), Some(&json!("two")));

        let node_by_name = json!({
            "op": "add_node",
            "type": "person",
            "condition": "if_absent_by_name",
            "properties": {"name": "Alice"}
        });
        let BatchOp::AddNode(n) =
            parse_batch_op(&node_by_name, 0).unwrap_or_else(|e| panic!("{e:?}"))
        else {
            panic!("expected AddNode");
        };
        assert_eq!(n.condition, NodeCondition::IfAbsentByName);

        let node_by_fields = json!({
            "op": "add_node",
            "type": "step",
            "condition": {"if_absent_by_fields": ["title", "action"]},
            "properties": {"title": "Build", "action": "cargo build"}
        });
        let BatchOp::AddNode(n2) =
            parse_batch_op(&node_by_fields, 0).unwrap_or_else(|e| panic!("{e:?}"))
        else {
            panic!("expected AddNode");
        };
        assert_eq!(
            n2.condition,
            NodeCondition::IfAbsentByFields {
                fields: vec!["title".to_owned(), "action".to_owned()]
            }
        );

        let edge_if_absent = json!({
            "op": "add_edge",
            "type": "depends_on",
            "from": "a",
            "to": "b",
            "condition": "if_absent"
        });
        let BatchOp::AddEdge(e) =
            parse_batch_op(&edge_if_absent, 0).unwrap_or_else(|e| panic!("{e:?}"))
        else {
            panic!("expected AddEdge");
        };
        assert_eq!(e.condition, EdgeCondition::IfAbsent);

        assert!(
            parse_batch_op(
                &json!({"op": "add_node", "type": "person", "condition": "unknown"}),
                0
            )
            .is_err()
        );
        assert!(
            parse_batch_op(
                &json!({"op": "add_edge", "type": "depends_on", "from": "a", "to": "b", "condition": "unknown"}),
                0
            )
            .is_err()
        );
    }
}
