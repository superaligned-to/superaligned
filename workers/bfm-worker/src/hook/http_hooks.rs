use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use aclp_hooks::{AclpEvent, Adapter, HarnessId, HookOutput, Outcome, Support, adapter_for};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderName};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::session::Workspace;
use super::{Hooks, reply_text};

pub const MAX_HOOK_BODY_BYTES: usize = 1024 * 1024;

const MAX_ACLP_PROXY_BYTES: usize = 4 * 1024 * 1024;

const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

fn is_hop_by_hop(name: &HeaderName) -> bool {
    let lower = name.as_str();
    HOP_BY_HOP.contains(&lower)
}

fn json_response(status: StatusCode, body: &Value) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn error_response(status: StatusCode, msg: &str) -> Response<Full<Bytes>> {
    json_response(status, &json!({ "error": msg }))
}

#[must_use]
pub(super) fn resolve_harness(raw: &str) -> Option<HarnessId> {
    let normalized = raw.trim().to_ascii_lowercase();
    let id = if normalized == "copilot" {
        HarnessId::CopilotCli
    } else {
        HarnessId::parse(&normalized)?
    };
    let adapter = adapter_for(id);
    (adapter.support() != Support::Mcp).then_some(id)
}

fn extract_event_name(query: Option<&str>, payload: &Value) -> Option<String> {
    if let Some(q) = query
        && let Ok(parsed) = url::Url::parse(&format!("http://localhost/?{q}"))
        && let Some((_, val)) = parsed.query_pairs().find(|(k, _)| k == "event")
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let obj = payload.as_object()?;
    for key in [
        "hook_event_name",
        "event",
        "hookEventName",
        "agent_action_name",
    ] {
        if let Some(val) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn select_adapter_and_payload(
    harness_id: HarnessId,
    event: &str,
    payload: &Value,
) -> (&'static dyn Adapter, Value) {
    if harness_id != HarnessId::CopilotCli {
        return (adapter_for(harness_id), payload.clone());
    }
    let claude = adapter_for(HarnessId::ClaudeCode);
    if claude.events().contains(&event) {
        let mut normalized = payload.clone();
        if let Some(obj) = normalized.as_object_mut() {
            if !obj.contains_key("session_id")
                && let Some(sid) = obj.get("sessionId").cloned()
            {
                obj.insert("session_id".to_owned(), sid);
            }
            if !obj.contains_key("tool_name")
                && let Some(name) = obj.get("toolName").cloned()
            {
                obj.insert("tool_name".to_owned(), name);
            }
            if !obj.contains_key("tool_input")
                && let Some(args) = obj.get("toolArgs").cloned()
            {
                let parsed = match args.as_str() {
                    Some(raw) => serde_json::from_str::<Value>(raw).unwrap_or(args),
                    None => args,
                };
                obj.insert("tool_input".to_owned(), parsed);
            }
            if !obj.contains_key("tool_response")
                && let Some(resp) = obj.get("toolResult").cloned()
            {
                obj.insert("tool_response".to_owned(), resp);
            }
            if !obj.contains_key("transcript_path")
                && let Some(path) = obj.get("transcriptPath").cloned()
            {
                obj.insert("transcript_path".to_owned(), path);
            }
        }
        return (claude, normalized);
    }
    let mut normalized = payload.clone();
    if let Some(obj) = normalized.as_object_mut()
        && !obj.contains_key("sessionId")
        && let Some(sid) = obj.get("session_id").cloned()
    {
        obj.insert("sessionId".to_owned(), sid);
    }
    (adapter_for(HarnessId::CopilotCli), normalized)
}

fn assistant_text_from_payload(payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    for key in ["last_assistant_message", "assistant_message", "response"] {
        if let Some(val) = obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn render_json_body(output: HookOutput) -> Value {
    let Some(stdout) = output.stdout else {
        return json!({});
    };
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| json!({ "context": trimmed }))
}

async fn read_body_limited(
    body: Incoming,
    limit: usize,
) -> Result<Bytes, (StatusCode, &'static str)> {
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(err) => {
            if err.downcast_ref::<LengthLimitError>().is_some() {
                Err((StatusCode::PAYLOAD_TOO_LARGE, "request body exceeds limit"))
            } else {
                Err((StatusCode::BAD_REQUEST, "failed to read request body"))
            }
        }
    }
}

async fn handle_native_hook(
    harness_name: &str,
    req: Request<Incoming>,
    hooks: &Hooks,
) -> Response<Full<Bytes>> {
    let Some(harness_id) = resolve_harness(harness_name) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("unknown harness: {harness_name}"),
        );
    };

    let query = req.uri().query().map(str::to_owned);
    let body_bytes = match read_body_limited(req.into_body(), MAX_HOOK_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err((status, msg)) => return error_response(status, msg),
    };

    let payload: Value = match serde_json::from_slice::<Value>(&body_bytes) {
        Ok(val) if val.is_object() => val,
        Ok(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "hook payload must be a JSON object",
            );
        }
        Err(_) => {
            return error_response(StatusCode::BAD_REQUEST, "invalid JSON body");
        }
    };

    let Some(event) = extract_event_name(query.as_deref(), &payload) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "missing hook event name (pass ?event=... or hook_event_name/event in JSON body)",
        );
    };

    let workspace = Workspace::from_hook_payload(&payload);
    let (adapter, effective_payload) = select_adapter_and_payload(harness_id, &event, &payload);
    let messages = adapter.map_event(&event, &effective_payload, None);

    let mut outcome = Outcome::default();
    let mut captured_model_output = false;

    for msg in &messages {
        match &msg.event {
            AclpEvent::SessionStarted(params) => {
                hooks.on_session_started(params, workspace.clone());
            }
            AclpEvent::InputSubmitted(params) => {
                match hooks.on_input_submitted(params, workspace.clone()).await {
                    Ok(reply) => {
                        outcome
                            .context
                            .extend(reply.context.into_iter().map(|c| c.content));
                    }
                    Err(e) => {
                        eprintln!("bfm-worker: http hook {harness_name}: {e}");
                    }
                }
            }
            AclpEvent::ToolFinished(params) => {
                hooks.on_tool_finished(params, workspace.clone());
            }
            AclpEvent::ModelFinished(params) => {
                if reply_text(params).is_some() {
                    captured_model_output = true;
                }
                hooks.on_model_finished(params, workspace.clone());
            }
            AclpEvent::ContextCompactionRequested(params) => {
                hooks.on_compaction_requested(params, workspace.clone());
            }
            AclpEvent::SessionEnded(params) => {
                hooks.on_session_ended(params);
            }
            AclpEvent::RunFinished(params) => {
                if !captured_model_output && let Some(text) = assistant_text_from_payload(&payload)
                {
                    hooks.capture_assistant(&params.session_id, text, workspace.clone());
                }
            }
            AclpEvent::ToolRequested(_)
            | AclpEvent::AgentStarted(_)
            | AclpEvent::AgentFinished(_) => {}
        }
    }

    let rendered = adapter.render(&event, &outcome, Some(&effective_payload));
    json_response(StatusCode::OK, &render_json_body(rendered))
}

async fn forward_to_aclp(
    req: Request<Incoming>,
    internal_addr: SocketAddr,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map_or("/aclp", |pq| pq.as_str())
        .to_owned();
    let req_headers: Vec<(HeaderName, header::HeaderValue)> = req
        .headers()
        .iter()
        .filter(|(k, _)| !is_hop_by_hop(k) && *k != header::HOST)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    let body_bytes = match read_body_limited(req.into_body(), MAX_ACLP_PROXY_BYTES).await {
        Ok(bytes) => bytes,
        Err((status, msg)) => return error_response(status, msg),
    };

    let Ok(stream) = TcpStream::connect(internal_addr).await else {
        return error_response(StatusCode::BAD_GATEWAY, "internal aclp server unavailable");
    };
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await
    else {
        return error_response(StatusCode::BAD_GATEWAY, "internal aclp handshake failed");
    };
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(header::HOST, internal_addr.to_string());
    for (k, v) in req_headers {
        builder = builder.header(k, v);
    }
    let Ok(forwarded) = builder.body(Full::new(body_bytes)) else {
        return error_response(StatusCode::BAD_REQUEST, "invalid forwarded request");
    };

    let Ok(resp) = sender.send_request(forwarded).await else {
        return error_response(StatusCode::BAD_GATEWAY, "internal aclp request failed");
    };

    let status = resp.status();
    let resp_headers: Vec<(HeaderName, header::HeaderValue)> = resp
        .headers()
        .iter()
        .filter(|(k, _)| !is_hop_by_hop(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let resp_bytes = match resp.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return error_response(StatusCode::BAD_GATEWAY, "internal aclp response error");
        }
    };

    let mut out = Response::builder().status(status);
    for (k, v) in resp_headers {
        out = out.header(k, v);
    }
    out.body(Full::new(resp_bytes))
        .unwrap_or_else(|_| error_response(StatusCode::INTERNAL_SERVER_ERROR, "response error"))
}

async fn route(
    req: Request<Incoming>,
    internal_addr: SocketAddr,
    hooks: Arc<Hooks>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_owned();
    if path == "/aclp" || path == "/.well-known/aclp" {
        return Ok(forward_to_aclp(req, internal_addr).await);
    }
    if let Some(rest) = path.strip_prefix("/aclp/hooks/") {
        let harness = rest.strip_suffix('/').unwrap_or(rest);
        if harness.is_empty() || harness.contains('/') {
            return Ok(error_response(StatusCode::NOT_FOUND, "not found"));
        }
        if req.method() != Method::POST {
            let mut resp = error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
            if let Ok(allow) = header::HeaderValue::from_str("POST") {
                resp.headers_mut().insert(header::ALLOW, allow);
            }
            return Ok(resp);
        }
        return Ok(handle_native_hook(harness, req, &hooks).await);
    }
    Ok(error_response(StatusCode::NOT_FOUND, "not found"))
}

pub(super) async fn serve_front(
    listener: TcpListener,
    internal_addr: SocketAddr,
    hooks: Arc<Hooks>,
    shutdown: impl Future<Output = ()>,
) {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            () = &mut shutdown => {
                let _ = shutdown_tx.send(true);
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    continue;
                };
                let hooks = Arc::clone(&hooks);
                let mut conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req| {
                        route(req, internal_addr, Arc::clone(&hooks))
                    });
                    let conn = http1::Builder::new().serve_connection(TokioIo::new(stream), svc);
                    tokio::pin!(conn);
                    tokio::select! {
                        res = &mut conn => {
                            if let Err(e) = res {
                                eprintln!("bfm-worker: http: {e}");
                            }
                        }
                        _ = conn_shutdown.changed() => {
                            conn.as_mut().graceful_shutdown();
                            let _ = tokio::time::timeout(Duration::from_secs(2), conn).await;
                        }
                    }
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_named_aliases_and_rejects_unknown_or_mcp_only_harnesses() {
        assert_eq!(resolve_harness("claude-code"), Some(HarnessId::ClaudeCode));
        assert_eq!(resolve_harness("continue"), Some(HarnessId::Continue));
        assert_eq!(resolve_harness("copilot"), Some(HarnessId::CopilotCli));
        assert_eq!(resolve_harness("copilot-cli"), Some(HarnessId::CopilotCli));
        assert_eq!(resolve_harness("cursor"), Some(HarnessId::Cursor));
        assert_eq!(resolve_harness("codex"), Some(HarnessId::Codex));
        assert_eq!(resolve_harness("gemini-cli"), Some(HarnessId::GeminiCli));
        assert_eq!(resolve_harness("droid"), Some(HarnessId::Droid));
        assert_eq!(resolve_harness("zed"), None);
        assert_eq!(resolve_harness("claude-desktop"), None);
        assert_eq!(resolve_harness("unknown-harness"), None);
    }

    #[test]
    fn extracts_event_from_query_before_body_fields() {
        let body = json!({"hook_event_name": "Stop", "event": "SessionEnd"});
        assert_eq!(
            extract_event_name(Some("event=UserPromptSubmit"), &body).as_deref(),
            Some("UserPromptSubmit")
        );
        assert_eq!(extract_event_name(None, &body).as_deref(), Some("Stop"));
        assert_eq!(
            extract_event_name(None, &json!({"event": "userPromptTransformed"})).as_deref(),
            Some("userPromptTransformed")
        );
        assert_eq!(extract_event_name(None, &json!({})), None);
    }
}
