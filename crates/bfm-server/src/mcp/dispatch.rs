use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use bfm_core::access::GraphName;
use bfm_core::json::obj;
use serde_json::{Map, Value};

use super::legacy::run_legacy;
use super::tools::{
    LIST_BUDGET_WINDOW_MS, LIST_ROW_BUDGET, find_tool, has_graph_arg, known_args, need_of, tools,
};
use super::{Ctx, ErrKind, McpBackend, McpError, McpResult, RouteCall, ServiceCode};
use crate::routes::Need;

const INVALID_PARAMS: i64 = -32602;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL: i64 = -32603;
const REFUSED: i64 = -32000;
const INVALID_REQUEST: i64 = -32600;

#[derive(Clone, Debug, PartialEq)]
pub struct RpcOutcome {
    pub status: u16,
    pub body: Value,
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

/// A tool that is a plain view of one HTTP route: `graph` names the argument
/// filling `{graph}`, `id` the argument filling `{id}`, `query` the arguments
/// forwarded as query parameters, `body` the ones forwarded in the request body.
struct RouteTool {
    name: &'static str,
    key: &'static str,
    graph: Option<&'static str>,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
}

const fn legacy_route(
    name: &'static str,
    key: &'static str,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
) -> RouteTool {
    RouteTool {
        name,
        key,
        graph: None,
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
        graph: Some("graph"),
        id,
        query,
        body,
    }
}

const ROUTE_TOOLS: [RouteTool; 38] = [
    legacy_route("system_health", "GET /v1/health", None, &[], &[]),
    legacy_route("system_diagnostics", "GET /v1/diagnostics", None, &[], &[]),
    legacy_route("settings_get", "GET /v1/settings", None, &[], &[]),
    legacy_route(
        "ingest_health",
        "GET /v1/ingest-log/health",
        None,
        &["windowHours"],
        &[],
    ),
    legacy_route(
        "ingest_log",
        "GET /v1/ingest-log",
        None,
        &[
            "cursor", "stage", "reason", "session", "limit", "since", "until",
        ],
        &[],
    ),
    legacy_route(
        "ingest_queue_stats",
        "GET /v1/ingest-queue/stats",
        None,
        &[],
        &[],
    ),
    legacy_route("ingest", "POST /v1/ingest", None, &[], &["items"]),
    legacy_route(
        "recall_history",
        "GET /v1/recalls",
        None,
        &["since", "until", "cursor", "limit"],
        &[],
    ),
    legacy_route(
        "activity",
        "GET /v1/activity",
        None,
        &[
            "since", "until", "kind", "unlinked", "session", "cursor", "limit",
        ],
        &[],
    ),
    legacy_route(
        "document_list",
        "GET /v1/documents",
        None,
        &["cursor", "limit"],
        &[],
    ),
    legacy_route(
        "memory_update",
        "PATCH /v1/memories/{id}",
        Some("id"),
        &[],
        &["structuredAttributes"],
    ),
    legacy_route(
        "correction_undo",
        "POST /v1/corrections/{id}/undo",
        Some("id"),
        &[],
        &[],
    ),
    // Generic graph-scoped API tools.
    legacy_route("graph_list", "GET /v1/graphs", None, &[], &[]),
    legacy_route(
        "graph_create",
        "POST /v1/graphs",
        None,
        &[],
        &["name", "ontology"],
    ),
    graph_route("graph_get", "GET /v1/graphs/{graph}", None, &[], &[]),
    graph_route("graph_delete", "DELETE /v1/graphs/{graph}", None, &[], &[]),
    graph_route(
        "graph_ontology_get",
        "GET /v1/graphs/{graph}/ontology",
        None,
        &["revision", "format"],
        &[],
    ),
    graph_route(
        "graph_ontology_import",
        "POST /v1/graphs/{graph}/ontology/import",
        None,
        &[],
        &["format", "payload", "name", "node_types", "edge_types"],
    ),
    graph_route(
        "graph_nodes_list",
        "GET /v1/graphs/{graph}/nodes",
        None,
        &["type", "revision", "as_of", "limit"],
        &[],
    ),
    graph_route(
        "graph_node_get",
        "GET /v1/graphs/{graph}/nodes/{id}",
        Some("id"),
        &["revision", "as_of"],
        &[],
    ),
    graph_route(
        "graph_node_erase",
        "DELETE /v1/graphs/{graph}/nodes/{id}",
        Some("id"),
        &[],
        &[],
    ),
    graph_route(
        "graph_edges_list",
        "GET /v1/graphs/{graph}/edges",
        None,
        &["type", "from", "to", "revision", "as_of", "limit"],
        &[],
    ),
    graph_route(
        "graph_edge_get",
        "GET /v1/graphs/{graph}/edges/{id}",
        Some("id"),
        &["revision", "as_of"],
        &[],
    ),
    graph_route(
        "graph_mutate",
        "POST /v1/graphs/{graph}/mutate",
        None,
        &[],
        &["operations", "idempotency_key", "session_key"],
    ),
    graph_route(
        "graph_node_vector_put",
        "PUT /v1/graphs/{graph}/nodes/{id}/vectors",
        Some("id"),
        &[],
        &["space", "vector"],
    ),
    graph_route(
        "graph_vectors_search",
        "POST /v1/graphs/{graph}/vectors/search",
        None,
        &[],
        &[
            "text",
            "vector",
            "space",
            "limit",
            "revision",
            "as_of",
            "timeout_ms",
        ],
    ),
    graph_route(
        "graph_search_lexical",
        "POST /v1/graphs/{graph}/search/lexical",
        None,
        &[],
        &["text", "limit", "revision", "as_of", "timeout_ms"],
    ),
    graph_route(
        "graph_search_hybrid",
        "POST /v1/graphs/{graph}/search/hybrid",
        None,
        &[],
        &[
            "text",
            "vector",
            "space",
            "weights",
            "limit",
            "revision",
            "as_of",
            "timeout_ms",
        ],
    ),
    graph_route(
        "graph_query",
        "POST /v1/graphs/{graph}/query",
        None,
        &[],
        &[
            "type",
            "where",
            "order_by",
            "order",
            "limit",
            "revision",
            "as_of",
            "timeout_ms",
        ],
    ),
    graph_route(
        "graph_traverse",
        "POST /v1/graphs/{graph}/traverse",
        None,
        &[],
        &[
            "seeds",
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
    ),
    graph_route(
        "graph_paths",
        "POST /v1/graphs/{graph}/paths",
        None,
        &[],
        &[
            "from",
            "to",
            "edge_types",
            "edge_weights",
            "direction",
            "max_hops",
            "max_nodes",
            "max_edges",
            "revision",
            "as_of",
        ],
    ),
    graph_route(
        "graph_pagerank",
        "POST /v1/graphs/{graph}/pagerank",
        None,
        &[],
        &[
            "seeds",
            "edge_types",
            "edge_weights",
            "direction",
            "damping",
            "tolerance",
            "max_iters",
            "max_nodes",
            "max_edges",
            "limit",
            "revision",
            "as_of",
        ],
    ),
    graph_route(
        "graph_projections_list",
        "GET /v1/graphs/{graph}/projections",
        None,
        &[],
        &[],
    ),
    graph_route(
        "graph_projection_get",
        "GET /v1/graphs/{graph}/projections/{id}",
        Some("id"),
        &["version"],
        &[],
    ),
    graph_route(
        "graph_projection_put",
        "PUT /v1/graphs/{graph}/projections/{id}",
        Some("id"),
        &[],
        &["definition"],
    ),
    graph_route(
        "graph_projection_delete",
        "DELETE /v1/graphs/{graph}/projections/{id}",
        Some("id"),
        &[],
        &[],
    ),
    graph_route(
        "graph_projection_versions",
        "GET /v1/graphs/{graph}/projections/{id}/versions",
        Some("id"),
        &[],
        &[],
    ),
    graph_route(
        "graph_projection_resolve",
        "GET /v1/graphs/{graph}/projections/{id}/resolve",
        Some("id"),
        &["version", "revision"],
        &[],
    ),
];

async fn run_route<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    tool: &RouteTool,
    a: &Args<'_>,
) -> McpResult {
    let graph = match tool.graph {
        None => None,
        Some(k) => Some(
            a.s(k)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::bad_request(format!("{k} must be a non-empty string")))?,
        ),
    };
    let id = match tool.id {
        None => None,
        Some(k) => Some(
            a.s(k)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| McpError::bad_request(format!("{k} must be a non-empty string")))?,
        ),
    };
    let query = tool
        .query
        .iter()
        .filter_map(|k| {
            a.raw(k).filter(|v| !v.is_null()).map(|v| match v {
                Value::String(s) => (*k, s.clone()),
                other => (*k, other.to_string()),
            })
        })
        .collect();
    let body = Value::Object(
        tool.body
            .iter()
            .filter_map(|k| a.raw(k).map(|v| ((*k).to_owned(), v.clone())))
            .collect(),
    );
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

fn shown(err: &McpError) -> String {
    if err.kind != ErrKind::Internal {
        return err.msg.clone();
    }
    bfm_core::log::error(
        "server",
        "tool failed",
        &[("error", Value::String(err.msg.clone()))],
    );
    crate::reply::internal_msg()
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

pub(super) enum Args<'a> {
    Obj(&'a Map<String, Value>),
    Indexed(usize),
}

impl<'a> Args<'a> {
    fn of(val: Option<&'a Value>) -> Self {
        match val {
            Some(Value::Object(entries)) => Args::Obj(entries),
            Some(Value::Array(items)) => Args::Indexed(items.len()),
            Some(Value::String(s)) => Args::Indexed(s.encode_utf16().count()),
            _ => Args::Indexed(0),
        }
    }

    fn keys(&self) -> Vec<String> {
        match self {
            Args::Obj(entries) => entries.keys().cloned().collect(),
            Args::Indexed(n) => (0..*n).map(|i| i.to_string()).collect(),
        }
    }

    pub(super) fn raw(&self, key: &str) -> Option<&'a Value> {
        match self {
            Args::Obj(entries) => entries.get(key),
            Args::Indexed(_) => None,
        }
    }

    pub(super) fn s(&self, key: &str) -> Option<String> {
        self.raw(key).and_then(Value::as_str).map(str::to_owned)
    }

    pub(super) fn n(&self, key: &str) -> Option<f64> {
        self.raw(key).and_then(Value::as_f64)
    }
}

pub async fn dispatch_mcp<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    id: &Value,
    method: &str,
    params: Option<&Value>,
) -> Value {
    if method == "initialize" {
        return reply(
            id,
            obj(vec![
                ("protocolVersion", text("2025-03-26")),
                (
                    "serverInfo",
                    obj(vec![("name", text("bfm")), ("version", text("0.0.0"))]),
                ),
                ("capabilities", obj(vec![("tools", obj(vec![]))])),
            ]),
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
        let listed: Vec<Value> = tools()
            .iter()
            .filter(|tool| match need_of(tool) {
                Some(Need::Open) => true,
                Some(Need::Graph(scope)) => {
                    let target = if has_graph_arg(tool) {
                        requested_graph.as_ref().unwrap_or(principal.graph)
                    } else {
                        principal.graph
                    };
                    access.grants.on(target).has(scope)
                }
                Some(Need::Catalog(scope)) => access.catalog.has(scope),
                None => false,
            })
            .cloned()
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
    let args = Args::of(params_obj.and_then(|p| p.get("arguments")));
    let canonical = name.and_then(Value::as_str);
    let tool = canonical.and_then(find_tool);
    let (Some(canonical), Some(tool)) = (canonical, tool) else {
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

    let unknown: Vec<String> = {
        let known = known_args(tool);
        args.keys()
            .into_iter()
            .filter(|k| !known.contains(&k.as_str()))
            .collect()
    };
    if !unknown.is_empty() {
        let msg = format!(
            "unknown argument(s) for {canonical}: {}",
            unknown.join(", ")
        );
        return fail(id, INVALID_PARAMS, &msg, "invalid_request");
    }

    match run_tool(backend, principal, canonical, &args).await {
        Ok(result) => reply(
            id,
            obj(vec![
                (
                    "content",
                    Value::Array(vec![obj(vec![
                        ("type", text("text")),
                        ("text", Value::String(result.to_string())),
                    ])]),
                ),
                ("isError", Value::Bool(false)),
            ]),
        ),
        Err(err) => fail(id, error_code(&err), &shown(&err), err.code()),
    }
}

pub async fn call_tool<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    name: &str,
    args: &Value,
) -> McpResult {
    run_tool(backend, principal, name, &Args::of(Some(args))).await
}

async fn run_tool<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    name: &str,
    a: &Args<'_>,
) -> McpResult {
    if name == "system_diagnostics" {
        let target = match a.s("section").as_deref() {
            None | Some("diagnostics") => "system_diagnostics",
            Some("health") => "system_health",
            Some("ingest") => "ingest_health",
            Some(_) => {
                return Err(McpError::bad_request(
                    "section must be one of diagnostics, health, ingest",
                ));
            }
        };
        return match ROUTE_TOOLS.iter().find(|t| t.name == target) {
            Some(tool) => run_route(backend, principal, tool, a).await,
            None => Err(McpError::bad_request(format!("unknown tool: {target}"))),
        };
    }
    if let Some(res) = run_legacy(backend, principal, name, a).await {
        return res;
    }
    match ROUTE_TOOLS.iter().find(|t| t.name == name) {
        Some(tool) => run_route(backend, principal, tool, a).await,
        None => Err(McpError::bad_request(format!("unknown tool: {name}"))),
    }
}

static WINDOWS: LazyLock<Mutex<HashMap<String, Vec<u64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn prune(windows: &mut HashMap<String, Vec<u64>>, token_id: &str, now: u64) -> usize {
    let fresh: Vec<u64> = windows
        .get(token_id)
        .map(|w| {
            w.iter()
                .copied()
                .filter(|at| now.saturating_sub(*at) < LIST_BUDGET_WINDOW_MS)
                .collect()
        })
        .unwrap_or_default();
    let remaining = LIST_ROW_BUDGET.saturating_sub(fresh.len());
    if fresh.is_empty() {
        windows.remove(token_id);
    } else {
        windows.insert(token_id.to_owned(), fresh);
    }
    remaining
}

#[must_use]
pub fn list_budget_remaining(token_id: &str, now: u64) -> usize {
    let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    prune(&mut windows, token_id, now)
}

pub fn consume_list_budget(token_id: &str, rows: usize, now: u64) -> Result<(), McpError> {
    let mut windows = WINDOWS.lock().unwrap_or_else(PoisonError::into_inner);
    let remaining = prune(&mut windows, token_id, now);
    if rows > remaining {
        return Err(McpError::new(
            ErrKind::Service(ServiceCode::RateLimited),
            format!(
                "list budget is {LIST_ROW_BUDGET} rows per {}s; {remaining} remain in this window",
                LIST_BUDGET_WINDOW_MS / 1000
            ),
        ));
    }
    windows
        .entry(token_id.to_owned())
        .or_default()
        .extend(std::iter::repeat_n(now, rows));
    Ok(())
}

pub fn reset_list_budgets() {
    WINDOWS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}

fn http_error(status: u16, msg: &str) -> RpcOutcome {
    RpcOutcome {
        status,
        body: obj(vec![(
            "error",
            obj(vec![
                ("code", text(crate::seam::code_of(status))),
                ("message", text(msg)),
            ]),
        )]),
    }
}

pub async fn handle_body<B: McpBackend>(
    backend: &B,
    principal: &Ctx<'_>,
    raw: &[u8],
) -> RpcOutcome {
    let body = if raw.is_empty() {
        obj(vec![])
    } else {
        match std::str::from_utf8(raw)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            Some(parsed) => parsed,
            None => return http_error(400, "request body is not valid JSON"),
        }
    };
    if body == Value::Null {
        return http_error(500, "Cannot read properties of null (reading 'params')");
    }
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body.get("method").and_then(Value::as_str);
    let versioned = body.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
    let Some(method) = method.filter(|_| versioned) else {
        return RpcOutcome {
            status: 400,
            body: fail(
                &Value::Null,
                INVALID_REQUEST,
                "invalid request",
                "invalid_request",
            ),
        };
    };
    RpcOutcome {
        status: 200,
        body: dispatch_mcp(backend, principal, &id, method, body.get("params")).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::ROUTES;
    use bfm_core::access::{Access, Actor, CatalogScopes, Grants, Scope, Scopes};

    struct DummyBackend;
    impl McpBackend for DummyBackend {
        async fn route(&self, _ctx: &Ctx<'_>, _call: &RouteCall<'_>) -> McpResult {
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
    fn every_route_tool_aligns_with_routes_and_schemas() {
        let legacy_names = [
            "recall_diagnose",
            "document_import",
            "turn_observe",
            "memory_write",
            "recall_run",
            "recall_feedback",
            "memory_search",
            "memory_list",
            "memory_get",
            "memory_forget",
        ];
        for rt in &ROUTE_TOOLS {
            let route = ROUTES
                .iter()
                .find(|r| r.key == rt.key)
                .unwrap_or_else(|| panic!("missing route for {}: {}", rt.name, rt.key));
            if matches!(
                rt.name,
                "system_health" | "ingest_health" | "system_diagnostics"
            ) {
                continue;
            }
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
            for field in rt
                .graph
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
        for tool in tools() {
            let name = tool["name"].as_str().unwrap_or_default();
            assert!(
                ROUTE_TOOLS.iter().any(|rt| rt.name == name) || legacy_names.contains(&name),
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
        };
        let list_default =
            dispatch_mcp(&DummyBackend, &ctx, &Value::from(1), "tools/list", None).await;
        let names_default: Vec<&str> = list_default["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(names_default, vec!["system_diagnostics"]);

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
        assert!(names_alpha.contains(&"graph_nodes_list"));
        assert!(names_alpha.contains(&"graph_mutate"));
        assert!(!names_alpha.contains(&"memory_list"));
        assert!(!names_alpha.contains(&"memory_write"));
        assert!(!names_alpha.contains(&"graph_node_erase"));
        assert!(!names_alpha.contains(&"graph_ontology_import"));
        assert!(!names_alpha.contains(&"graph_projection_put"));
        assert!(!names_alpha.contains(&"graph_list"));
        assert!(!names_alpha.contains(&"graph_create"));
        assert!(!names_alpha.contains(&"graph_delete"));
    }
}
