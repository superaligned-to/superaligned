use crate::core::access::GraphName;
use crate::core::entity_alias::normalize_entity;
use crate::core::json::obj;
use crate::core::redact::without_secrets;
use crate::core::temporal::{iso_instant, parse_instant};
use serde_json::{Map, Value, json};

use super::tools::{
    accepts_arg, core_tools, find_tool, has_graph_arg, is_read_only_tool, need_of, public_tool,
    read_only_tool_message, tools, with_old_args,
};
use super::{Ctx, ErrKind, McpBackend, McpError, McpResult, RouteCall, ServiceCode};

const INVALID_PARAMS: i64 = -32602;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL: i64 = -32603;
const REFUSED: i64 = -32000;
const SECRETS_REMOVED: &str =
    "Passwords, keys or card numbers in this text were removed before it was saved.";
const DEFAULT_CORRECTION_REASON: &str = "corrected by newer memory";
const CORE_LIST_LIMIT: u64 = 20;
const CORE_PLAYBOOK_LIST_MAX_LIMIT: u64 = 200;
const PLAYBOOK_NODE_ONLY_FILTERS: [&str; 13] = [
    "about",
    "session_key",
    "updated_after",
    "where",
    "order_by",
    "order",
    "replaced",
    "offset",
    "revision",
    "as_of",
    "timeout_ms",
    "from",
    "to",
];
const LINKED_LIMIT: usize = 20;
const LINKED_TEXT_CHARS: usize = 300;

pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub const MCP_INSTRUCTIONS: &str = concat!(
    "Superaligned is the user's memory. It lasts between sessions and is shared by all their AI tools.\n",
    "- Memories inside <superaligned-memory> were added for you. Follow the rules and preferences in them, and mention them only when that helps.\n",
    "- Call `recall` with a `query`, and with the repository name as `project`, before unfamiliar work, before an architecture or product decision, or when the added memories look incomplete. Do not call it on routine turns.\n",
    "- Use `search` for exact names, ids and error texts.\n",
    "- Call `correct` as soon as the user corrects something that is saved, or a memory turns out to be wrong.\n",
    "- Call `remember` only for lasting preferences, decisions, rules, and fixes that were hard to find. Do not save routine commands, progress or debug notes.\n",
    "- MCP prompts: `memory-brief`, `capture-decision` and `record-correction`."
);

fn negotiate_protocol_version(params: Option<&Value>) -> &'static str {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str);
    match requested {
        Some(v) => SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .find(|&supported| supported == v)
            .unwrap_or(LATEST_PROTOCOL_VERSION),
        None => LATEST_PROTOCOL_VERSION,
    }
}

fn prompt_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "memory-brief",
            "title": "Project Memory Brief",
            "description": "Look up the rules, decisions and recent memories of a project before you start larger work.",
            "arguments": [
                {
                    "name": "project",
                    "description": "Repository or project name, such as billing",
                    "required": false
                },
                {
                    "name": "focus",
                    "description": "Task or subsystem to focus recall on",
                    "required": false
                }
            ]
        }),
        json!({
            "name": "capture-decision",
            "title": "Capture Durable Decision",
            "description": "Save a decision that was made, with the project it belongs to.",
            "arguments": [
                {
                    "name": "topic",
                    "description": "Short summary of the decision to record",
                    "required": true
                },
                {
                    "name": "project",
                    "description": "Repository or project name",
                    "required": false
                }
            ]
        }),
        json!({
            "name": "record-correction",
            "title": "Record User Correction",
            "description": "Find a memory that is wrong and replace it with `correct`.",
            "arguments": [
                {
                    "name": "old_belief",
                    "description": "What the wrong or outdated memory says",
                    "required": true
                },
                {
                    "name": "new_truth",
                    "description": "What is true now",
                    "required": true
                },
                {
                    "name": "project",
                    "description": "Repository or project name",
                    "required": false
                }
            ]
        }),
    ]
}

fn render_prompt(name: &str, args: &Map<String, Value>) -> Option<(String, String)> {
    let arg_str = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let project = arg_str("project").or_else(|| arg_str("workspace"));
    match name {
        "memory-brief" => {
            let focus = arg_str("focus");
            let mut prompt =
                String::from("Call Superaligned `recall` to orient yourself before starting work.");
            if let Some(p) = project {
                prompt.push_str(&format!(" Pass `project: \"{p}\"`."));
            }
            if let Some(f) = focus {
                prompt.push_str(&format!(" Focus the recall query on: {f}."));
            } else {
                prompt.push_str(
                    " Query for standing rules, architecture invariants, preferences, and recent decisions.",
                );
            }
            prompt.push_str(
                " Summarize only actionable constraints and open decisions; do not restate irrelevant items.",
            );
            Some((
                "Orient session from Superaligned memory before starting work".to_owned(),
                prompt,
            ))
        }
        "capture-decision" => {
            let topic = arg_str("topic")?;
            let mut prompt = format!(
                "First call `search` or `recall` to check if an existing memory already covers \"{topic}\". If it supersedes an earlier decision, use `correct`; otherwise call `remember` with `type: \"decision\"` and a short reason."
            );
            if let Some(p) = project {
                prompt.push_str(&format!(" Pass `project: \"{p}\"`."));
            }
            Some((
                "Capture a durable decision in Superaligned".to_owned(),
                prompt,
            ))
        }
        "record-correction" => {
            let old_belief = arg_str("old_belief")?;
            let new_truth = arg_str("new_truth")?;
            let mut prompt = format!(
                "Call `recall` with \"{old_belief}\" to find the id of the outdated memory. If found, call `correct` with that `id` and the text \"{new_truth}\". If there is no such memory, call `remember` with `type: \"correction\"` and the text \"{new_truth}\"."
            );
            if let Some(p) = project {
                prompt.push_str(&format!(" For a new memory pass `project: \"{p}\"`."));
            }
            Some((
                "Supersede an outdated memory with a user correction".to_owned(),
                prompt,
            ))
        }
        _ => None,
    }
}

fn text(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn reply(id: &Value, result: Value) -> Value {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        ("result", result),
    ])
}

fn fail(id: &Value, code: i64, msg: &str, stable: &str) -> Value {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        (
            "error",
            obj(vec![
                ("code", Value::from(code)),
                ("message", text(msg)),
                ("data", obj(vec![("code", text(stable))])),
            ]),
        ),
    ])
}

#[derive(Clone, Copy)]
enum GraphArg {
    None,
    Required(&'static str),
    Optional(&'static str),
}

#[cfg(test)]
impl GraphArg {
    const fn field(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Required(k) | Self::Optional(k) => Some(k),
        }
    }
}

struct RouteTool {
    name: &'static str,
    key: &'static str,
    graph: GraphArg,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
}

const fn plain_route(
    name: &'static str,
    key: &'static str,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
) -> RouteTool {
    RouteTool {
        name,
        key,
        graph: GraphArg::None,
        id,
        query,
        body,
    }
}

const fn graph_route(
    name: &'static str,
    key: &'static str,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
) -> RouteTool {
    RouteTool {
        name,
        key,
        graph: GraphArg::Required("graph"),
        id,
        query,
        body,
    }
}

const fn opt_graph_route(
    name: &'static str,
    key: &'static str,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
) -> RouteTool {
    RouteTool {
        name,
        key,
        graph: GraphArg::Optional("graph"),
        id,
        query,
        body,
    }
}

const ROUTE_TOOLS: [RouteTool; 14] = [
    opt_graph_route(
        "recall",
        "POST /v1/graphs/{graph}/recalls",
        None,
        &[],
        &[
            "prompt",
            "sessionKey",
            "asOf",
            "limit",
            "withMemories",
            "workspace",
            "principal",
            "agent",
            "strictWorkspace",
            "minRelevance",
            "includeArchived",
            "includeCandidates",
            "includeSource",
            "includeContext",
            "includePlaybooks",
            "channels",
            "contextTags",
            "taskContext",
            "trace",
        ],
    ),
    opt_graph_route(
        "forget",
        "DELETE /v1/graphs/{graph}/nodes/{id}",
        Some("id"),
        &[],
        &[],
    ),
    opt_graph_route(
        "batch",
        "POST /v1/graphs/{graph}/apply",
        None,
        &[],
        &["operations", "idempotency_key", "session_key", "agent"],
    ),
    plain_route("graph_list", "GET /v1/graphs", None, &[], &[]),
    plain_route(
        "graph_create",
        "POST /v1/graphs",
        None,
        &[],
        &["name", "schema"],
    ),
    graph_route("graph_get", "GET /v1/graphs/{graph}", None, &[], &[]),
    graph_route(
        "graph_rename",
        "PATCH /v1/graphs/{graph}",
        None,
        &[],
        &["name", "is_default"],
    ),
    graph_route("graph_delete", "DELETE /v1/graphs/{graph}", None, &[], &[]),
    opt_graph_route(
        "graph_stats",
        "GET /v1/graphs/{graph}/stats",
        None,
        &[],
        &[],
    ),
    opt_graph_route(
        "graph_gc",
        "POST /v1/graphs/{graph}/gc",
        None,
        &[],
        &["dry_run"],
    ),
    opt_graph_route(
        "schema_get",
        "GET /v1/graphs/{graph}/schema",
        None,
        &["revision"],
        &[],
    ),
    opt_graph_route(
        "schema_bind",
        "PUT /v1/graphs/{graph}/schema",
        None,
        &[],
        &["schema"],
    ),
    opt_graph_route(
        "schema_import",
        "POST /v1/graphs/{graph}/schema/import",
        None,
        &[],
        &[
            "name",
            "node_types",
            "edge_types",
            "channels",
            "rules",
            "lifecycle_rules",
            "signals",
        ],
    ),
    opt_graph_route(
        "emit_event",
        "POST /v1/graphs/{graph}/events",
        None,
        &[],
        &[
            "kind",
            "targets",
            "target_id",
            "item_id",
            "agent",
            "session_key",
            "workspace",
            "payload",
        ],
    ),
];

#[cfg(test)]
const COMPOSITE_TOOLS: [&str; 12] = [
    "search",
    "remember",
    "get",
    "list",
    "update",
    "correct",
    "retract",
    "link",
    "neighbors",
    "entity_create",
    "entity_close",
    "playbook_report",
];

fn opt_graph_key(a: &Args<'_>, key: &str) -> Result<Option<String>, McpError> {
    match a.raw(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) if !v.is_empty() => Ok(Some(v.clone())),
        Some(_) => Err(McpError::bad_request(format!(
            "{key} must be a non-empty string"
        ))),
    }
}

fn opt_graph(a: &Args<'_>) -> Result<Option<String>, McpError> {
    opt_graph_key(a, "graph")
}

fn req_non_empty_str(a: &Args<'_>, key: &str) -> Result<String, McpError> {
    a.s(key)
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| McpError::bad_request(format!("{key} must be a non-empty string")))
}

fn opt_non_empty_str(a: &Args<'_>, key: &str) -> Result<Option<String>, McpError> {
    match a.raw(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(v)) if !v.trim().is_empty() => Ok(Some(v.clone())),
        Some(_) => Err(McpError::bad_request(format!(
            "{key} must be a non-empty string"
        ))),
    }
}

fn opt_bool(a: &Args<'_>, key: &str) -> Result<bool, McpError> {
    match a.raw(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(McpError::bad_request(format!("{key} must be a boolean"))),
    }
}

fn query_params(a: &Args<'_>, keys: &[&'static str]) -> Vec<(&'static str, String)> {
    keys.iter()
        .filter_map(|k| {
            a.raw(k).filter(|v| !v.is_null()).map(|v| match v {
                Value::String(s) => (*k, s.clone()),
                other => (*k, other.to_string()),
            })
        })
        .collect()
}

fn copy_present(dst: &mut Map<String, Value>, a: &Args<'_>, keys: &[&str]) {
    for key in keys {
        if let Some(val) = a.raw(key).filter(|v| !v.is_null()) {
            dst.insert((*key).to_owned(), val.clone());
        }
    }
}

fn apply_body(
    ops: Vec<Value>,
    idempotency_key: Option<String>,
    session_key: Option<String>,
) -> Value {
    let mut body = Map::new();
    body.insert("operations".to_owned(), Value::Array(ops));
    if let Some(idem) = idempotency_key {
        body.insert("idempotency_key".to_owned(), Value::String(idem));
    }
    if let Some(sess) = session_key {
        body.insert("session_key".to_owned(), Value::String(sess));
    }
    Value::Object(body)
}

fn apply_call(graph: Option<&str>, body: Value) -> RouteCall<'_> {
    RouteCall {
        key: "POST /v1/graphs/{graph}/apply",
        graph,
        id: None,
        query: Vec::new(),
        body,
    }
}

async fn apply_ops<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    graph: Option<&str>,
    ops: Vec<Value>,
    idempotency_key: Option<String>,
    session_key: Option<String>,
) -> McpResult {
    let body = apply_body(ops, idempotency_key, session_key);
    backend.route(principal, &apply_call(graph, body)).await
}

async fn run_route<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    tool: &RouteTool,
    a: &Args<'_>,
) -> McpResult {
    let graph = match tool.graph {
        GraphArg::None => None,
        GraphArg::Required(k) => Some(
            a.s(k)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::bad_request(format!("{k} must be a non-empty string")))?,
        ),
        GraphArg::Optional(k) => opt_graph_key(a, k)?,
    };
    let id = match tool.id {
        None => None,
        Some(k) => Some(req_non_empty_str(a, k)?),
    };
    let query = query_params(a, tool.query);
    let mut body: Map<String, Value> = tool
        .body
        .iter()
        .filter_map(|k| a.raw(k).map(|v| ((*k).to_owned(), v.clone())))
        .collect();
    if tool.body.contains(&"schema")
        && let Some(v) = a.raw("ontology")
    {
        body.insert("ontology".to_owned(), v.clone());
    }
    if tool.name == "recall" && !body.get("taskContext").is_some_and(|v| !v.is_null()) {
        body.insert("taskContext".to_owned(), text("use"));
    }
    if tool.name == "recall" && body.get("trace") == Some(&Value::Bool(true)) {
        body.insert("fullTrace".to_owned(), Value::Bool(true));
    }
    let body = Value::Object(body);
    backend
        .route(
            principal,
            &RouteCall {
                key: tool.key,
                graph: graph.as_deref(),
                id: id.as_deref(),
                query,
                body,
            },
        )
        .await
}

async fn run_search<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let query = req_non_empty_str(a, "query")?;
    let session_key = opt_non_empty_str(a, "session_key")?;
    let workspace = opt_non_empty_str(a, "workspace")?;
    let task_context = opt_bool(a, "task_context")?;
    let mut body = Map::new();
    body.insert("text".to_owned(), Value::String(query));
    if let Some(sk) = session_key {
        body.insert("sessionKey".to_owned(), Value::String(sk));
    }
    if let Some(ws) = workspace {
        body.insert("workspace".to_owned(), Value::String(ws));
    }
    if task_context {
        body.insert("taskContext".to_owned(), text("use"));
    }
    copy_present(
        &mut body,
        a,
        &["limit", "offset", "revision", "as_of", "timeout_ms"],
    );
    backend
        .route(
            principal,
            &RouteCall {
                key: "POST /v1/graphs/{graph}/search/lexical",
                graph: graph.as_deref(),
                id: None,
                query: Vec::new(),
                body: Value::Object(body),
            },
        )
        .await
}

async fn run_remember<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let content = req_non_empty_str(a, "content")?;
    let category = opt_non_empty_str(a, "type")?.unwrap_or_else(|| "fact".to_owned());
    let about = opt_non_empty_str(a, "about")?;
    let workspace = opt_non_empty_str(a, "workspace")?;
    let subject = opt_non_empty_str(a, "subject")?;
    let valid_at = opt_non_empty_str(a, "valid_at")?;
    let observed_at = opt_non_empty_str(a, "observed_at")?;
    let session_key = opt_non_empty_str(a, "session_key")?;
    let document_ref = opt_non_empty_str(a, "document_ref")?;
    let chunk_hash = opt_non_empty_str(a, "chunk_hash")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;
    let supersede = opt_bool(a, "supersede_by_key")?;
    let if_absent = opt_bool(a, "if_absent")?;
    if supersede && if_absent {
        return Err(McpError::bad_request(
            "supersede_by_key cannot be combined with if_absent",
        ));
    }

    let mut relations: Vec<(String, String)> = Vec::new();
    if let Some(raw_rels) = a.raw("relations").filter(|v| !v.is_null()) {
        let arr = raw_rels
            .as_array()
            .ok_or_else(|| McpError::bad_request("relations must be an array"))?;
        for (idx, item) in arr.iter().enumerate() {
            let obj = item.as_object().ok_or_else(|| {
                McpError::bad_request(format!("relations[{idx}] must be an object"))
            })?;
            let rel_type = obj
                .get("type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    McpError::bad_request(format!(
                        "relations[{idx}].type must be a non-empty string"
                    ))
                })?;
            let target = obj
                .get("target")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    McpError::bad_request(format!(
                        "relations[{idx}].target must be a non-empty string"
                    ))
                })?;
            relations.push((rel_type.to_owned(), target.to_owned()));
        }
    }

    let mut op = Map::new();
    op.insert("op".to_owned(), text("write"));
    if !relations.is_empty() {
        op.insert("ref_id".to_owned(), text("m1"));
    }
    op.insert("content".to_owned(), Value::String(content));
    let procedure = category.eq_ignore_ascii_case("procedure");
    op.insert("category".to_owned(), Value::String(category));
    if let Some(entity) = about {
        op.insert("entity_ref".to_owned(), Value::String(entity));
    }
    if let Some(ws) = workspace {
        op.insert("workspace".to_owned(), Value::String(ws));
    }
    if let Some(sub) = subject {
        op.insert("subject".to_owned(), Value::String(sub));
    }
    if let Some(v) = valid_at {
        op.insert("valid_at".to_owned(), Value::String(v));
    }
    if let Some(v) = observed_at {
        op.insert("observed_at".to_owned(), Value::String(v));
    }
    if let Some(ref s) = session_key {
        op.insert("session_key".to_owned(), Value::String(s.clone()));
    }
    if let Some(v) = document_ref {
        op.insert("document_ref".to_owned(), Value::String(v));
    }
    if let Some(v) = chunk_hash {
        op.insert("chunk_hash".to_owned(), Value::String(v));
    }
    if let Some(attrs) = a.raw("attrs").filter(|v| !v.is_null()) {
        if !attrs.is_object() {
            return Err(McpError::bad_request("attrs must be an object"));
        }
        op.insert("structured_attributes".to_owned(), attrs.clone());
    }
    copy_present(
        &mut op,
        a,
        &[
            "tags",
            "confidence",
            "sources",
            "links",
            "origin",
            "status",
            "scope",
            "derived_from",
            "supersedes",
        ],
    );
    if procedure && !op.contains_key("origin") && !op.contains_key("status") {
        op.insert("origin".to_owned(), text("explicit"));
    }
    if supersede {
        op.insert("condition".to_owned(), text("supersede_by_key"));
    } else if if_absent {
        op.insert("condition".to_owned(), text("if_absent_by_hash"));
    }

    let mut ops = Vec::with_capacity(1 + relations.len());
    ops.push(Value::Object(op));
    for (rel_type, target) in relations {
        ops.push(json!({
            "op": "add_edge",
            "type": rel_type,
            "from": "m1",
            "to": target,
        }));
    }
    apply_ops(
        backend,
        principal,
        graph.as_deref(),
        ops,
        idempotency_key,
        session_key,
    )
    .await
}

async fn run_get<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let id = req_non_empty_str(a, "id")?;
    let kind = opt_non_empty_str(a, "kind")?;
    let key = match kind.as_deref() {
        None | Some("node") => "GET /v1/graphs/{graph}/nodes/{id}",
        Some("edge") => "GET /v1/graphs/{graph}/edges/{id}",
        Some(other) => {
            return Err(McpError::bad_request(format!(
                "kind must be \"node\" or \"edge\", got {other:?}"
            )));
        }
    };
    let at = query_params(a, &["revision", "as_of"]);
    let mut out = read_route(
        backend,
        principal,
        key,
        graph.as_deref(),
        Some(&id),
        at.clone(),
    )
    .await?;
    if principal.core && kind.as_deref() != Some("edge") {
        let (linked, more) = linked_to(backend, principal, graph.as_deref(), &id, &at).await?;
        if let Value::Object(fields) = &mut out {
            fields.insert("linked".to_owned(), Value::Array(linked));
            if more {
                fields.insert("more_linked".to_owned(), Value::Bool(true));
            }
        }
    }
    Ok(out)
}

async fn read_route<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    key: &'static str,
    graph: Option<&str>,
    id: Option<&str>,
    query: Vec<(&'static str, String)>,
) -> McpResult {
    backend
        .route(
            principal,
            &RouteCall {
                key,
                graph,
                id,
                query,
                body: Value::Object(Map::new()),
            },
        )
        .await
}

fn short_text(node: &Value) -> Option<String> {
    ["/content", "/properties/name", "/properties/title"]
        .iter()
        .find_map(|path| node.pointer(path).and_then(Value::as_str))
        .map(|s| s.chars().take(LINKED_TEXT_CHARS).collect())
}

async fn linked_to<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    graph: Option<&str>,
    id: &str,
    at: &[(&'static str, String)],
) -> Result<(Vec<Value>, bool), McpError> {
    let mut linked = Vec::new();
    let mut more = false;
    for (here, there) in [("from", "to"), ("to", "from")] {
        let mut query = at.to_vec();
        query.push((here, id.to_owned()));
        query.push(("limit", LINKED_LIMIT.to_string()));
        let page = read_route(
            backend,
            principal,
            "GET /v1/graphs/{graph}/edges",
            graph,
            None,
            query,
        )
        .await?;
        more |= page.get("has_more") == Some(&Value::Bool(true));
        for edge in page
            .get("edges")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(other) = edge.get(there).and_then(Value::as_str) else {
                continue;
            };
            let node = match read_route(
                backend,
                principal,
                "GET /v1/graphs/{graph}/nodes/{id}",
                graph,
                Some(other),
                at.to_vec(),
            )
            .await
            {
                Ok(node) => node,
                Err(e) if e.kind == ErrKind::Service(ServiceCode::NotFound) => continue,
                Err(e) => return Err(e),
            };
            linked.push(json!({
                "link": edge.get("type"),
                there: other,
                "type": node.get("type"),
                "text": short_text(&node),
            }));
        }
    }
    Ok((linked, more))
}

fn project_core_playbook(item: &Value) -> Value {
    let success = item
        .get("successCount")
        .or_else(|| item.get("success_count"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let failure = item
        .get("failureCount")
        .or_else(|| item.get("failure_count"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let project = item
        .get("workspace")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "id": item.get("id").cloned().unwrap_or(Value::Null),
        "name": item.get("name").cloned().unwrap_or(Value::Null),
        "project": project,
        "intent": item.get("intent").cloned().unwrap_or(Value::Null),
        "runs": success.saturating_add(failure),
    })
}

async fn run_core_playbook_list<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    graph: Option<&str>,
    a: &Args<'_>,
) -> McpResult {
    let limit = match a.raw("limit") {
        None | Some(Value::Null) => CORE_LIST_LIMIT,
        Some(v) => v
            .as_u64()
            .filter(|&n| n >= 1)
            .ok_or_else(|| McpError::bad_request("limit must be a positive integer"))?
            .min(CORE_PLAYBOOK_LIST_MAX_LIMIT),
    };
    let mut query = vec![
        ("lifecycle", "active".to_owned()),
        ("limit", limit.to_string()),
    ];
    if let Some(ws) = opt_non_empty_str(a, "workspace")? {
        query.push(("workspace", ws));
    }
    let resp = read_route(
        backend,
        principal,
        "GET /v1/internal/graphs/{graph}/playbooks",
        graph,
        None,
        query,
    )
    .await?;
    let playbooks = resp
        .get("playbooks")
        .and_then(Value::as_array)
        .map(|items| items.iter().map(project_core_playbook).collect())
        .unwrap_or_else(Vec::new);
    Ok(json!({ "playbooks": playbooks }))
}

async fn run_list<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let kind = opt_non_empty_str(a, "kind")?;
    if principal.core
        && kind.is_none()
        && opt_non_empty_str(a, "type")?.is_some_and(|t| t.eq_ignore_ascii_case("playbook"))
        && PLAYBOOK_NODE_ONLY_FILTERS
            .iter()
            .all(|k| a.raw(k).is_none_or(Value::is_null))
    {
        return run_core_playbook_list(backend, principal, graph.as_deref(), a).await;
    }
    match kind.as_deref() {
        Some("edges") => {
            for disallowed in [
                "about",
                "workspace",
                "session_key",
                "updated_after",
                "where",
                "order_by",
                "order",
                "replaced",
                "timeout_ms",
            ] {
                if a.raw(disallowed).is_some_and(|v| !v.is_null()) {
                    return Err(McpError::bad_request(format!(
                        "{disallowed} is only supported when kind is \"nodes\""
                    )));
                }
            }
            let query = query_params(
                a,
                &["type", "from", "to", "revision", "as_of", "limit", "offset"],
            );
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "GET /v1/graphs/{graph}/edges",
                        graph: graph.as_deref(),
                        id: None,
                        query,
                        body: Value::Object(Map::new()),
                    },
                )
                .await
        }
        None | Some("nodes") => {
            for disallowed in ["from", "to"] {
                if a.raw(disallowed).is_some_and(|v| !v.is_null()) {
                    return Err(McpError::bad_request(format!(
                        "{disallowed} is only supported when kind is \"edges\""
                    )));
                }
            }
            let mut where_map = match a.raw("where") {
                None | Some(Value::Null) => Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => return Err(McpError::bad_request("where must be an object")),
            };
            if let Some(about) = opt_non_empty_str(a, "about")? {
                if where_map.contains_key("entityRef") {
                    return Err(McpError::bad_request(
                        "cannot specify both about and where.entityRef",
                    ));
                }
                where_map.insert(
                    "entityRef".to_owned(),
                    Value::String(normalize_entity(&about)),
                );
            }
            if let Some(ws) = opt_non_empty_str(a, "workspace")? {
                if where_map.contains_key("workspace") {
                    return Err(McpError::bad_request(
                        "cannot specify both workspace and where.workspace",
                    ));
                }
                where_map.insert("workspace".to_owned(), Value::String(ws));
            }
            if let Some(session_key) = opt_non_empty_str(a, "session_key")? {
                if where_map.contains_key("threadId") {
                    return Err(McpError::bad_request(
                        "cannot specify both session_key and where.threadId",
                    ));
                }
                where_map.insert("threadId".to_owned(), Value::String(session_key));
            }
            if let Some(updated_after) = opt_non_empty_str(a, "updated_after")? {
                if where_map.contains_key("updated") {
                    return Err(McpError::bad_request(
                        "cannot specify both updated_after and where.updated",
                    ));
                }
                let normalized = parse_instant(&updated_after)
                    .and_then(iso_instant)
                    .ok_or_else(|| {
                        McpError::bad_request(format!(
                            "updated_after must be a parseable ISO 8601 timestamp, got {updated_after:?}"
                        ))
                    })?;
                where_map.insert("updated".to_owned(), json!({ "$gt": normalized }));
            }
            let mut body = Map::new();
            if principal.core && kind.is_none() {
                where_map
                    .entry("contentHash")
                    .or_insert_with(|| json!({ "$exists": true }));
                if a.raw("order_by").is_none_or(Value::is_null) {
                    body.insert("order_by".to_owned(), text("created"));
                    body.insert("order".to_owned(), text("desc"));
                }
                body.insert("limit".to_owned(), Value::from(CORE_LIST_LIMIT));
            }
            copy_present(
                &mut body,
                a,
                &[
                    "type",
                    "order_by",
                    "order",
                    "replaced",
                    "limit",
                    "offset",
                    "revision",
                    "as_of",
                    "timeout_ms",
                ],
            );
            if !where_map.is_empty() {
                body.insert("where".to_owned(), Value::Object(where_map));
            }
            backend
                .route(
                    principal,
                    &RouteCall {
                        key: "POST /v1/graphs/{graph}/query",
                        graph: graph.as_deref(),
                        id: None,
                        query: Vec::new(),
                        body: Value::Object(body),
                    },
                )
                .await
        }
        Some(other) => Err(McpError::bad_request(format!(
            "kind must be \"nodes\" or \"edges\", got {other:?}"
        ))),
    }
}

async fn run_update<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let id = req_non_empty_str(a, "id")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;
    let attrs = a.raw("attrs").filter(|v| !v.is_null());
    let links = a.raw("links").filter(|v| !v.is_null());
    let lc_status = opt_non_empty_str(a, "status")?;
    let lc_origin = opt_non_empty_str(a, "origin")?;
    let corroborate_session = opt_non_empty_str(a, "corroborate_session")?;
    let confirm = opt_bool(a, "confirm")?;
    let node_type = opt_non_empty_str(a, "type")?;
    let properties = a.raw("properties").filter(|v| !v.is_null());
    let valid_at = opt_non_empty_str(a, "valid_at")?;
    let invalid_at = opt_non_empty_str(a, "invalid_at")?;

    let has_entity =
        node_type.is_some() || properties.is_some() || valid_at.is_some() || invalid_at.is_some();
    let has_lifecycle =
        lc_status.is_some() || lc_origin.is_some() || corroborate_session.is_some() || confirm;
    let has_memory = attrs.is_some() || links.is_some() || has_lifecycle;
    if has_entity && has_memory {
        return Err(McpError::bad_request(
            "cannot combine entity replacement (type/properties) with memory updates (attrs/links/lifecycle)",
        ));
    }

    let mut ops = Vec::new();
    if has_entity {
        let ty = node_type.ok_or_else(|| {
            McpError::bad_request("type is required when replacing entity properties")
        })?;
        if properties.is_some_and(|p| !p.is_object()) {
            return Err(McpError::bad_request("properties must be an object"));
        }
        let mut op = Map::new();
        op.insert("op".to_owned(), text("set_node"));
        op.insert("id".to_owned(), Value::String(id.clone()));
        op.insert("type".to_owned(), Value::String(ty));
        let mut left_out = Vec::new();
        for (k, given) in [
            ("properties", properties.cloned()),
            ("valid_at", valid_at.map(Value::String)),
            ("invalid_at", invalid_at.map(Value::String)),
        ] {
            match given {
                Some(v) => {
                    op.insert(k.to_owned(), v);
                }
                None => left_out.push(k),
            }
        }
        let graph = graph.as_deref();
        let body = |op| apply_body(vec![Value::Object(op)], idempotency_key.clone(), None);
        let mut asked = body(op.clone());
        if !left_out.is_empty() {
            asked["left_out"] = json!(left_out);
            if let Some(answer) = backend.answered(principal, graph, &asked).await? {
                return Ok(answer);
            }
            let key = "GET /v1/graphs/{graph}/nodes/{id}";
            let cur = read_route(backend, principal, key, graph, Some(&id), Vec::new()).await?;
            for k in left_out {
                if let Some(v) = cur.get(k).filter(|v| !v.is_null()) {
                    op.insert(k.to_owned(), v.clone());
                }
            }
        }
        return backend
            .route_asked(principal, &apply_call(graph, body(op)), &asked)
            .await;
    } else {
        if let Some(patch) = attrs {
            let map = patch
                .as_object()
                .ok_or_else(|| McpError::bad_request("attrs must be an object"))?;
            if map.is_empty() {
                return Err(McpError::bad_request("attrs must not be empty"));
            }
            ops.push(json!({
                "op": "update_attributes",
                "target_id": id,
                "patch": patch,
            }));
        }
        if let Some(link_items) = links {
            let arr = link_items
                .as_array()
                .ok_or_else(|| McpError::bad_request("links must be an array"))?;
            if arr.is_empty() {
                return Err(McpError::bad_request("links must not be empty"));
            }
            ops.push(json!({
                "op": "add_links",
                "target_id": id,
                "links": link_items,
            }));
        }
        if has_lifecycle {
            let mut lc = Map::new();
            lc.insert("op".to_owned(), text("update_lifecycle"));
            lc.insert("target_id".to_owned(), Value::String(id.clone()));
            if let Some(s) = lc_status {
                lc.insert("status".to_owned(), Value::String(s));
            }
            if let Some(o) = lc_origin {
                lc.insert("origin".to_owned(), Value::String(o));
            }
            if let Some(cs) = corroborate_session {
                lc.insert("corroborate_session".to_owned(), Value::String(cs));
            }
            if confirm {
                lc.insert("confirm".to_owned(), Value::Bool(true));
            }
            ops.push(Value::Object(lc));
        }
    }
    if ops.is_empty() {
        return Err(McpError::bad_request(
            "update requires at least one of attrs, links, status, confirm, corroborate_session, or properties",
        ));
    }
    apply_ops(
        backend,
        principal,
        graph.as_deref(),
        ops,
        idempotency_key,
        None,
    )
    .await
}

async fn memory_type<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    graph: Option<&str>,
    id: &str,
) -> Result<Option<String>, McpError> {
    let key = "GET /v1/graphs/{graph}/nodes/{id}";
    match read_route(backend, principal, key, graph, Some(id), Vec::new()).await {
        Ok(node) => Ok(node
            .pointer("/properties/contentHash")
            .and(node.get("type"))
            .and_then(Value::as_str)
            .filter(|t| *t != "turn")
            .map(str::to_owned)),
        Err(e)
            if matches!(
                e.kind,
                ErrKind::Service(ServiceCode::NotFound | ServiceCode::Forbidden)
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

async fn run_correct<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let old_id = req_non_empty_str(a, "id")?;
    let content = req_non_empty_str(a, "content")?;
    let given = opt_non_empty_str(a, "type")?;
    let about = opt_non_empty_str(a, "about")?;
    let workspace = opt_non_empty_str(a, "workspace")?;
    let reason =
        opt_non_empty_str(a, "reason")?.unwrap_or_else(|| DEFAULT_CORRECTION_REASON.to_owned());
    let keep_old = opt_bool(a, "keep_old")?;
    let session_key = opt_non_empty_str(a, "session_key")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;
    let mut write_op = Map::new();
    write_op.insert("op".to_owned(), text("write"));
    write_op.insert("ref_id".to_owned(), text("c1"));
    write_op.insert("content".to_owned(), Value::String(content));
    let same_type = given.is_none() && !keep_old;
    if !same_type {
        let category = given.unwrap_or_else(|| "correction".to_owned());
        write_op.insert("category".to_owned(), Value::String(category));
    }
    write_op.insert("origin".to_owned(), text("explicit"));
    write_op.insert("status".to_owned(), text("active"));
    if let Some(entity) = about {
        write_op.insert("entity_ref".to_owned(), Value::String(entity));
    }
    if let Some(ws) = workspace {
        write_op.insert("workspace".to_owned(), Value::String(ws));
    }
    if let Some(scope) = opt_non_empty_str(a, "scope")? {
        write_op.insert("scope".to_owned(), Value::String(scope));
    }
    if let Some(ref sess) = session_key {
        write_op.insert("session_key".to_owned(), Value::String(sess.clone()));
    }
    if let Some(attrs) = a.raw("attrs").filter(|v| !v.is_null()) {
        if !attrs.is_object() {
            return Err(McpError::bad_request("attrs must be an object"));
        }
        write_op.insert("structured_attributes".to_owned(), attrs.clone());
    }
    copy_present(&mut write_op, a, &["tags"]);
    if !keep_old {
        write_op.insert("supersedes".to_owned(), json!([old_id]));
        write_op.insert("supersession_cause".to_owned(), text("correction"));
        write_op.insert("retraction_reason".to_owned(), Value::String(reason));
    }

    let graph = graph.as_deref();
    let body = |write_op| {
        let corrects = json!({
            "op": "add_edge",
            "type": "corrects",
            "from": "c1",
            "to": old_id,
        });
        apply_body(
            vec![Value::Object(write_op), corrects],
            idempotency_key.clone(),
            session_key.clone(),
        )
    };
    let asked = body(write_op.clone());
    if same_type {
        if let Some(answer) = backend.answered(principal, graph, &asked).await? {
            return Ok(answer);
        }
        let category = memory_type(backend, principal, graph, &old_id)
            .await?
            .unwrap_or_else(|| "correction".to_owned());
        write_op.insert("category".to_owned(), Value::String(category));
    }
    backend
        .route_asked(principal, &apply_call(graph, body(write_op)), &asked)
        .await
}

async fn run_retract<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let id = req_non_empty_str(a, "id")?;
    let cause = opt_non_empty_str(a, "cause")?;
    let reason = opt_non_empty_str(a, "reason")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;

    let mut op = Map::new();
    op.insert("op".to_owned(), text("retract"));
    op.insert("target_id".to_owned(), Value::String(id));
    if let Some(c) = cause {
        op.insert("cause".to_owned(), Value::String(c));
    }
    if let Some(r) = reason {
        op.insert("reason".to_owned(), Value::String(r));
    }
    apply_ops(
        backend,
        principal,
        graph.as_deref(),
        vec![Value::Object(op)],
        idempotency_key,
        None,
    )
    .await
}

async fn run_link<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let from = req_non_empty_str(a, "from")?;
    let edge_type = req_non_empty_str(a, "type")?;
    let to = req_non_empty_str(a, "to")?;
    let valid_at = opt_non_empty_str(a, "valid_at")?;
    let invalid_at = opt_non_empty_str(a, "invalid_at")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;

    let mut op = Map::new();
    op.insert("op".to_owned(), text("add_edge"));
    op.insert("type".to_owned(), Value::String(edge_type));
    op.insert("from".to_owned(), Value::String(from));
    op.insert("to".to_owned(), Value::String(to));
    if let Some(props) = a.raw("properties").filter(|v| !v.is_null()) {
        if !props.is_object() {
            return Err(McpError::bad_request("properties must be an object"));
        }
        op.insert("properties".to_owned(), props.clone());
    }
    if let Some(v) = valid_at {
        op.insert("valid_at".to_owned(), Value::String(v));
    }
    if let Some(v) = invalid_at {
        op.insert("invalid_at".to_owned(), Value::String(v));
    }
    apply_ops(
        backend,
        principal,
        graph.as_deref(),
        vec![Value::Object(op)],
        idempotency_key,
        None,
    )
    .await
}

async fn run_neighbors<B: McpBackend>(backend: &B, principal: &Ctx<'_>, a: &Args<'_>) -> McpResult {
    let graph = opt_graph(a)?;
    let id = a.raw("id").filter(|v| !v.is_null());
    let seeds = a.raw("seeds").filter(|v| !v.is_null());
    let resolved_seeds = match (id, seeds) {
        (Some(_), Some(_)) => {
            return Err(McpError::bad_request("pass either id or seeds, not both"));
        }
        (None, None) => {
            return Err(McpError::bad_request("neighbors requires id or seeds"));
        }
        (Some(v), None) => {
            let s = v
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| McpError::bad_request("id must be a non-empty string"))?;
            Value::Array(vec![Value::String(s.to_owned())])
        }
        (None, Some(v)) => {
            if !v.is_array() {
                return Err(McpError::bad_request("seeds must be an array"));
            }
            v.clone()
        }
    };
    let mut body = Map::new();
    body.insert("seeds".to_owned(), resolved_seeds);
    copy_present(
        &mut body,
        a,
        &[
            "edge_types",
            "edge_weights",
            "direction",
            "max_hops",
            "beam_width",
            "min_score",
            "hop_decay",
            "max_nodes",
            "max_edges",
            "revision",
            "as_of",
        ],
    );
    backend
        .route(
            principal,
            &RouteCall {
                key: "POST /v1/graphs/{graph}/traverse",
                graph: graph.as_deref(),
                id: None,
                query: Vec::new(),
                body: Value::Object(body),
            },
        )
        .await
}

async fn run_entity_create<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let graph = opt_graph(a)?;
    let entity_type = req_non_empty_str(a, "type")?;
    let name = req_non_empty_str(a, "name")?;
    let valid_at = opt_non_empty_str(a, "valid_at")?;
    let invalid_at = opt_non_empty_str(a, "invalid_at")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;

    let mut properties = match a.raw("attrs") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(McpError::bad_request("attrs must be an object")),
    };
    properties.insert("name".to_owned(), Value::String(name));

    let mut op = Map::new();
    op.insert("op".to_owned(), text("add_node"));
    op.insert("ref_id".to_owned(), text("e1"));
    op.insert("type".to_owned(), Value::String(entity_type));
    op.insert("properties".to_owned(), Value::Object(properties));
    if let Some(v) = valid_at {
        op.insert("valid_at".to_owned(), Value::String(v));
    }
    if let Some(v) = invalid_at {
        op.insert("invalid_at".to_owned(), Value::String(v));
    }
    apply_ops(
        backend,
        principal,
        graph.as_deref(),
        vec![Value::Object(op)],
        idempotency_key,
        None,
    )
    .await
}

async fn run_entity_close<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let graph = opt_graph(a)?;
    let id = req_non_empty_str(a, "id")?;
    let idempotency_key = opt_non_empty_str(a, "idempotency_key")?;
    apply_ops(
        backend,
        principal,
        graph.as_deref(),
        vec![json!({ "op": "close_node", "id": id })],
        idempotency_key,
        None,
    )
    .await
}

async fn run_playbook_report<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    a: &Args<'_>,
) -> McpResult {
    let graph = opt_graph(a)?;
    let id = req_non_empty_str(a, "id")?;
    let outcome = req_non_empty_str(a, "outcome")?;
    let mut body = Map::new();
    body.insert("outcome".to_owned(), Value::String(outcome));
    if let Some(agent) = opt_non_empty_str(a, "agent")? {
        body.insert("agent".to_owned(), Value::String(agent));
    }
    if let Some(session_key) = opt_non_empty_str(a, "session_key")? {
        body.insert("sessionKey".to_owned(), Value::String(session_key));
    }
    if let Some(failed_step_id) = opt_non_empty_str(a, "failed_step_id")? {
        body.insert("failedStepId".to_owned(), Value::String(failed_step_id));
    }
    if let Some(note) = opt_non_empty_str(a, "note")? {
        body.insert("note".to_owned(), Value::String(note));
    }
    if let Some(mark_stale) = a.raw("mark_stale").filter(|v| !v.is_null()) {
        let Some(flag) = mark_stale.as_bool() else {
            return Err(McpError::bad_request("mark_stale must be a boolean"));
        };
        body.insert("markStale".to_owned(), Value::Bool(flag));
    }
    let guard_content = opt_non_empty_str(a, "guard_content")?;
    let recovery = opt_non_empty_str(a, "recovery")?;
    if guard_content.is_some() || recovery.is_some() {
        let mut guard = Map::new();
        if let Some(content) = guard_content {
            guard.insert("content".to_owned(), Value::String(content));
        }
        if let Some(rec) = recovery {
            guard.insert("recovery".to_owned(), Value::String(rec));
        }
        body.insert("guard".to_owned(), Value::Object(guard));
    }
    backend
        .route(
            principal,
            &RouteCall {
                key: "POST /v1/internal/graphs/{graph}/playbooks/{id}/report",
                graph: graph.as_deref(),
                id: Some(&id),
                query: Vec::new(),
                body: Value::Object(body),
            },
        )
        .await
}

fn shown(err: &McpError) -> String {
    if err.kind != ErrKind::Internal {
        return err.msg.clone();
    }
    crate::core::log::error(
        "server",
        "tool failed",
        &[("error", Value::String(err.msg.clone()))],
    );
    crate::server::reply::internal_msg()
}

fn error_code(err: &McpError) -> i64 {
    match err.kind {
        ErrKind::Range => INVALID_PARAMS,
        ErrKind::Service(ServiceCode::BadRequest | ServiceCode::CursorInvalid) => INVALID_PARAMS,
        ErrKind::Service(ServiceCode::Forbidden | ServiceCode::RateLimited) => REFUSED,
        ErrKind::Service(_) => INTERNAL,
        ErrKind::Internal => INTERNAL,
    }
}

pub(super) struct Args<'a>(&'a Map<String, Value>);

impl<'a> Args<'a> {
    pub(super) fn raw(&self, key: &str) -> Option<&'a Value> {
        self.0.get(key)
    }

    pub(super) fn s(&self, key: &str) -> Option<String> {
        self.raw(key).and_then(Value::as_str).map(str::to_owned)
    }
}

pub async fn dispatch_mcp<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    id: &Value,
    method: &str,
    params: Option<&Value>,
) -> Value {
    dispatch_mcp_with_read_only(backend, principal, id, method, params, false).await
}

pub async fn dispatch_mcp_with_read_only<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    id: &Value,
    method: &str,
    params: Option<&Value>,
    read_only: bool,
) -> Value {
    if method == "initialize" {
        let negotiated = negotiate_protocol_version(params);
        return reply(
            id,
            obj(vec![
                ("protocolVersion", text(negotiated)),
                (
                    "serverInfo",
                    obj(vec![
                        ("name", text("superaligned")),
                        ("title", text("Superaligned Memory")),
                        ("version", text(env!("CARGO_PKG_VERSION"))),
                        (
                            "description",
                            text("Persistent local-first memory graph for AI coding agents."),
                        ),
                    ]),
                ),
                (
                    "capabilities",
                    obj(vec![("tools", obj(vec![])), ("prompts", obj(vec![]))]),
                ),
                ("instructions", text(MCP_INSTRUCTIONS)),
            ]),
        );
    }
    if method == "ping" {
        return reply(id, obj(vec![]));
    }
    if method == "prompts/list" {
        return reply(
            id,
            obj(vec![("prompts", Value::Array(prompt_definitions()))]),
        );
    }
    if method == "prompts/get" {
        let params_obj = params.and_then(Value::as_object);
        let Some(name) = params_obj
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return fail(
                id,
                INVALID_PARAMS,
                "prompts/get requires a non-empty prompt name",
                "invalid_request",
            );
        };
        let args = params_obj
            .and_then(|p| p.get("arguments"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let Some((description, prompt_text)) = render_prompt(name, &args) else {
            return fail(
                id,
                INVALID_PARAMS,
                &format!("unknown prompt or missing required arguments: {name}"),
                "invalid_request",
            );
        };
        return reply(
            id,
            json!({
                "description": description,
                "messages": [{
                    "role": "user",
                    "content": {
                        "type": "text",
                        "text": prompt_text
                    }
                }]
            }),
        );
    }
    if method == "tools/list" {
        let access = principal.access;
        let requested_graph = match params.and_then(|p| p.get("graph")).filter(|v| !v.is_null()) {
            None => None,
            Some(Value::String(raw)) => match GraphName::parse(raw) {
                Some(parsed) => Some(parsed),
                None => {
                    return fail(
                        id,
                        INVALID_PARAMS,
                        &format!("invalid graph name: {raw}"),
                        "invalid_request",
                    );
                }
            },
            Some(_) => {
                return fail(
                    id,
                    INVALID_PARAMS,
                    "graph must be a non-empty string",
                    "invalid_request",
                );
            }
        };
        let all = if principal.core {
            core_tools()
        } else {
            tools()
        };
        let listed: Vec<Value> = all
            .iter()
            .filter(|tool| {
                if read_only && !is_read_only_tool(tool) {
                    return false;
                }
                let target = if has_graph_arg(tool) {
                    requested_graph.as_ref().unwrap_or(principal.graph)
                } else {
                    principal.graph
                };
                need_of(tool).is_some_and(|need| need.check(access, target).is_ok())
            })
            .map(public_tool)
            .collect();
        return reply(id, obj(vec![("tools", Value::Array(listed))]));
    }
    if method != "tools/call" {
        return fail(
            id,
            METHOD_NOT_FOUND,
            &format!("unknown method: {method}"),
            "not_found",
        );
    }

    let params_obj = params.filter(|p| matches!(p, Value::Object(_)));
    let name = params_obj.and_then(|p| p.get("name"));
    let called = name.and_then(Value::as_str);
    let tool = called.and_then(find_tool);
    let canonical = tool.and_then(|t| t.get("name")).and_then(Value::as_str);
    let (Some(called), Some(tool), Some(canonical)) = (called, tool, canonical) else {
        let shown = match name {
            Some(Value::String(s)) => s.clone(),
            other => other.unwrap_or(&Value::Null).to_string(),
        };
        return fail(
            id,
            INVALID_PARAMS,
            &format!("unknown tool: {shown}"),
            "not_found",
        );
    };
    if read_only && !is_read_only_tool(tool) {
        return fail(id, REFUSED, &read_only_tool_message(called), "forbidden");
    }
    let raw_args = params_obj.and_then(|p| p.get("arguments"));
    if !matches!(raw_args, None | Some(Value::Null) | Some(Value::Object(_))) {
        return fail(
            id,
            INVALID_PARAMS,
            "arguments must be an object",
            "invalid_request",
        );
    }
    let clean = raw_args
        .filter(|_| !is_read_only_tool(tool))
        .and_then(without_secrets);
    let given = clean
        .as_ref()
        .or(raw_args)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let unknown: Vec<&str> = given
        .keys()
        .map(String::as_str)
        .filter(|k| !accepts_arg(tool, k))
        .collect();
    if !unknown.is_empty() {
        let msg = format!("unknown argument(s) for {called}: {}", unknown.join(", "));
        return fail(id, INVALID_PARAMS, &msg, "invalid_request");
    }
    let args = match with_old_args(tool, given) {
        Ok(args) => args,
        Err(msg) => return fail(id, INVALID_PARAMS, &msg, "invalid_request"),
    };

    match run_tool(backend, principal, canonical, &Args(&args)).await {
        Ok(result) => {
            let content = std::iter::once(result.to_string())
                .chain(clean.is_some().then(|| SECRETS_REMOVED.to_owned()))
                .map(|t| obj(vec![("type", text("text")), ("text", Value::String(t))]))
                .collect();
            reply(
                id,
                obj(vec![
                    ("content", Value::Array(content)),
                    ("isError", Value::Bool(false)),
                ]),
            )
        }
        Err(err) => fail(id, error_code(&err), &shown(&err), err.code()),
    }
}

#[cfg(test)]
async fn call_tool<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    name: &str,
    args: &Value,
) -> McpResult {
    let args = args.as_object().cloned().unwrap_or_default();
    run_tool(backend, principal, name, &Args(&args)).await
}

async fn run_tool<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    name: &str,
    a: &Args<'_>,
) -> McpResult {
    match name {
        "search" => run_search(backend, principal, a).await,
        "remember" => run_remember(backend, principal, a).await,
        "get" => run_get(backend, principal, a).await,
        "list" => run_list(backend, principal, a).await,
        "update" => run_update(backend, principal, a).await,
        "correct" => run_correct(backend, principal, a).await,
        "retract" => run_retract(backend, principal, a).await,
        "link" => run_link(backend, principal, a).await,
        "neighbors" => run_neighbors(backend, principal, a).await,
        "entity_create" => run_entity_create(backend, principal, a).await,
        "entity_close" => run_entity_close(backend, principal, a).await,
        "playbook_report" => run_playbook_report(backend, principal, a).await,
        _ => match ROUTE_TOOLS.iter().find(|t| t.name == name) {
            Some(tool) => run_route(backend, principal, tool, a).await,
            None => Err(McpError::bad_request(format!("unknown tool: {name}"))),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::super::tools::known_args;
    use super::*;
    use crate::core::access::{Access, Actor, CatalogScopes, Grants, Scope, Scopes};
    use crate::server::routes::ROUTES;

    struct DummyBackend;
    impl McpBackend for DummyBackend {
        async fn route(&self, _ctx: &Ctx<'_>, _call: &RouteCall<'_>) -> McpResult {
            Ok(Value::Null)
        }
    }

    #[derive(Debug, PartialEq)]
    struct RecordedCall {
        key: String,
        graph: Option<String>,
        id: Option<String>,
        query: Vec<(String, String)>,
        body: Value,
    }

    struct CaptureBackend(Mutex<Vec<RecordedCall>>);

    impl CaptureBackend {
        fn new() -> Self {
            Self(Mutex::new(Vec::new()))
        }

        fn take(&self) -> Vec<RecordedCall> {
            std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    impl McpBackend for CaptureBackend {
        async fn route(&self, _ctx: &Ctx<'_>, call: &RouteCall<'_>) -> McpResult {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(RecordedCall {
                    key: call.key.to_owned(),
                    graph: call.graph.map(str::to_owned),
                    id: call.id.map(str::to_owned),
                    query: call
                        .query
                        .iter()
                        .map(|(k, v)| ((*k).to_owned(), v.clone()))
                        .collect(),
                    body: call.body.clone(),
                });
            Ok(Value::Null)
        }
    }

    #[test]
    fn an_internal_failure_shows_the_fixed_text_and_a_deliberate_one_its_own() {
        let hidden = shown(&McpError::internal("relation \"memories\" does not exist"));
        assert!(hidden.starts_with("internal error"), "{hidden}");
        assert_eq!(
            shown(&McpError::bad_request("limit is too large")),
            "limit is too large"
        );
    }

    #[test]
    fn every_tool_aligns_with_routes_dispatchers_and_schemas() {
        for rt in &ROUTE_TOOLS {
            let route = ROUTES
                .iter()
                .find(|r| r.key == rt.key)
                .unwrap_or_else(|| panic!("missing route for {}: {}", rt.name, rt.key));
            let tool = find_tool(rt.name)
                .unwrap_or_else(|| panic!("missing tools.json entry for {}", rt.name));
            assert_eq!(
                need_of(tool),
                Some(route.need),
                "scope mismatch for {} vs {}",
                rt.name,
                rt.key
            );
            let known = known_args(tool);
            let req: Vec<&str> = tool["inputSchema"]["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            match rt.graph {
                GraphArg::None => assert!(!has_graph_arg(tool), "{}", rt.name),
                GraphArg::Required(k) => {
                    assert!(has_graph_arg(tool), "{}", rt.name);
                    assert!(req.contains(&k), "{} must require {k}", rt.name);
                }
                GraphArg::Optional(k) => {
                    assert!(has_graph_arg(tool), "{}", rt.name);
                    assert!(!req.contains(&k), "{} must not require {k}", rt.name);
                }
            }
            for field in rt
                .graph
                .field()
                .into_iter()
                .chain(rt.id)
                .chain(rt.query.iter().copied())
                .chain(rt.body.iter().copied())
            {
                assert!(
                    known.contains(&field),
                    "tool {} RouteTool field `{field}` missing from tools.json",
                    rt.name
                );
            }
        }
        for name in COMPOSITE_TOOLS {
            let tool = find_tool(name)
                .unwrap_or_else(|| panic!("missing tools.json entry for composite {name}"));
            assert!(
                has_graph_arg(tool),
                "composite tool {name} must accept graph"
            );
            let req: Vec<&str> = tool["inputSchema"]["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            assert!(!req.contains(&"graph"), "{name} graph must be optional");
        }
        for tool in tools() {
            let name = tool["name"].as_str().unwrap_or_default();
            assert!(
                ROUTE_TOOLS.iter().any(|rt| rt.name == name) || COMPOSITE_TOOLS.contains(&name),
                "tool {name} has no dispatcher"
            );
        }
    }

    #[tokio::test]
    async fn tools_list_filters_by_principals_graph_grants() {
        let alpha = GraphName::parse("alpha").unwrap_or_else(|| panic!("alpha"));
        let default = GraphName::default();
        let access = Access {
            actor: Actor {
                principal: "bob".to_owned(),
                token: "tok-alpha".to_owned(),
                on_behalf_of: None,
            },
            grants: Grants::new(
                Scopes::default(),
                vec![(
                    alpha,
                    Scopes::default().with(Scope::Read).with(Scope::Write),
                )],
            ),
            catalog: CatalogScopes::default(),
            delegate: false,
        };
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let list_default =
            dispatch_mcp(&DummyBackend, &ctx, &Value::from(1), "tools/list", None).await;
        let names_default: Vec<&str> = list_default["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(names_default.is_empty(), "{names_default:?}");

        let params_alpha = obj(vec![("graph", text("alpha"))]);
        let list_alpha = dispatch_mcp(
            &DummyBackend,
            &ctx,
            &Value::from(2),
            "tools/list",
            Some(&params_alpha),
        )
        .await;
        let names_alpha: Vec<&str> = list_alpha["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for expected in [
            "recall",
            "search",
            "remember",
            "get",
            "list",
            "update",
            "correct",
            "link",
            "neighbors",
            "entity_create",
            "entity_close",
            "batch",
            "graph_get",
            "graph_stats",
            "schema_get",
        ] {
            assert!(
                names_alpha.contains(&expected),
                "expected {expected} in {names_alpha:?}"
            );
        }
        for hidden in [
            "retract",
            "forget",
            "graph_gc",
            "schema_bind",
            "schema_import",
            "graph_list",
            "graph_create",
            "graph_rename",
            "graph_delete",
            "recall_run",
            "graph_apply",
        ] {
            assert!(
                !names_alpha.contains(&hidden),
                "unexpected {hidden} in {names_alpha:?}"
            );
        }
    }

    #[tokio::test]
    async fn recall_accepts_optional_graph_and_rejects_invalid_graph_and_retired_names() {
        let backend = CaptureBackend::new();
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };

        for args in [
            obj(vec![("prompt", text("hello"))]),
            obj(vec![("prompt", text("hello")), ("graph", Value::Null)]),
            obj(vec![("prompt", text("hello")), ("graph", text("alpha"))]),
            obj(vec![
                ("prompt", text("hello")),
                ("withMemories", Value::Bool(true)),
                ("includeContext", Value::Bool(false)),
                ("minRelevance", Value::from(0.35)),
                ("includeArchived", Value::Bool(true)),
                ("strictWorkspace", Value::Bool(false)),
            ]),
        ] {
            let res = call_tool(&backend, &ctx, "recall", &args).await;
            assert!(res.is_ok(), "{res:?}");
        }

        for bad in [
            obj(vec![("prompt", text("hello")), ("graph", text(""))]),
            obj(vec![("prompt", text("hello")), ("graph", Value::from(42))]),
        ] {
            let Err(err) = call_tool(&backend, &ctx, "recall", &bad).await else {
                panic!("expected invalid_request for {bad}");
            };
            assert_eq!(err.kind, ErrKind::Service(ServiceCode::BadRequest));
        }

        let retired = dispatch_mcp(
            &backend,
            &ctx,
            &Value::from(9),
            "tools/call",
            Some(&json!({"name": "recall_run", "arguments": {"prompt": "hi"}})),
        )
        .await;
        assert_eq!(retired["error"]["code"], INVALID_PARAMS);
        assert_eq!(retired["error"]["data"]["code"], "not_found");

        let calls = backend.take();
        let summary: Vec<(&str, Option<&str>)> = calls
            .iter()
            .map(|c| (c.key.as_str(), c.graph.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("POST /v1/graphs/{graph}/recalls", None),
                ("POST /v1/graphs/{graph}/recalls", None),
                ("POST /v1/graphs/{graph}/recalls", Some("alpha")),
                ("POST /v1/graphs/{graph}/recalls", None),
            ]
        );
    }

    #[tokio::test]
    async fn elemental_composite_tools_compile_to_exact_routes_and_validate_args() {
        let backend = CaptureBackend::new();
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };

        assert!(
            call_tool(
                &backend,
                &ctx,
                "search",
                &json!({"query": "orbit coolify", "limit": 5})
            )
            .await
            .is_ok()
        );
        assert_eq!(
            backend.take(),
            vec![RecordedCall {
                key: "POST /v1/graphs/{graph}/search/lexical".to_owned(),
                graph: None,
                id: None,
                query: Vec::new(),
                body: json!({"text": "orbit coolify", "limit": 5}),
            }]
        );

        assert!(
            call_tool(
                &backend,
                &ctx,
                "remember",
                &json!({
                    "graph": "ops",
                    "content": "Orbit deploys via Coolify.",
                    "type": "decision",
                    "about": "project:orbit",
                    "workspace": "orbit",
                    "tags": ["deploy"],
                    "attrs": {"host": "coolify"},
                    "relations": [{"type": "depends_on", "target": "ent-1"}],
                    "supersede_by_key": true,
                    "session_key": "s1",
                    "idempotency_key": "k1"
                })
            )
            .await
            .is_ok()
        );
        assert_eq!(
            backend.take(),
            vec![RecordedCall {
                key: "POST /v1/graphs/{graph}/apply".to_owned(),
                graph: Some("ops".to_owned()),
                id: None,
                query: Vec::new(),
                body: json!({
                    "idempotency_key": "k1",
                    "session_key": "s1",
                    "operations": [
                        {
                            "op": "write",
                            "ref_id": "m1",
                            "content": "Orbit deploys via Coolify.",
                            "category": "decision",
                            "entity_ref": "project:orbit",
                            "workspace": "orbit",
                            "session_key": "s1",
                            "tags": ["deploy"],
                            "structured_attributes": {"host": "coolify"},
                            "condition": "supersede_by_key"
                        },
                        {
                            "op": "add_edge",
                            "type": "depends_on",
                            "from": "m1",
                            "to": "ent-1"
                        }
                    ]
                }),
            }]
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "remember",
                &json!({"content": "x", "supersede_by_key": true, "if_absent": true})
            )
            .await
            .is_err()
        );

        assert!(
            call_tool(&backend, &ctx, "get", &json!({"id": "n1"}))
                .await
                .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "get",
                &json!({"id": "e1", "kind": "edge", "revision": 2})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(&backend, &ctx, "get", &json!({"id": "n1", "kind": "bad"}))
                .await
                .is_err()
        );
        let get_calls = backend.take();
        assert_eq!(get_calls[0].key, "GET /v1/graphs/{graph}/nodes/{id}");
        assert_eq!(get_calls[0].id.as_deref(), Some("n1"));
        assert_eq!(get_calls[1].key, "GET /v1/graphs/{graph}/edges/{id}");
        assert_eq!(
            get_calls[1].query,
            vec![("revision".to_owned(), "2".to_owned())]
        );

        assert!(
            call_tool(
                &backend,
                &ctx,
                "list",
                &json!({
                    "type": "decision",
                    "about": "Project:Orbit",
                    "workspace": "superaligned",
                    "where": {"contentHash": {"$exists": true}},
                    "limit": 10
                })
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "list",
                &json!({"kind": "edges", "type": "about", "from": "m1", "limit": 5})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "list",
                &json!({"kind": "edges", "about": "project:orbit"})
            )
            .await
            .is_err()
        );
        assert!(
            call_tool(&backend, &ctx, "list", &json!({"from": "m1"}))
                .await
                .is_err()
        );
        let list_calls = backend.take();
        assert_eq!(list_calls[0].key, "POST /v1/graphs/{graph}/query");
        assert_eq!(
            list_calls[0].body,
            json!({
                "type": "decision",
                "where": {
                    "contentHash": {"$exists": true},
                    "entityRef": "project:orbit",
                    "workspace": "superaligned"
                },
                "limit": 10
            })
        );
        assert_eq!(list_calls[1].key, "GET /v1/graphs/{graph}/edges");
        assert_eq!(
            list_calls[1].query,
            vec![
                ("type".to_owned(), "about".to_owned()),
                ("from".to_owned(), "m1".to_owned()),
                ("limit".to_owned(), "5".to_owned()),
            ]
        );

        assert!(
            call_tool(
                &backend,
                &ctx,
                "update",
                &json!({
                    "id": "m1",
                    "attrs": {"env": "prod", "old": null},
                    "links": [{"kind": "supports", "targetId": "m0"}]
                })
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "update",
                &json!({"id": "e1", "type": "person", "properties": {"name": "Ada Lovelace"}})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(&backend, &ctx, "update", &json!({"id": "m1"}))
                .await
                .is_err()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "update",
                &json!({"id": "m1", "attrs": {"a": "b"}, "type": "person", "properties": {"name": "x"}})
            )
            .await
            .is_err()
        );
        let upd_calls = backend.take();
        assert_eq!(
            upd_calls[0].body["operations"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(upd_calls[1].key, "GET /v1/graphs/{graph}/nodes/{id}");
        assert_eq!(upd_calls[2].body["operations"][0]["op"], "set_node");

        assert!(
            call_tool(
                &backend,
                &ctx,
                "correct",
                &json!({"id": "m1", "content": "Now uses Fly.io", "reason": "migrated"})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "correct",
                &json!({"id": "m1", "content": "Nuance", "keep_old": true})
            )
            .await
            .is_ok()
        );
        let corr_calls: Vec<RecordedCall> = backend
            .take()
            .into_iter()
            .filter(|c| c.key == "POST /v1/graphs/{graph}/apply")
            .collect();
        assert_eq!(
            corr_calls[0].body["operations"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(corr_calls[0].body["operations"][0]["op"], "write");
        assert_eq!(
            corr_calls[0].body["operations"][0]["supersedes"],
            json!(["m1"])
        );
        assert_eq!(
            corr_calls[0].body["operations"][0]["supersession_cause"],
            "correction"
        );
        assert_eq!(
            corr_calls[0].body["operations"][0]["retraction_reason"],
            "migrated"
        );
        assert_eq!(corr_calls[0].body["operations"][1]["op"], "add_edge");
        assert_eq!(
            corr_calls[1].body["operations"].as_array().map(Vec::len),
            Some(2)
        );
        assert!(
            corr_calls[1].body["operations"][0]
                .get("supersedes")
                .is_none()
        );

        assert!(
            call_tool(
                &backend,
                &ctx,
                "retract",
                &json!({"id": "m1", "reason": "stale"})
            )
            .await
            .is_ok()
        );
        assert_eq!(
            backend.take()[0].body,
            json!({"operations": [{"op": "retract", "target_id": "m1", "reason": "stale"}]})
        );

        assert!(
            call_tool(
                &backend,
                &ctx,
                "link",
                &json!({"from": "m1", "type": "supports", "to": "m2"})
            )
            .await
            .is_ok()
        );
        assert_eq!(
            backend.take()[0].body,
            json!({"operations": [{"op": "add_edge", "type": "supports", "from": "m1", "to": "m2"}]})
        );

        assert!(
            call_tool(
                &backend,
                &ctx,
                "neighbors",
                &json!({"id": "m1", "direction": "both"})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(&backend, &ctx, "neighbors", &json!({"seeds": ["m1", "m2"]}))
                .await
                .is_ok()
        );
        assert!(
            call_tool(&backend, &ctx, "neighbors", &json!({}))
                .await
                .is_err()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "neighbors",
                &json!({"id": "m1", "seeds": ["m1"]})
            )
            .await
            .is_err()
        );
        let nbr_calls = backend.take();
        assert_eq!(
            nbr_calls[0].body,
            json!({"seeds": ["m1"], "direction": "both"})
        );
        assert_eq!(nbr_calls[1].body, json!({"seeds": ["m1", "m2"]}));

        assert!(
            call_tool(
                &backend,
                &ctx,
                "entity_create",
                &json!({"type": "tool", "name": "postgres", "attrs": {"port": 5432}})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(&backend, &ctx, "entity_close", &json!({"id": "e1"}))
                .await
                .is_ok()
        );
        let ent_calls = backend.take();
        assert_eq!(
            ent_calls[0].body,
            json!({
                "operations": [{
                    "op": "add_node",
                    "ref_id": "e1",
                    "type": "tool",
                    "properties": {"port": 5432, "name": "postgres"}
                }]
            })
        );
        assert_eq!(
            ent_calls[1].body,
            json!({"operations": [{"op": "close_node", "id": "e1"}]})
        );
    }

    #[tokio::test]
    async fn initialize_negotiates_version_returns_instructions_and_prompts_work() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let init = dispatch_mcp(&DummyBackend, &ctx, &Value::from(1), "initialize", None).await;
        assert_eq!(init["result"]["protocolVersion"], LATEST_PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "superaligned");
        assert_eq!(init["result"]["serverInfo"]["title"], "Superaligned Memory");
        assert_eq!(
            init["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(init["result"]["instructions"], MCP_INSTRUCTIONS);
        assert!(init["result"]["capabilities"]["tools"].is_object());
        assert!(init["result"]["capabilities"]["prompts"].is_object());

        let legacy_params = json!({"protocolVersion": "2025-03-26"});
        let negotiated = dispatch_mcp(
            &DummyBackend,
            &ctx,
            &Value::from(10),
            "initialize",
            Some(&legacy_params),
        )
        .await;
        assert_eq!(negotiated["result"]["protocolVersion"], "2025-03-26");

        let prompts =
            dispatch_mcp(&DummyBackend, &ctx, &Value::from(11), "prompts/list", None).await;
        let prompt_names: Vec<&str> = prompts["result"]["prompts"]
            .as_array()
            .unwrap_or_else(|| panic!("prompts array"))
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(
            prompt_names,
            vec!["memory-brief", "capture-decision", "record-correction"]
        );

        let brief_params = json!({"name": "memory-brief", "arguments": {"workspace": "superaligned", "focus": "auth"}});
        let brief = dispatch_mcp(
            &DummyBackend,
            &ctx,
            &Value::from(12),
            "prompts/get",
            Some(&brief_params),
        )
        .await;
        let msg_text = brief["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(msg_text.contains("project: \"superaligned\""), "{msg_text}");
        assert!(msg_text.contains("auth"), "{msg_text}");

        let bad_prompt = json!({"name": "nonexistent"});
        let err = dispatch_mcp(
            &DummyBackend,
            &ctx,
            &Value::from(13),
            "prompts/get",
            Some(&bad_prompt),
        )
        .await;
        assert_eq!(err["error"]["code"], INVALID_PARAMS);

        let pong = dispatch_mcp(&DummyBackend, &ctx, &Value::from(2), "ping", None).await;
        assert_eq!(pong["jsonrpc"], "2.0");
        assert_eq!(pong["id"], 2);
        assert_eq!(pong["result"], obj(vec![]));
    }

    struct NodeBackend(Mutex<Vec<Value>>);

    impl McpBackend for NodeBackend {
        async fn route(&self, _ctx: &Ctx<'_>, call: &RouteCall<'_>) -> McpResult {
            if call.key == "GET /v1/graphs/{graph}/nodes/{id}" {
                return Ok(json!({
                    "id": "e1",
                    "type": "person",
                    "properties": {"name": "Ada"},
                    "valid_at": "2025-01-01T00:00:00Z",
                    "invalid_at": "2026-01-01T00:00:00Z",
                }));
            }
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(call.body["operations"][0].clone());
            Ok(Value::Null)
        }
    }

    #[tokio::test]
    async fn entity_update_keeps_unspecified_fields() {
        let backend = NodeBackend(Mutex::new(Vec::new()));
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        for args in [
            json!({"id": "e1", "type": "agent"}),
            json!({"id": "e1", "type": "person", "invalid_at": "2027-01-01T00:00:00Z"}),
            json!({"id": "e1", "type": "person", "properties": {"name": "Grace"}}),
        ] {
            assert!(call_tool(&backend, &ctx, "update", &args).await.is_ok());
        }
        let ops = std::mem::take(&mut *backend.0.lock().unwrap_or_else(PoisonError::into_inner));
        assert_eq!(
            ops,
            vec![
                json!({"op": "set_node", "id": "e1", "type": "agent", "properties": {"name": "Ada"},
                    "valid_at": "2025-01-01T00:00:00Z", "invalid_at": "2026-01-01T00:00:00Z"}),
                json!({"op": "set_node", "id": "e1", "type": "person", "properties": {"name": "Ada"},
                    "valid_at": "2025-01-01T00:00:00Z", "invalid_at": "2027-01-01T00:00:00Z"}),
                json!({"op": "set_node", "id": "e1", "type": "person", "properties": {"name": "Grace"},
                    "valid_at": "2025-01-01T00:00:00Z", "invalid_at": "2026-01-01T00:00:00Z"}),
            ]
        );
    }

    #[tokio::test]
    async fn tools_call_rejects_non_object_arguments() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        for bad_args in [json!(42), json!([]), json!(""), json!(true)] {
            let reply = dispatch_mcp(
                &DummyBackend,
                &ctx,
                &Value::from(3),
                "tools/call",
                Some(&json!({"name": "graph_list", "arguments": bad_args})),
            )
            .await;
            assert_eq!(reply["error"]["code"], INVALID_PARAMS, "{reply}");
            assert_eq!(reply["error"]["data"]["code"], "invalid_request", "{reply}");
        }
        let ok_null = dispatch_mcp(
            &DummyBackend,
            &ctx,
            &Value::from(4),
            "tools/call",
            Some(&json!({"name": "graph_list", "arguments": null})),
        )
        .await;
        assert!(ok_null.get("error").is_none(), "{ok_null}");
    }

    #[tokio::test]
    async fn a_key_is_removed_before_a_memory_is_saved_and_the_agent_is_told() {
        let backend = CaptureBackend::new();
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let key = format!("sk-{}", "a1B2".repeat(8));
        for (tool, args, notes) in [
            (
                "remember",
                json!({"content": format!("The build key is {key}")}),
                1,
            ),
            (
                "batch",
                json!({"operations": [{"op": "write", "content": key}]}),
                1,
            ),
            ("remember", json!({"content": "Mail ada@example.test"}), 0),
            ("search", json!({"query": key}), 0),
        ] {
            let reply = dispatch_mcp(
                &backend,
                &ctx,
                &Value::from(5),
                "tools/call",
                Some(&json!({"name": tool, "arguments": args})),
            )
            .await;
            let content = reply["result"]["content"].as_array().map_or(0, Vec::len);
            assert_eq!(content, 1 + notes, "{tool}: {reply}");
            let sent = backend
                .take()
                .iter()
                .map(|c| c.body.to_string())
                .collect::<String>();
            assert_eq!(sent.contains(&key), tool == "search", "{sent}");
            assert_eq!(sent.contains("[REDACTED_API_KEY]"), notes == 1, "{sent}");
        }
    }

    #[tokio::test]
    async fn recall_and_search_default_task_context_to_use_and_respect_opt_out() {
        let backend = CaptureBackend::new();
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };

        assert!(
            call_tool(&backend, &ctx, "recall", &json!({"prompt": "config"}))
                .await
                .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "recall",
                &json!({"prompt": "config", "taskContext": "off"})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "recall",
                &json!({"prompt": "config", "sessionKey": "s1", "taskContext": "record"})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "search",
                &json!({"query": "config", "session_key": "s1", "workspace": "billing", "task_context": true})
            )
            .await
            .is_ok()
        );
        assert!(
            call_tool(&backend, &ctx, "search", &json!({"query": "config"}))
                .await
                .is_ok()
        );
        assert!(
            call_tool(
                &backend,
                &ctx,
                "search",
                &json!({"query": "config", "task_context": "no"})
            )
            .await
            .is_err()
        );

        let calls = backend.take();
        assert_eq!(calls.len(), 5);
        assert_eq!(
            calls[0].body,
            json!({"prompt": "config", "taskContext": "use"})
        );
        assert_eq!(
            calls[1].body,
            json!({"prompt": "config", "taskContext": "off"})
        );
        assert_eq!(
            calls[2].body,
            json!({"prompt": "config", "sessionKey": "s1", "taskContext": "record"})
        );
        assert_eq!(
            calls[3].body,
            json!({
                "text": "config",
                "sessionKey": "s1",
                "workspace": "billing",
                "taskContext": "use"
            })
        );
        assert_eq!(calls[4].body, json!({"text": "config"}));
    }

    #[tokio::test]
    async fn read_only_mode_filters_tools_list_and_blocks_all_write_tools() {
        let backend = CaptureBackend::new();
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };

        let listed =
            dispatch_mcp_with_read_only(&backend, &ctx, &Value::from(1), "tools/list", None, true)
                .await;
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str())
            .collect();
        let expected_ro = [
            "recall",
            "search",
            "get",
            "list",
            "neighbors",
            "graph_list",
            "graph_get",
            "graph_stats",
            "schema_get",
        ];
        assert_eq!(names.len(), expected_ro.len(), "{names:?}");
        for ro in expected_ro {
            assert!(names.contains(&ro), "missing read-only tool {ro}");
        }

        let ok_recall = dispatch_mcp_with_read_only(
            &backend,
            &ctx,
            &Value::from(2),
            "tools/call",
            Some(&json!({"name": "recall", "arguments": {"prompt": "deploy"}})),
            true,
        )
        .await;
        assert!(ok_recall.get("error").is_none(), "{ok_recall}");
        let ok_search = dispatch_mcp_with_read_only(
            &backend,
            &ctx,
            &Value::from(3),
            "tools/call",
            Some(&json!({"name": "search", "arguments": {"query": "deploy"}})),
            true,
        )
        .await;
        assert!(ok_search.get("error").is_none(), "{ok_search}");
        assert_eq!(backend.take().len(), 2);

        for write_tool in [
            "remember",
            "correct",
            "forget",
            "retract",
            "update",
            "batch",
            "link",
            "entity_create",
            "entity_close",
            "graph_create",
            "graph_delete",
            "graph_gc",
            "graph_rename",
            "schema_import",
            "schema_bind",
            "playbook_report",
            "emit_event",
        ] {
            let blocked = dispatch_mcp_with_read_only(
                &backend,
                &ctx,
                &Value::from(10),
                "tools/call",
                Some(&json!({"name": write_tool, "arguments": {}})),
                true,
            )
            .await;
            assert_eq!(blocked["error"]["code"], REFUSED, "{write_tool}: {blocked}");
            assert_eq!(
                blocked["error"]["data"]["code"], "forbidden",
                "{write_tool}: {blocked}"
            );
            assert!(
                blocked["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("read-only") && m.contains(write_tool)),
                "{write_tool}: {blocked}"
            );
        }
        assert!(
            backend.take().is_empty(),
            "blocked write tools must never reach the backend"
        );
    }
    #[tokio::test]
    async fn old_ontology_tools_and_arguments_reach_the_schema_routes() {
        let backend = CaptureBackend::new();
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let calls = [
            (
                "ontology_get",
                json!({"revision": 2}),
                "GET /v1/graphs/{graph}/schema",
                json!({}),
            ),
            (
                "ontology_bind",
                json!({"ontology": "none"}),
                "PUT /v1/graphs/{graph}/schema",
                json!({"ontology": "none"}),
            ),
            (
                "schema_bind",
                json!({"schema": "none"}),
                "PUT /v1/graphs/{graph}/schema",
                json!({"schema": "none"}),
            ),
            (
                "ontology_import",
                json!({"node_types": []}),
                "POST /v1/graphs/{graph}/schema/import",
                json!({"node_types": []}),
            ),
            (
                "graph_create",
                json!({"name": "team", "schema": "none", "ontology": "default"}),
                "POST /v1/graphs",
                json!({"name": "team", "schema": "none", "ontology": "default"}),
            ),
        ];
        for (name, args, key, body) in calls {
            let res = dispatch_mcp_with_read_only(
                &backend,
                &ctx,
                &Value::from(1),
                "tools/call",
                Some(&json!({"name": name, "arguments": args})),
                false,
            )
            .await;
            assert!(res.get("error").is_none(), "{name}: {res}");
            let seen = backend.take();
            assert_eq!(seen.len(), 1, "{name}");
            assert_eq!(seen[0].key, key, "{name}");
            assert_eq!(seen[0].body, body, "{name}");
        }

        let refused = dispatch_mcp_with_read_only(
            &backend,
            &ctx,
            &Value::from(2),
            "tools/call",
            Some(&json!({"name": "graph_get", "arguments": {"graph": "team", "ontology": "none"}})),
            false,
        )
        .await;
        assert_eq!(refused["error"]["code"], INVALID_PARAMS, "{refused}");
    }

    struct GraphBackend {
        sent: Mutex<Vec<(String, Value)>>,
        old: Result<Value, ServiceCode>,
    }

    impl GraphBackend {
        fn with(old: Result<Value, ServiceCode>) -> Self {
            Self {
                sent: Mutex::new(Vec::new()),
                old,
            }
        }

        fn sent(&self, key: &str) -> Vec<Value> {
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, body)| body.clone())
                .collect()
        }
    }

    impl McpBackend for GraphBackend {
        async fn route(&self, _ctx: &Ctx<'_>, call: &RouteCall<'_>) -> McpResult {
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((call.key.to_owned(), call.body.clone()));
            let from = call.query.iter().find(|(k, _)| *k == "from");
            match (call.key, call.id) {
                ("GET /v1/graphs/{graph}/nodes/{id}", Some("m1")) => self
                    .old
                    .clone()
                    .map_err(|code| McpError::new(ErrKind::Service(code), "refused")),
                ("GET /v1/graphs/{graph}/nodes/{id}", Some("p1")) => Ok(json!({
                    "id": "p1",
                    "type": "project",
                    "properties": {"name": "billing"},
                })),
                ("GET /v1/graphs/{graph}/nodes/{id}", _) => Err(McpError::new(
                    ErrKind::Service(ServiceCode::NotFound),
                    "gone",
                )),
                ("GET /v1/graphs/{graph}/edges", _) if from.is_some() => Ok(json!({
                    "edges": [
                        {"id": "e1", "type": "about", "from": "m1", "to": "p1"},
                        {"id": "e2", "type": "source", "from": "m1", "to": "erased"},
                    ],
                    "has_more": false,
                })),
                ("GET /v1/graphs/{graph}/edges", _) => Ok(json!({"edges": [], "has_more": true})),
                _ => Ok(Value::Null),
            }
        }
    }

    fn old_memory() -> Value {
        json!({
            "id": "m1",
            "type": "decision",
            "content": "Billing uses sqlx",
            "properties": {"contentHash": "h1"},
        })
    }

    #[tokio::test]
    async fn the_core_address_lists_eight_tools_and_calls_all() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let listed = async |core: bool, read_only: bool| {
            let ctx = Ctx {
                access: &access,
                graph: &default,
                core,
            };
            let out = dispatch_mcp_with_read_only(
                &DummyBackend,
                &ctx,
                &Value::from(1),
                "tools/list",
                None,
                read_only,
            )
            .await;
            out["result"]["tools"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(listed(false, false).await.len(), tools().len());
        let core = listed(true, false).await;
        assert_eq!(core.len(), 8);
        assert!(core.iter().all(|t| t.get("scope").is_none()));
        let safe: Vec<Value> = listed(true, true)
            .await
            .into_iter()
            .map(|t| t["name"].clone())
            .collect();
        assert_eq!(safe, ["recall", "search", "list", "get"]);

        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: true,
        };
        for tool in tools() {
            let out = dispatch_mcp(
                &DummyBackend,
                &ctx,
                &Value::from(1),
                "tools/call",
                Some(&json!({"name": tool["name"], "arguments": {"nope": 1}})),
            )
            .await;
            let msg = out["error"]["message"].as_str().unwrap_or_default();
            assert!(msg.starts_with("unknown argument(s)"), "{out}");
        }
    }

    #[tokio::test]
    async fn calls_take_old_and_new_argument_names() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let call = async |args: Value| {
            let backend = CaptureBackend::new();
            let out = dispatch_mcp(
                &backend,
                &ctx,
                &Value::from(1),
                "tools/call",
                Some(&json!({"name": "recall", "arguments": args})),
            )
            .await;
            (out, backend.take())
        };
        let (_, old) = call(json!({"prompt": "ports", "workspace": "billing"})).await;
        let (_, new) = call(json!({"query": "ports", "project": "billing"})).await;
        assert_eq!(old, new);
        assert_eq!(new[0].body["prompt"], "ports");
        let (out, sent) = call(json!({"query": "ports", "prompt": "hosts"})).await;
        assert_eq!(out["error"]["data"]["code"], "invalid_request");
        assert!(sent.is_empty());
    }

    #[tokio::test]
    async fn correct_keeps_the_type_of_the_old_memory() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let turn = json!({"id": "m1", "type": "turn", "properties": {"contentHash": "h1"}});
        let person = json!({"id": "m1", "type": "person", "properties": {"name": "Ada"}});
        for (old, given, want) in [
            (Ok(old_memory()), json!({}), "decision"),
            (Ok(old_memory()), json!({"type": "fact"}), "fact"),
            (Ok(old_memory()), json!({"keep_old": true}), "correction"),
            (Ok(turn), json!({}), "correction"),
            (Ok(person), json!({}), "correction"),
            (Err(ServiceCode::Forbidden), json!({}), "correction"),
            (Err(ServiceCode::NotFound), json!({}), "correction"),
        ] {
            let backend = GraphBackend::with(old);
            let mut args = json!({"id": "m1", "content": "Billing uses diesel"});
            for (k, v) in given.as_object().into_iter().flatten() {
                args[k] = v.clone();
            }
            call_tool(&backend, &ctx, "correct", &args)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            let sent = backend.sent("POST /v1/graphs/{graph}/apply");
            assert_eq!(sent[0]["operations"][0]["category"], want, "{args}");
        }
        let down = GraphBackend::with(Err(ServiceCode::Unavailable));
        let args = json!({"id": "m1", "content": "Billing uses diesel"});
        assert!(call_tool(&down, &ctx, "correct", &args).await.is_err());
        assert!(down.sent("POST /v1/graphs/{graph}/apply").is_empty());
    }

    #[tokio::test]
    async fn the_core_address_links_get_and_lists_memories_newest_first() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let at = |core: bool| Ctx {
            access: &access,
            graph: &default,
            core,
        };
        let backend = GraphBackend::with(Ok(old_memory()));
        let id = json!({"id": "m1"});
        let plain = call_tool(&backend, &at(false), "get", &id).await;
        assert_eq!(plain, Ok(old_memory()));
        let got = call_tool(&backend, &at(true), "get", &id)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(got["content"], "Billing uses sqlx");
        assert_eq!(
            got["linked"],
            json!([{"link": "about", "to": "p1", "type": "project", "text": "billing"}])
        );
        assert_eq!(got["more_linked"], true);

        for (core, args, want) in [
            (false, json!({}), json!({})),
            (
                true,
                json!({"type": "fact"}),
                json!({
                    "type": "fact",
                    "limit": 20,
                    "order_by": "created",
                    "order": "desc",
                    "where": {"contentHash": {"$exists": true}},
                }),
            ),
            (
                true,
                json!({"limit": 3, "order_by": "updated"}),
                json!({
                    "limit": 3,
                    "order_by": "updated",
                    "where": {"contentHash": {"$exists": true}},
                }),
            ),
            (true, json!({"kind": "nodes"}), json!({})),
        ] {
            let backend = CaptureBackend::new();
            call_tool(&backend, &at(core), "list", &args)
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(backend.take()[0].body, want, "{core} {args}");
        }
    }

    type PlaybookListCalls = Vec<(String, Vec<(&'static str, String)>)>;

    struct PlaybookListBackend {
        calls: Mutex<PlaybookListCalls>,
        response: Value,
    }

    impl McpBackend for PlaybookListBackend {
        async fn route(&self, _principal: &Ctx<'_>, call: &RouteCall<'_>) -> McpResult {
            self.calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((call.key.to_owned(), call.query.clone()));
            if call.key == "GET /v1/internal/graphs/{graph}/playbooks" {
                return Ok(self.response.clone());
            }
            Ok(json!({ "nodes": [] }))
        }
    }

    #[tokio::test]
    async fn core_list_type_playbook_routes_and_projects_or_falls_through() {
        let default = GraphName::default();
        let access = Access::full("ada");
        let core_ctx = Ctx {
            access: &access,
            graph: &default,
            core: true,
        };
        let full_ctx = Ctx {
            access: &access,
            graph: &default,
            core: false,
        };
        let backend = PlaybookListBackend {
            calls: Mutex::new(Vec::new()),
            response: json!({
                "graph": "default",
                "playbooks": [{
                    "id": "pb-1",
                    "name": "Deploy Billing",
                    "workspace": "billing",
                    "intent": "Ship billing cleanly",
                    "lifecycle": "active",
                    "successCount": 2,
                    "failureCount": 1,
                    "steps": [{"title": "Build"}]
                }, {
                    "id": "pb-2",
                    "name": "Release Tag",
                    "intent": "Cut release",
                    "lifecycle": "active",
                    "successCount": 0,
                    "failureCount": 0
                }]
            }),
        };

        let out = call_tool(
            &backend,
            &core_ctx,
            "list",
            &json!({"type": "Playbook", "workspace": "billing", "limit": 500}),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            out,
            json!({
                "playbooks": [
                    {
                        "id": "pb-1",
                        "name": "Deploy Billing",
                        "project": "billing",
                        "intent": "Ship billing cleanly",
                        "runs": 3
                    },
                    {
                        "id": "pb-2",
                        "name": "Release Tag",
                        "project": null,
                        "intent": "Cut release",
                        "runs": 0
                    }
                ]
            })
        );
        let calls = backend
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "GET /v1/internal/graphs/{graph}/playbooks");
        assert_eq!(
            calls[0].1,
            vec![
                ("lifecycle", "active".to_owned()),
                ("limit", "200".to_owned()),
                ("workspace", "billing".to_owned()),
            ]
        );

        let default_limit = call_tool(&backend, &core_ctx, "list", &json!({"type": "playbook"}))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(default_limit["playbooks"].as_array().map(Vec::len), Some(2));
        let calls = backend
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(
            calls[1].1,
            vec![
                ("lifecycle", "active".to_owned()),
                ("limit", "20".to_owned()),
            ]
        );

        for (ctx, args) in [
            (&core_ctx, json!({"type": "playbook", "kind": "nodes"})),
            (
                &core_ctx,
                json!({"type": "playbook", "about": "person:ada"}),
            ),
            (
                &core_ctx,
                json!({"type": "playbook", "updated_after": "2026-01-01T00:00:00Z"}),
            ),
            (
                &core_ctx,
                json!({"type": "playbook", "where": {"lifecycle": "stale"}}),
            ),
            (&full_ctx, json!({"type": "playbook"})),
        ] {
            let before = backend
                .calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .len();
            call_tool(&backend, ctx, "list", &args)
                .await
                .unwrap_or_else(|e| panic!("{args}: {e}"));
            let after = backend
                .calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            assert_eq!(after.len(), before + 1);
            assert_eq!(after[before].0, "POST /v1/graphs/{graph}/query", "{args}");
        }
    }
}
