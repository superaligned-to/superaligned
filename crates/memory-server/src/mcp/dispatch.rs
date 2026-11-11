use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_core::access::AccessContext;
use memory_core::js_json::JsonValue;
use memory_core::pagination::{PageRequest, paginate};
use memory_service::agent_settings::OBSERVE_EVENTS;

use super::tools::{
    COUNT_GROUPINGS, GET_MANY_MAX, LIST_BUDGET_WINDOW_MS, LIST_PAGE_MAX, LIST_ROW_BUDGET,
    find_tool, is_admin_only, known_args, tools,
};
use super::{
    ChangesReq, CountReq, DiagnoseRecallReq, ErrKind, ImportReq, ListReq, McpBackend, McpError,
    McpResult, ObserveReq, RecallFeedbackReq, RecallReq, Role, RouteCall, SearchReq, ServiceCode,
    WriteReq,
};

const INVALID_PARAMS: i64 = -32602;
const METHOD_NOT_FOUND: i64 = -32601;
const INTERNAL: i64 = -32603;
const REFUSED: i64 = -32000;
const INVALID_REQUEST: i64 = -32600;

#[derive(Clone, Debug, PartialEq)]
pub struct RpcOutcome {
    pub status: u16,
    pub body: JsonValue,
}

fn obj(entries: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

fn text(s: &str) -> JsonValue {
    JsonValue::String(s.to_owned())
}

fn reply(id: &JsonValue, result: JsonValue) -> JsonValue {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        ("result", result),
    ])
}

fn fail(id: &JsonValue, code: i64, msg: &str, stable: &str) -> JsonValue {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        (
            "error",
            obj(vec![
                ("code", JsonValue::from(code)),
                ("message", text(msg)),
                ("data", obj(vec![("code", text(stable))])),
            ]),
        ),
    ])
}

/// A tool that is a plain view of one HTTP route: `id` names the argument that
/// fills `{id}`, `query` the arguments forwarded as query parameters, `body`
/// the ones forwarded in the request body.
struct RouteTool {
    name: &'static str,
    key: &'static str,
    id: Option<&'static str>,
    query: &'static [&'static str],
    body: &'static [&'static str],
}

const ROUTE_TOOLS: [RouteTool; 12] = [
    RouteTool {
        name: "system_health",
        key: "GET /v1/health",
        id: None,
        query: &[],
        body: &[],
    },
    RouteTool {
        name: "system_diagnostics",
        key: "GET /v1/diagnostics",
        id: None,
        query: &[],
        body: &[],
    },
    RouteTool {
        name: "system_overview",
        key: "GET /v1/overview",
        id: None,
        query: &[],
        body: &[],
    },
    RouteTool {
        name: "settings_get",
        key: "GET /v1/settings",
        id: None,
        query: &[],
        body: &[],
    },
    RouteTool {
        name: "ingest_health",
        key: "GET /v1/ingest-log/health",
        id: None,
        query: &["windowHours"],
        body: &[],
    },
    RouteTool {
        name: "ingest_log",
        key: "GET /v1/ingest-log",
        id: None,
        query: &[
            "cursor", "stage", "reason", "session", "limit", "since", "until",
        ],
        body: &[],
    },
    RouteTool {
        name: "ingest_queue_stats",
        key: "GET /v1/ingest-queue/stats",
        id: None,
        query: &[],
        body: &[],
    },
    RouteTool {
        name: "ingest",
        key: "POST /v1/ingest",
        id: None,
        query: &[],
        body: &["items"],
    },
    RouteTool {
        name: "recall_history",
        key: "GET /v1/recalls",
        id: None,
        query: &["since", "until", "cursor", "limit"],
        body: &[],
    },
    RouteTool {
        name: "activity",
        key: "GET /v1/activity",
        id: None,
        query: &[
            "since", "until", "kind", "unlinked", "session", "cursor", "limit",
        ],
        body: &[],
    },
    RouteTool {
        name: "document_list",
        key: "GET /v1/documents",
        id: None,
        query: &["cursor", "limit"],
        body: &[],
    },
    RouteTool {
        name: "correction_undo",
        key: "POST /v1/corrections/{id}/undo",
        id: Some("id"),
        query: &[],
        body: &[],
    },
];

async fn run_route<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    tool: &RouteTool,
    a: &Args<'_>,
) -> McpResult {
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
            a.raw(k).map(|v| match v {
                JsonValue::String(s) => (*k, s.clone()),
                other => (*k, other.to_display_string()),
            })
        })
        .collect();
    let body = JsonValue::Object(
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
                id: id.as_deref(),
                query,
                body,
            },
        )
        .await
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

enum Args<'a> {
    Obj(&'a [(String, JsonValue)]),
    Indexed(usize),
}

impl<'a> Args<'a> {
    fn of(val: Option<&'a JsonValue>) -> Self {
        match val {
            Some(JsonValue::Object(entries)) => Args::Obj(entries),
            Some(JsonValue::Array(items)) => Args::Indexed(items.len()),
            Some(JsonValue::String(s)) => Args::Indexed(s.encode_utf16().count()),
            _ => Args::Obj(&[]),
        }
    }

    fn keys(&self) -> Vec<String> {
        match self {
            Args::Obj(entries) => entries.iter().map(|(k, _)| k.clone()).collect(),
            Args::Indexed(n) => (0..*n).map(|i| i.to_string()).collect(),
        }
    }

    fn raw(&self, key: &str) -> Option<&'a JsonValue> {
        match self {
            Args::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            Args::Indexed(_) => None,
        }
    }

    fn s(&self, key: &str) -> Option<String> {
        self.raw(key).and_then(JsonValue::as_str).map(str::to_owned)
    }

    fn n(&self, key: &str) -> Option<f64> {
        self.raw(key).and_then(JsonValue::as_f64)
    }

    fn b(&self, key: &str) -> Option<bool> {
        self.raw(key).and_then(JsonValue::as_bool)
    }
}

fn pairs_of(v: &JsonValue) -> Option<Vec<(String, String)>> {
    v.as_object().map(|o| {
        o.iter()
            .map(|(k, i)| (k.clone(), i.as_str().unwrap_or_default().to_owned()))
            .collect()
    })
}

pub(crate) fn validate_semantic_budget(value: Option<&JsonValue>) -> Result<(), McpError> {
    if let Some(value) = value {
        let valid = value
            .as_f64()
            .is_some_and(|n| n.is_finite() && n.fract() == 0.0 && (1.0..=30000.0).contains(&n));
        if !valid {
            return Err(McpError::bad_request(
                "semanticBudgetMs must be an integer from 1 to 30000",
            ));
        }
    }
    Ok(())
}

fn harness_event(a: &Args<'_>) -> Result<Option<String>, McpError> {
    match a.raw("harnessEvent") {
        None => Ok(None),
        Some(JsonValue::String(ev)) if OBSERVE_EVENTS.contains(&ev.as_str()) => {
            Ok(Some(ev.clone()))
        }
        Some(_) => Err(McpError::bad_request(format!(
            "harnessEvent must be one of {}",
            OBSERVE_EVENTS.join(", ")
        ))),
    }
}

pub async fn dispatch_mcp<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    id: &JsonValue,
    method: &str,
    params: Option<&JsonValue>,
) -> JsonValue {
    if method == "initialize" {
        return reply(
            id,
            obj(vec![
                ("protocolVersion", text("2025-03-26")),
                (
                    "serverInfo",
                    obj(vec![("name", text("memory")), ("version", text("0.0.0"))]),
                ),
                ("capabilities", obj(vec![("tools", obj(vec![]))])),
            ]),
        );
    }
    if method == "tools/list" {
        let listed: Vec<JsonValue> = tools()
            .iter()
            .filter(|t| principal.capabilities.admin || !is_admin_only(t))
            .cloned()
            .collect();
        return reply(id, obj(vec![("tools", JsonValue::Array(listed))]));
    }
    if method != "tools/call" {
        return fail(
            id,
            METHOD_NOT_FOUND,
            &format!("unknown method: {method}"),
            "not_found",
        );
    }

    let params_obj = params.filter(|p| matches!(p, JsonValue::Object(_)));
    let name = params_obj.and_then(|p| p.get("name"));
    let args = Args::of(params_obj.and_then(|p| p.get("arguments")));
    let canonical = name.and_then(JsonValue::as_str);
    let tool = canonical.and_then(find_tool);
    let (Some(canonical), Some(tool)) = (canonical, tool) else {
        let shown = name.map_or_else(|| "undefined".to_owned(), JsonValue::to_display_string);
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
                    JsonValue::Array(vec![obj(vec![
                        ("type", text("text")),
                        ("text", JsonValue::String(result.to_json_string())),
                    ])]),
                ),
                ("isError", JsonValue::Bool(false)),
            ]),
        ),
        Err(err) => fail(id, error_code(&err), &err.msg, err.code()),
    }
}

pub async fn call_tool<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    name: &str,
    args: &JsonValue,
) -> McpResult {
    run_tool(backend, principal, name, &Args::of(Some(args))).await
}

async fn run_tool<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    name: &str,
    a: &Args<'_>,
) -> McpResult {
    match name {
        "recall_diagnose" => {
            if let Some(job) = a.s("jobId") {
                return backend.probe_status(principal, Some(&job)).await;
            }
            let combinations = a.raw("combinations").and_then(JsonValue::as_array);
            backend
                .diagnose_recall(
                    principal,
                    &DiagnoseRecallReq {
                        prompt: a.s("prompt"),
                        mode: a.s("mode"),
                        namespace: a.s("namespace"),
                        combinations: combinations.map(<[JsonValue]>::to_vec),
                    },
                )
                .await
        }
        "document_import" => {
            if let Some(job) = a.s("jobId") {
                return backend.import_status(principal, Some(&job)).await;
            }
            backend
                .start_import(
                    principal,
                    &ImportReq {
                        slug: a.s("slug"),
                        text: a.s("text"),
                        title: a.s("title"),
                        max_chunks: a.n("maxChunks"),
                    },
                )
                .await
        }
        "turn_observe" => {
            let role = match a.s("role").as_deref() {
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                _ => {
                    return Err(McpError::bad_request(
                        "role must be \"user\" or \"assistant\"",
                    ));
                }
            };
            backend
                .observe(
                    principal,
                    &ObserveReq {
                        session_key: a.s("sessionKey").unwrap_or_default(),
                        role,
                        content: a.s("content").unwrap_or_default(),
                        flush: a.b("flush"),
                        harness_event: harness_event(a)?,
                        observed_at: a.s("observedAt"),
                        turn_id: a.s("turnId"),
                        workspace: a.s("workspace"),
                    },
                )
                .await
        }
        "memory_write" => {
            backend
                .write(
                    principal,
                    &WriteReq {
                        content: a.s("content").unwrap_or_default(),
                        category: a.s("category").unwrap_or_default(),
                        subject: a.s("subject"),
                        session_key: a.s("sessionKey"),
                        entity_ref: a.s("entityRef"),
                        structured_attributes: a.raw("structuredAttributes").and_then(pairs_of),
                        idempotency_key: a.s("idempotencyKey"),
                    },
                )
                .await
        }
        "recall_run" => {
            validate_semantic_budget(a.raw("semanticBudgetMs"))?;
            backend
                .recall(
                    principal,
                    &RecallReq {
                        prompt: a.s("prompt").unwrap_or_default(),
                        session_key: a.raw("sessionKey").cloned(),
                        semantic_budget_ms: a.raw("semanticBudgetMs").cloned(),
                        as_of: a.s("asOf"),
                        limit: a.n("limit"),
                        harness_event: harness_event(a)?,
                        with_memories: a.b("withMemories") == Some(true),
                        workspace: a.s("workspace"),
                        include_source: a.b("includeSource"),
                    },
                )
                .await
        }
        "recall_feedback" => {
            backend
                .recall_feedback(
                    principal,
                    &RecallFeedbackReq {
                        memory_ids: a.raw("memoryIds").cloned(),
                        verdict: a.raw("verdict").cloned(),
                        session_key: a.s("sessionKey"),
                    },
                )
                .await
        }
        "memory_search" => {
            backend
                .search_page(
                    principal,
                    &SearchReq {
                        cursor: a.s("cursor"),
                        text: a.s("text").unwrap_or_default(),
                        limit: a.n("limit"),
                        namespace: a.s("namespace"),
                        verbose: a.b("verbose"),
                        entity_ref: a.s("entityRef"),
                        category: a.s("category"),
                        subject: a.s("subject"),
                        thread_id: a.s("threadId"),
                        since: a.s("since"),
                        until: a.s("until"),
                        sort: a.s("sort"),
                    },
                )
                .await
        }
        "memory_list" if a.raw("groupBy").is_some() => count(backend, principal, a).await,
        "memory_list" if a.raw("since").is_some() || a.raw("until").is_some() => {
            backend
                .changes(
                    principal,
                    &ChangesReq {
                        namespace: a.s("namespace"),
                        since: a.s("since"),
                        until: a.s("until"),
                        cursor: a.s("cursor"),
                        limit: a.n("limit"),
                    },
                )
                .await
        }
        "memory_list" => {
            let limit = a
                .n("limit")
                .map_or(LIST_PAGE_MAX as f64, |raw| raw.min(LIST_PAGE_MAX as f64));
            let listing = backend
                .list_memories(
                    principal,
                    &ListReq {
                        limit,
                        namespace: a.s("namespace"),
                        search: a.s("search"),
                        cursor: a.s("cursor"),
                    },
                )
                .await?;
            let rows = listing
                .get("items")
                .and_then(JsonValue::as_array)
                .map_or_else(
                    || {
                        Err(McpError::internal(
                            "Cannot read properties of undefined (reading 'length')",
                        ))
                    },
                    |items| Ok(items.len()),
                )?;
            consume_list_budget(principal.token_id, rows, now_ms())?;
            Ok(listing)
        }
        "memory_get" => match (a.raw("id"), a.raw("ids")) {
            (Some(_), Some(_)) => Err(McpError::bad_request("pass id or ids, not both")),
            (_, Some(ids)) => get_many(backend, principal, Some(ids)).await,
            (id, None) => backend.get(principal, id).await,
        },
        "memory_forget" => {
            backend.forget(principal, a.raw("id")).await?;
            Ok(obj(vec![("forgotten", JsonValue::Bool(true))]))
        }
        "namespace_list" => namespace_list(backend, principal, a).await,
        "system_diagnostics" => {
            let name = match a.s("section").as_deref() {
                None | Some("diagnostics") => "system_diagnostics",
                Some("health") => "system_health",
                Some("overview") => "system_overview",
                Some("ingest") => "ingest_health",
                Some(_) => {
                    return Err(McpError::bad_request(
                        "section must be one of diagnostics, health, overview, ingest",
                    ));
                }
            };
            match ROUTE_TOOLS.iter().find(|t| t.name == name) {
                Some(tool) => run_route(backend, principal, tool, a).await,
                None => Err(McpError::bad_request(format!("unknown tool: {name}"))),
            }
        }
        _ => match ROUTE_TOOLS.iter().find(|t| t.name == name) {
            Some(tool) => run_route(backend, principal, tool, a).await,
            None => Err(McpError::bad_request(format!("unknown tool: {name}"))),
        },
    }
}

async fn count<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    a: &Args<'_>,
) -> McpResult {
    let group_by = a.s("groupBy").unwrap_or_default();
    if !COUNT_GROUPINGS.contains(&group_by.as_str()) {
        return Err(McpError::bad_request(format!(
            "groupBy must be one of {}",
            COUNT_GROUPINGS.join(", ")
        )));
    }
    backend
        .count_memories(
            principal,
            &CountReq {
                group_by,
                namespace: a.s("namespace"),
                category: a.s("category"),
                entity_ref: a.s("entityRef"),
                since: a.s("since"),
                until: a.s("until"),
            },
        )
        .await
}

async fn namespace_list<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    a: &Args<'_>,
) -> McpResult {
    let names = backend.list_namespaces(principal).await?;
    let req = PageRequest {
        limit: a.raw("limit").cloned(),
        cursor: a.raw("cursor").cloned(),
    };
    let scope = format!("namespaces:{}", principal.token_id);
    let page = paginate(&names, &req, &scope, String::clone, false, 100)
        .map_err(|err| McpError::range(err.message))?;
    Ok(obj(vec![
        (
            "items",
            JsonValue::Array(page.items.into_iter().map(JsonValue::String).collect()),
        ),
        (
            "nextCursor",
            page.next_cursor.map_or(JsonValue::Null, JsonValue::String),
        ),
        ("total", JsonValue::from(page.total as u64)),
        ("limit", JsonValue::from(page.limit as u64)),
    ]))
}

async fn get_many<B: McpBackend>(
    backend: &B,
    principal: &AccessContext<'_>,
    raw: Option<&JsonValue>,
) -> McpResult {
    let ids = match raw.and_then(JsonValue::as_array) {
        Some(ids) if !ids.is_empty() && ids.len() <= GET_MANY_MAX => ids,
        _ => {
            return Err(McpError::bad_request(format!(
                "ids must hold 1 to {GET_MANY_MAX} memory ids"
            )));
        }
    };
    let mut items = Vec::new();
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        let Some(id) = id.as_str() else {
            return Err(McpError::bad_request("ids must be strings"));
        };
        if !seen.insert(id) {
            continue;
        }
        match backend.get_projected(principal, id).await {
            Ok(entry) => items.push(entry),
            Err(err) if err.is_not_found() => missing.push(text(id)),
            Err(err) => return Err(err),
        }
    }
    Ok(obj(vec![
        ("items", JsonValue::Array(items)),
        ("nextCursor", JsonValue::Null),
        ("missing", JsonValue::Array(missing)),
    ]))
}

static WINDOWS: LazyLock<Mutex<HashMap<String, Vec<u64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn now_ms() -> u64 {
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
    principal: &AccessContext<'_>,
    raw: &[u8],
) -> RpcOutcome {
    let body = if raw.is_empty() {
        obj(vec![])
    } else {
        match std::str::from_utf8(raw)
            .ok()
            .and_then(|s| JsonValue::from_json_str(s).ok())
        {
            Some(parsed) => parsed,
            None => return http_error(400, "request body is not valid JSON"),
        }
    };
    if body == JsonValue::Null {
        return http_error(500, "Cannot read properties of null (reading 'params')");
    }
    let id = body.get("id").cloned().unwrap_or(JsonValue::Null);
    let method = body.get("method").and_then(JsonValue::as_str);
    let versioned = body.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0");
    let Some(method) = method.filter(|_| versioned) else {
        return RpcOutcome {
            status: 400,
            body: fail(
                &JsonValue::Null,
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
