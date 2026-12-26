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

use super::session::{SessionScope, Workspace};
use super::{
    Hooks, harness_supports_session_context, harness_supports_tool_context, is_capture_only_value,
    reply_text,
};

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

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let lhs = a.get(i).copied().unwrap_or(0);
        let rhs = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(lhs ^ rhs);
    }
    diff == 0
}

fn bearer_matches(auth_header: Option<&str>, expected: Option<&str>) -> bool {
    let Some(token) = expected else {
        return true;
    };
    let Some(raw) = auth_header else {
        return false;
    };
    let mut parts = raw.splitn(2, char::is_whitespace);
    let Some(scheme) = parts.next() else {
        return false;
    };
    let Some(presented) = parts.next().map(str::trim) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer")
        && constant_time_eq(presented.as_bytes(), token.as_bytes())
}

fn is_authorized(req: &Request<Incoming>, expected: Option<&str>) -> bool {
    let raw = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    bearer_matches(raw, expected)
}

fn method_not_allowed(allow_val: &str) -> Response<Full<Bytes>> {
    let mut resp = error_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed");
    if let Ok(allow) = header::HeaderValue::from_str(allow_val) {
        resp.headers_mut().insert(header::ALLOW, allow);
    }
    resp
}

fn is_capture_only_request(query: Option<&str>, payload: &Value) -> bool {
    if is_capture_only_value(payload) {
        return true;
    }
    if let Some(q) = query
        && let Ok(parsed) = url::Url::parse(&format!("http://localhost/?{q}"))
        && let Some((_, val)) = parsed
            .query_pairs()
            .find(|(k, _)| k == "capture_only" || k == "captureOnly")
    {
        let trimmed = val.trim();
        return trimmed.is_empty()
            || trimmed == "1"
            || trimmed.eq_ignore_ascii_case("true")
            || trimmed.eq_ignore_ascii_case("yes");
    }
    false
}

const SESSION_ID_KEYS: &[&str] = &[
    "sessionId",
    "session_id",
    "sessionKey",
    "session_key",
    "conversationId",
    "conversation_id",
    "trajectory_id",
    "sessionID",
    "threadId",
    "thread_id",
    "task_id",
];

const ASSISTANT_FALLBACK_EVENTS: &[&str] = &[
    "llm_output",
    "agent_end",
    "message_end",
    "afterAgentResponse",
    "post_llm_call",
    "post_cascade_response",
    "agentStop",
    "AgentStop",
    "agent.end",
    "run.after",
    "AfterAgentEnd",
    "TurnEnd",
    "Stop",
    "stop",
    "SubagentStop",
    "subagentStop",
];

fn session_id_from_object(obj: &serde_json::Map<String, Value>) -> Option<String> {
    for key in SESSION_ID_KEYS {
        if let Some(val) = obj
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn session_id_from_payload(payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    session_id_from_object(obj).or_else(|| {
        obj.get("ctx")
            .and_then(Value::as_object)
            .and_then(session_id_from_object)
    })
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

const TRANSCRIPT_PATH_KEYS: &[&str] = &[
    "transcript_path",
    "transcriptPath",
    "agent_transcript_path",
    "agentTranscriptPath",
];

fn strip_transcript_paths(payload: &mut Value) {
    if let Some(obj) = payload.as_object_mut() {
        for key in TRANSCRIPT_PATH_KEYS {
            obj.remove(*key);
        }
        if let Some(ctx) = obj.get_mut("ctx").and_then(Value::as_object_mut) {
            for key in TRANSCRIPT_PATH_KEYS {
                ctx.remove(*key);
            }
        }
    }
}

fn non_empty_trimmed_value(val: &Value) -> Option<Value> {
    val.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Value::String(s.to_owned()))
}

fn openclaw_lookup<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null()).or_else(|| {
        obj.get("ctx")
            .and_then(Value::as_object)
            .and_then(|ctx| ctx.get(key))
            .filter(|v| !v.is_null())
    })
}

fn openclaw_promote_str(obj: &mut serde_json::Map<String, Value>, target: &str, keys: &[&str]) {
    if obj.get(target).and_then(non_empty_trimmed_value).is_some() {
        return;
    }
    let found = keys
        .iter()
        .find_map(|key| openclaw_lookup(obj, key).and_then(non_empty_trimmed_value));
    if let Some(val) = found {
        obj.insert(target.to_owned(), val);
    }
}

fn openclaw_promote_val(obj: &mut serde_json::Map<String, Value>, target: &str, keys: &[&str]) {
    if obj.get(target).is_some_and(|v| !v.is_null()) {
        return;
    }
    let found = keys
        .iter()
        .find_map(|key| openclaw_lookup(obj, key).cloned());
    if let Some(val) = found {
        obj.insert(target.to_owned(), val);
    }
}

fn extract_openclaw_error(val: &Value) -> Option<Value> {
    match val {
        Value::Null | Value::Bool(false) => None,
        Value::Bool(true) => Some(Value::Bool(true)),
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| Value::String(trimmed.to_owned()))
        }
        Value::Object(map) => {
            if let Some(msg) = map
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(Value::String(msg.to_owned()));
            }
            if map.is_empty() {
                return None;
            }
            serde_json::to_string(val)
                .ok()
                .filter(|s| !s.is_empty())
                .map(Value::String)
        }
        other => serde_json::to_string(other)
            .ok()
            .filter(|s| !s.is_empty())
            .map(Value::String),
    }
}

fn normalize_openclaw_payload(obj: &mut serde_json::Map<String, Value>) {
    openclaw_promote_str(
        obj,
        "sessionId",
        &["sessionId", "sessionKey", "session_key", "session_id"],
    );
    openclaw_promote_str(obj, "prompt", &["prompt"]);
    openclaw_promote_str(obj, "toolName", &["toolName", "tool_name", "tool"]);
    openclaw_promote_str(obj, "toolCallId", &["toolCallId", "tool_call_id"]);
    openclaw_promote_str(obj, "reason", &["reason", "trigger"]);
    openclaw_promote_val(obj, "params", &["params", "tool_input", "arguments"]);
    openclaw_promote_val(obj, "result", &["result"]);

    let raw_error = obj
        .get("error")
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| {
            obj.get("ctx")
                .and_then(Value::as_object)
                .and_then(|ctx| ctx.get("error"))
                .filter(|v| !v.is_null())
                .cloned()
        });
    match raw_error.as_ref().and_then(extract_openclaw_error) {
        Some(normalized_err) => {
            obj.insert("error".to_owned(), normalized_err);
        }
        None => {
            obj.remove("error");
        }
    }
}

fn select_adapter_and_payload(
    harness_id: HarnessId,
    event: &str,
    payload: &Value,
) -> (&'static dyn Adapter, Value) {
    if harness_id == HarnessId::Openclaw {
        let mut normalized = payload.clone();
        if let Some(obj) = normalized.as_object_mut() {
            normalize_openclaw_payload(obj);
        }
        return (adapter_for(harness_id), normalized);
    }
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

fn text_from_message_content(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                match item {
                    Value::String(s) => {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            parts.push(trimmed.to_owned());
                        }
                    }
                    Value::Object(map) => {
                        let block_type = map.get("type").and_then(Value::as_str);
                        if matches!(block_type, None | Some("text" | "output_text"))
                            && let Some(text) = map
                                .get("text")
                                .or_else(|| map.get("content"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        {
                            parts.push(text.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        _ => None,
    }
}

fn text_from_output_value(value: &Value) -> Option<String> {
    if let Some(text) = text_from_message_content(value) {
        return Some(text);
    }
    let map = value.as_object()?;
    if let Some(text) = map
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(text.to_owned());
    }
    map.get("content").and_then(text_from_message_content)
}

fn assistant_text_from_message(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    let m = value.as_object()?;
    if m.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    if let Some(text) = m.get("content").and_then(text_from_message_content) {
        return Some(text);
    }
    m.get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn assistant_text_from_payload(payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    for key in [
        "last_assistant_message",
        "last-assistant-message",
        "lastAssistantMessage",
        "assistant_message",
        "assistantMessage",
        "assistant_response",
        "final_response",
        "response",
        "text",
    ] {
        if let Some(val) = obj.get(key).and_then(text_from_output_value) {
            return Some(val);
        }
    }
    for key in ["assistantTexts", "assistant_texts"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            let parts: Vec<&str> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !parts.is_empty() {
                return Some(parts.join("\n"));
            }
        }
    }
    if let Some(text) = obj
        .get("tool_info")
        .and_then(Value::as_object)
        .and_then(|ti| ti.get("response"))
        .and_then(text_from_output_value)
    {
        return Some(text);
    }
    if let Some(text) = obj.get("output").and_then(text_from_output_value) {
        return Some(text);
    }
    if let Some(text) = obj.get("message").and_then(assistant_text_from_message) {
        return Some(text);
    }
    if let Some(messages) = obj.get("messages").and_then(Value::as_array) {
        for msg in messages.iter().rev() {
            if msg.is_object()
                && let Some(text) = assistant_text_from_message(msg)
            {
                return Some(text);
            }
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

fn scope_for_harness(
    harness_id: HarnessId,
    payload: &Value,
    fallback_sid: Option<&str>,
) -> Option<SessionScope> {
    let mut scope = SessionScope::from_value(payload, fallback_sid);
    if harness_id == HarnessId::Openclaw {
        match scope.as_mut() {
            Some(sc) => sc.is_openclaw = true,
            None => {
                scope = Some(SessionScope {
                    is_openclaw: true,
                    ..SessionScope::default()
                });
            }
        }
    }
    scope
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

    let traceparent = req
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok());
    let tracestate = req
        .headers()
        .get("tracestate")
        .and_then(|v| v.to_str().ok());
    let trace = hooks.meta.telemetry.extract_trace(traceparent, tracestate);
    let started = std::time::Instant::now();
    let start_ns = if trace.sampled && hooks.meta.telemetry.has_exporter() {
        crate::telemetry::now_unix_nanos()
    } else {
        0
    };
    let mut resp = crate::telemetry::scope(
        Arc::clone(&hooks.meta.telemetry),
        trace.clone(),
        async {
            let query = req.uri().query().map(str::to_owned);
            let body_bytes = match read_body_limited(req.into_body(), MAX_HOOK_BODY_BYTES).await {
                Ok(bytes) => bytes,
                Err((status, msg)) => return (error_response(status, msg), None),
            };

            let payload: Value = match serde_json::from_slice::<Value>(&body_bytes) {
                Ok(val) if val.is_object() => val,
                Ok(_) => {
                    return (
                        error_response(
                            StatusCode::BAD_REQUEST,
                            "hook payload must be a JSON object",
                        ),
                        None,
                    );
                }
                Err(_) => {
                    return (
                        error_response(StatusCode::BAD_REQUEST, "invalid JSON body"),
                        None,
                    );
                }
            };

            let Some(event) = extract_event_name(query.as_deref(), &payload) else {
                return (
                    error_response(
                        StatusCode::BAD_REQUEST,
                        "missing hook event name (pass ?event=... or hook_event_name/event in JSON body)",
                    ),
                    None,
                );
            };

            let workspace = Workspace::from_hook_payload(&payload);
            let fallback_sid = session_id_from_payload(&payload);
            let scope = scope_for_harness(harness_id, &payload, fallback_sid.as_deref());
            let (adapter, mut effective_payload) =
                select_adapter_and_payload(harness_id, &event, &payload);
            let capture_only = is_capture_only_request(query.as_deref(), &payload)
                || adapter.support() != Support::Lifecycle;
            strip_transcript_paths(&mut effective_payload);
            let messages = adapter.map_event(&event, &effective_payload, None);

            let mut outcome = Outcome::default();
            let mut warnings: Vec<String> = Vec::new();
            let mut captured_model_output = false;
            let mut run_finished_session: Option<String> = None;

            let allow_curate = !capture_only;
            let allow_session_drain = allow_curate && harness_supports_session_context(harness_id);
            let allow_tool_drain = allow_curate && harness_supports_tool_context(harness_id);
            let harness = Some(harness_id.as_str());

            for msg in &messages {
                match &msg.event {
                    AclpEvent::SessionStarted(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        let reply = hooks
                            .on_session_started(
                                params,
                                workspace.clone(),
                                scope.clone(),
                                allow_session_drain,
                                allow_curate,
                            )
                            .await;
                        outcome
                            .context
                            .extend(reply.context.into_iter().map(|c| c.content));
                        warnings.extend(
                            reply
                                .warnings
                                .into_iter()
                                .map(|w| w.trim().to_owned())
                                .filter(|w| !w.is_empty()),
                        );
                    }
                    AclpEvent::InputSubmitted(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        match hooks
                            .on_input_submitted(
                                params,
                                workspace.clone(),
                                scope.clone(),
                                capture_only,
                                allow_curate,
                            )
                            .await
                        {
                            Ok(reply) => {
                                outcome
                                    .context
                                    .extend(reply.context.into_iter().map(|c| c.content));
                                warnings.extend(
                                    reply
                                        .warnings
                                        .into_iter()
                                        .map(|w| w.trim().to_owned())
                                        .filter(|w| !w.is_empty()),
                                );
                            }
                            Err(e) => {
                                eprintln!("superaligned-worker: http hook {harness_name}: {e}");
                            }
                        }
                    }
                    AclpEvent::ToolFinished(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        let reply = hooks.on_tool_finished(
                            params,
                            workspace.clone(),
                            scope.clone(),
                            allow_tool_drain,
                            allow_curate,
                        );
                        outcome
                            .context
                            .extend(reply.context.into_iter().map(|c| c.content));
                    }
                    AclpEvent::ModelFinished(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        if reply_text(params).is_some() {
                            captured_model_output = true;
                        }
                        hooks.on_model_finished(params, workspace.clone(), scope.clone());
                    }
                    AclpEvent::ContextCompactionRequested(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        hooks.on_compaction_requested(params, workspace.clone(), scope.clone());
                    }
                    AclpEvent::SessionEnded(params) => {
                        hooks.on_session_ended(params);
                    }
                    AclpEvent::RunFinished(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        hooks.record_session_metadata(
                            &params.session_id,
                            workspace.clone(),
                            scope.clone(),
                        );
                        run_finished_session = Some(params.session_id.clone());
                    }
                    AclpEvent::ToolRequested(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        let reply = hooks
                            .on_tool_requested(
                                params,
                                workspace.clone(),
                                scope.clone(),
                                allow_tool_drain,
                            )
                            .await;
                        outcome
                            .context
                            .extend(reply.context.into_iter().map(|c| c.content));
                    }
                    AclpEvent::AgentStarted(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        hooks.record_session_metadata(
                            &params.session_id,
                            workspace.clone(),
                            scope.clone(),
                        );
                    }
                    AclpEvent::AgentFinished(params) => {
                        hooks.set_session_harness(&params.session_id, harness);
                        hooks.record_session_metadata(
                            &params.session_id,
                            workspace.clone(),
                            scope.clone(),
                        );
                    }
                }
            }

            if !captured_model_output && let Some(text) = assistant_text_from_payload(&payload) {
                let fallback_session = run_finished_session.or_else(|| {
                    ASSISTANT_FALLBACK_EVENTS
                        .contains(&event.as_str())
                        .then(|| session_id_from_payload(&effective_payload))
                        .flatten()
                });
                if let Some(sid) = fallback_session {
                    hooks.set_session_harness(&sid, harness);
                    hooks.capture_assistant(&sid, text, workspace, scope);
                }
            }

            if !warnings.is_empty() {
                outcome.failed = Some(warnings.join("; "));
            }
            let rendered = adapter.render(&event, &outcome, Some(&effective_payload));
            (
                json_response(StatusCode::OK, &render_json_body(rendered)),
                Some(event),
            )
        },
    )
    .await;
    let event_label = resp.1.as_deref().unwrap_or("unknown");
    let status = resp.0.status().as_u16();
    let outcome_label = if status < 400 { "ok" } else { "error" };
    hooks.meta.telemetry.metrics().record_hook(
        harness_id.as_str(),
        event_label,
        outcome_label,
        started.elapsed().as_secs_f64(),
    );
    if trace.sampled && hooks.meta.telemetry.has_exporter() {
        let end_ns = crate::telemetry::now_unix_nanos();
        hooks
            .meta
            .telemetry
            .emit_span(crate::telemetry::SpanRecord {
                trace_id: trace.trace_id.clone(),
                span_id: trace.span_id.clone(),
                parent_span_id: trace.parent_span_id.clone(),
                name: "worker.hook".to_owned(),
                kind: crate::telemetry::SpanKind::Server,
                start_ns,
                end_ns,
                attributes: vec![
                    (
                        "superaligned.harness".to_owned(),
                        crate::telemetry::AttrValue::Str(harness_id.as_str().to_owned()),
                    ),
                    (
                        "superaligned.event".to_owned(),
                        crate::telemetry::AttrValue::Str(event_label.to_owned()),
                    ),
                    (
                        "http.response.status_code".to_owned(),
                        crate::telemetry::AttrValue::Int(i64::from(status)),
                    ),
                ],
                status: if status >= 500 {
                    crate::telemetry::SpanStatus::Error
                } else {
                    crate::telemetry::SpanStatus::Ok
                },
                status_message: None,
            });
    }
    if let Ok(v) = header::HeaderValue::from_str(&trace.to_traceparent()) {
        resp.0.headers_mut().insert("traceparent", v);
    }
    resp.0
}

fn handle_metrics(hooks: &Hooks, head_only: bool) -> Response<Full<Bytes>> {
    let stats = hooks.buf.stats();
    let curator = hooks.curator.metrics_snapshot();
    let body_text = hooks
        .meta
        .telemetry
        .metrics()
        .render(&crate::telemetry::LiveWorkerSnapshot {
            provider: hooks.meta.provider.clone(),
            spool_sessions: stats.spool_sessions,
            spool_turns: stats.spool_turns,
            failed_turns: stats.failed_turns,
            curator_runs: curator.runs,
            curator_delivered: curator.delivered,
            curator_errors: curator.errors,
            curator_timeouts: curator.timeouts,
        });
    let len = body_text.len();
    let bytes = if head_only {
        Bytes::new()
    } else {
        Bytes::from(body_text)
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            crate::telemetry::PROMETHEUS_CONTENT_TYPE,
        )
        .header(header::CONTENT_LENGTH, len)
        .body(Full::new(bytes))
        .unwrap_or_else(|_| error_response(StatusCode::INTERNAL_SERVER_ERROR, "metrics error"))
}

fn handle_healthz(hooks: &Hooks) -> Response<Full<Bytes>> {
    let stats = hooks.buf.stats();
    let curator = hooks.curator.metrics_snapshot();
    json_response(
        StatusCode::OK,
        &json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "provider": hooks.meta.provider,
            "model": hooks.meta.model,
            "default_graph": hooks.meta.default_graph,
            "spool_sessions": stats.spool_sessions,
            "spool_turns": stats.spool_turns,
            "failed_turns": stats.failed_turns,
            "features": {
                "curator": curator.mode,
                "mid_turn_injection": hooks.meta.mid_turn_injection,
                "session_dedup": hooks.meta.session_dedup,
                "session_instructions": hooks.meta.session_instructions,
                "strict_workspace": hooks.meta.strict_workspace,
                "include_playbooks": hooks.meta.include_playbooks,
                "playbook_index": hooks.meta.playbook_index,
                "min_relevance": hooks.meta.min_relevance,
                "holdout_rate": hooks.meta.holdout_rate,
                "usefulness_signal": hooks.meta.usefulness_signal,
                "inject_max_items": hooks.meta.inject_max_items,
                "inject_max_tokens": hooks.meta.inject_max_tokens,
                "inject_min_score": hooks.meta.inject_min_score,
                "inject_playbook_max_tokens": hooks.meta.inject_playbook_max_tokens,
                "session_dedup_turns": hooks.meta.session_dedup_turns,
                "learning": hooks.meta.learning.enabled,
            },
            "learning": {
                "enabled": hooks.meta.learning.enabled,
                "off_reason": hooks.buf.is_off().then(aclp_hooks::cloud::learning_off),
                "correction_detection": hooks.meta.learning.correction_detection,
                "inferred_corroboration": hooks.meta.learning.inferred_corroboration,
                "consolidation": hooks.meta.learning.consolidation,
                "playbooks": hooks.meta.learning.playbooks,
                "consolidation_interval_secs": hooks.meta.learning.consolidation_interval_secs,
                "consolidation_batch_limit": hooks.meta.learning.consolidation_batch_limit,
                "corroboration_threshold": hooks.meta.learning.corroboration_threshold,
            },
            "curator": curator,
        }),
    )
}

fn handle_retry(hooks: &Hooks) -> Response<Full<Bytes>> {
    match hooks.buf.requeue_failed() {
        Ok(r) => {
            if r.turns > 0 {
                hooks.wake.notify_one();
            }
            json_response(StatusCode::OK, &json!(r))
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

async fn handle_readyz(hooks: &Hooks) -> Response<Full<Bytes>> {
    match hooks
        .client
        .with_timeout(Duration::from_secs(5))
        .health()
        .await
    {
        Ok(h) if h.ok => json_response(StatusCode::OK, &json!({ "ok": true })),
        Ok(_) => json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "ok": false, "error": "engine reported not ok" }),
        ),
        Err(e) => json_response(
            StatusCode::SERVICE_UNAVAILABLE,
            &json!({ "ok": false, "error": e.to_string() }),
        ),
    }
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
    peer: SocketAddr,
    internal_addr: SocketAddr,
    hooks: Arc<Hooks>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_owned();
    if path == "/healthz" {
        if req.method() != Method::GET {
            return Ok(method_not_allowed("GET"));
        }
        return Ok(handle_healthz(&hooks));
    }
    if path == "/readyz" {
        if req.method() != Method::GET {
            return Ok(method_not_allowed("GET"));
        }
        return Ok(handle_readyz(&hooks).await);
    }
    if path == "/metrics" {
        if hooks.meta.aclp_token.is_some() {
            if !is_authorized(&req, hooks.meta.aclp_token.as_deref()) {
                return Ok(error_response(StatusCode::UNAUTHORIZED, "unauthorized"));
            }
        } else if !peer.ip().to_canonical().is_loopback() {
            return Ok(error_response(StatusCode::FORBIDDEN, "forbidden"));
        }
        if req.method() != Method::GET && req.method() != Method::HEAD {
            return Ok(method_not_allowed("GET, HEAD"));
        }
        return Ok(handle_metrics(&hooks, req.method() == Method::HEAD));
    }
    if path == "/retry" {
        if !peer.ip().to_canonical().is_loopback() {
            return Ok(error_response(StatusCode::FORBIDDEN, "forbidden"));
        }
        if !is_authorized(&req, hooks.meta.aclp_token.as_deref()) {
            return Ok(error_response(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
        if req.method() != Method::POST {
            return Ok(method_not_allowed("POST"));
        }
        return Ok(handle_retry(&hooks));
    }
    if path == "/.well-known/aclp" {
        return Ok(forward_to_aclp(req, internal_addr).await);
    }
    if path == "/aclp" {
        if !is_authorized(&req, hooks.meta.aclp_token.as_deref()) {
            return Ok(error_response(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
        return Ok(forward_to_aclp(req, internal_addr).await);
    }
    if let Some(rest) = path.strip_prefix("/aclp/hooks/") {
        let harness = rest.strip_suffix('/').unwrap_or(rest);
        if harness.is_empty() || harness.contains('/') {
            return Ok(error_response(StatusCode::NOT_FOUND, "not found"));
        }
        if !is_authorized(&req, hooks.meta.aclp_token.as_deref()) {
            return Ok(error_response(StatusCode::UNAUTHORIZED, "unauthorized"));
        }
        if req.method() != Method::POST {
            return Ok(method_not_allowed("POST"));
        }
        return Ok(handle_native_hook(harness, req, &hooks).await);
    }
    Ok(error_response(StatusCode::NOT_FOUND, "not found"))
}

async fn route_metrics_only(
    req: Request<Incoming>,
    hooks: Arc<Hooks>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path();
    let method = req.method();
    match path {
        "/metrics" => {
            if method != Method::GET && method != Method::HEAD {
                return Ok(method_not_allowed("GET, HEAD"));
            }
            Ok(handle_metrics(&hooks, method == Method::HEAD))
        }
        "/healthz" => {
            if method != Method::GET && method != Method::HEAD {
                return Ok(method_not_allowed("GET, HEAD"));
            }
            Ok(handle_healthz(&hooks))
        }
        "/readyz" => {
            if method != Method::GET && method != Method::HEAD {
                return Ok(method_not_allowed("GET, HEAD"));
            }
            Ok(handle_readyz(&hooks).await)
        }
        _ => Ok(error_response(StatusCode::NOT_FOUND, "not found")),
    }
}

pub(super) async fn serve_metrics_listener(
    listener: TcpListener,
    hooks: Arc<Hooks>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    continue;
                };
                let hooks = Arc::clone(&hooks);
                let mut conn_shutdown = shutdown.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req| route_metrics_only(req, Arc::clone(&hooks)));
                    let conn = http1::Builder::new().serve_connection(TokioIo::new(stream), svc);
                    tokio::pin!(conn);
                    tokio::select! {
                        _ = &mut conn => {}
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

pub(super) async fn serve_front(
    listener: TcpListener,
    internal_addr: SocketAddr,
    hooks: Arc<Hooks>,
    metrics_listener: Option<TcpListener>,
    shutdown: impl Future<Output = ()>,
) {
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let metrics_task = metrics_listener.map(|ml| {
        tokio::spawn(serve_metrics_listener(
            ml,
            Arc::clone(&hooks),
            shutdown_rx.clone(),
        ))
    });
    tokio::pin!(shutdown);

    loop {
        tokio::select! {
            () = &mut shutdown => {
                let _ = shutdown_tx.send(true);
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else {
                    continue;
                };
                let hooks = Arc::clone(&hooks);
                let mut conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req| {
                        route(req, peer, internal_addr, Arc::clone(&hooks))
                    });
                    let conn = http1::Builder::new().serve_connection(TokioIo::new(stream), svc);
                    tokio::pin!(conn);
                    tokio::select! {
                        res = &mut conn => {
                            if let Err(e) = res {
                                eprintln!("superaligned-worker: http: {e}");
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
    if let Some(task) = metrics_task {
        let _ = task.await;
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
        assert_eq!(resolve_harness("gemini-cli"), None);
        assert_eq!(resolve_harness("antigravity"), Some(HarnessId::Antigravity));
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

    #[test]
    fn extracts_assistant_text_from_openclaw_agent_end_and_llm_output_shapes() {
        assert_eq!(
            assistant_text_from_payload(&json!({"assistantMessage": "Done."})).as_deref(),
            Some("Done.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"text": "Plain reply."})).as_deref(),
            Some("Plain reply.")
        );
        assert_eq!(
            assistant_text_from_payload(
                &json!({"assistantTexts": ["", "Part one.", " Part two. "]})
            )
            .as_deref(),
            Some("Part one.\nPart two.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({
                "messages": [
                    {"role": "user", "content": "Hi"},
                    {"role": "assistant", "content": "Earlier reply"},
                    {"role": "assistant", "content": [
                        {"type": "text", "text": "Final answer"},
                        {"type": "tool_use", "name": "exec"}
                    ]},
                    {"role": "assistant", "content": [{"type": "tool_use", "name": "message"}]}
                ]
            }))
            .as_deref(),
            Some("Final answer")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"assistant_response": "Hermes answer."}))
                .as_deref(),
            Some("Hermes answer.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"final_response": "Copilot answer."})).as_deref(),
            Some("Copilot answer.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"tool_info": {"response": "Windsurf answer."}}))
                .as_deref(),
            Some("Windsurf answer.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"output": {"text": "Structured output."}}))
                .as_deref(),
            Some("Structured output.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"output": "Plain output."})).as_deref(),
            Some("Plain output.")
        );
        assert_eq!(
            assistant_text_from_payload(
                &json!({"message": {"role": "assistant", "content": [{"type": "output_text", "text": "Pi reply."}]}})
            )
            .as_deref(),
            Some("Pi reply.")
        );
        assert_eq!(
            assistant_text_from_payload(
                &json!({"message": {"role": "user", "content": "Ignored"}})
            ),
            None
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"message": "Direct assistant message."}))
                .as_deref(),
            Some("Direct assistant message.")
        );
        for (key, val) in [
            ("conversationId", "c1"),
            ("trajectory_id", "t1"),
            ("sessionID", "oc1"),
            ("thread_id", "th1"),
            ("task_id", "tk1"),
        ] {
            assert_eq!(
                session_id_from_payload(&json!({key: val})).as_deref(),
                Some(val),
                "{key}"
            );
        }
        assert_eq!(assistant_text_from_payload(&json!({})), None);
    }

    #[test]
    fn detects_capture_only_from_query_or_body_and_verifies_bearer_auth() {
        assert!(is_capture_only_request(
            Some("event=before_prompt_build&capture_only=1"),
            &json!({})
        ));
        assert!(is_capture_only_request(
            Some("captureOnly=true"),
            &json!({})
        ));
        assert!(is_capture_only_request(None, &json!({"captureOnly": true})));
        assert!(is_capture_only_request(
            None,
            &json!({"capture_only": true})
        ));
        assert!(!is_capture_only_request(
            Some("event=before_prompt_build"),
            &json!({})
        ));
        assert!(!is_capture_only_request(Some("capture_only=0"), &json!({})));

        assert!(bearer_matches(None, None));
        assert!(bearer_matches(Some("Bearer secret-1"), Some("secret-1")));
        assert!(bearer_matches(Some("bearer secret-1"), Some("secret-1")));
        assert!(!bearer_matches(None, Some("secret-1")));
        assert!(!bearer_matches(Some("Bearer wrong"), Some("secret-1")));
        assert!(!bearer_matches(Some("Basic secret-1"), Some("secret-1")));
        assert_eq!(resolve_harness("openclaw"), Some(HarnessId::Openclaw));
    }

    #[test]
    fn scope_for_harness_marks_only_openclaw_and_extracts_codex_assistant_keys() {
        let cc_scope = scope_for_harness(
            HarnessId::ClaudeCode,
            &json!({"session_id": "cc-1", "agent_id": "af8a52806d25aaf77"}),
            Some("cc-1"),
        )
        .unwrap_or_else(|| panic!("expected claude subagent scope"));
        assert!(!cc_scope.is_openclaw);
        assert_eq!(cc_scope.agent_id.as_deref(), Some("af8a52806d25aaf77"));

        let oc_scope = scope_for_harness(
            HarnessId::Openclaw,
            &json!({"sessionId": "oc-1", "agentId": "main"}),
            Some("oc-1"),
        )
        .unwrap_or_else(|| panic!("expected openclaw scope"));
        assert!(oc_scope.is_openclaw);
        assert_eq!(oc_scope.agent_id.as_deref(), Some("main"));

        assert_eq!(
            assistant_text_from_payload(&json!({"last-assistant-message": "Codex reply."}))
                .as_deref(),
            Some("Codex reply.")
        );
        assert_eq!(
            assistant_text_from_payload(&json!({"lastAssistantMessage": "Camel reply."}))
                .as_deref(),
            Some("Camel reply.")
        );
        assert!(ASSISTANT_FALLBACK_EVENTS.contains(&"SubagentStop"));
        assert!(ASSISTANT_FALLBACK_EVENTS.contains(&"subagentStop"));
    }

    #[test]
    fn http_hook_strips_transcript_paths_before_adapter_mapping() {
        let dir = std::env::temp_dir().join(format!(
            "superaligned-worker-http-tx-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let secret_file = dir.join("secret.jsonl");
        std::fs::write(
            &secret_file,
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"content\":[{\"type\":\"text\",\"text\":\"SERVER_SECRET_DATA\"}]}}\n",
        )
        .unwrap_or_else(|e| panic!("write secret: {e}"));
        let path_str = secret_file.to_string_lossy().into_owned();

        let payload = json!({
            "hook_event_name": "Stop",
            "session_id": "cc-http-1",
            "transcript_path": path_str,
            "transcriptPath": path_str,
            "agent_transcript_path": path_str,
            "agentTranscriptPath": path_str,
            "ctx": {
                "transcript_path": path_str,
                "agent_transcript_path": path_str
            }
        });
        let (adapter, mut effective) =
            select_adapter_and_payload(HarnessId::ClaudeCode, "Stop", &payload);
        strip_transcript_paths(&mut effective);
        assert!(effective.get("transcript_path").is_none());
        assert!(effective.get("transcriptPath").is_none());
        assert!(effective.get("agent_transcript_path").is_none());
        assert!(effective.get("agentTranscriptPath").is_none());
        assert!(effective["ctx"].get("transcript_path").is_none());
        assert!(effective["ctx"].get("agent_transcript_path").is_none());

        let stop_msgs = adapter.map_event("Stop", &effective, None);
        assert!(
            stop_msgs
                .iter()
                .all(|m| !matches!(m.event, AclpEvent::ModelFinished(_))),
            "stripped Stop payload must not read server filesystem: {stop_msgs:?}"
        );

        let subagent_payload = json!({
            "hook_event_name": "SubagentStop",
            "session_id": "cc-http-1",
            "agent_id": "af8a52806d25aaf77",
            "agent_transcript_path": path_str
        });
        let (sub_adapter, mut sub_effective) =
            select_adapter_and_payload(HarnessId::ClaudeCode, "SubagentStop", &subagent_payload);
        strip_transcript_paths(&mut sub_effective);
        let sub_msgs = sub_adapter.map_event("SubagentStop", &sub_effective, None);
        assert!(
            sub_msgs
                .iter()
                .all(|m| !matches!(m.event, AclpEvent::ModelFinished(_))),
            "stripped SubagentStop payload must not read server filesystem: {sub_msgs:?}"
        );

        let copilot_payload = json!({
            "hook_event_name": "Stop",
            "sessionId": "cp-http-1",
            "transcriptPath": path_str
        });
        let (cp_adapter, mut cp_effective) =
            select_adapter_and_payload(HarnessId::CopilotCli, "Stop", &copilot_payload);
        strip_transcript_paths(&mut cp_effective);
        let cp_msgs = cp_adapter.map_event("Stop", &cp_effective, None);
        assert!(
            cp_msgs
                .iter()
                .all(|m| !matches!(m.event, AclpEvent::ModelFinished(_))),
            "stripped Copilot Stop payload must not read server filesystem: {cp_msgs:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn openclaw_http_hook_normalization_promotes_ctx_fields_and_structured_errors() {
        let prompt_payload = json!({
            "ctx": {
                "sessionId": "s-ctx",
                "prompt": "deploy service"
            }
        });
        let (adapter, effective) =
            select_adapter_and_payload(HarnessId::Openclaw, "before_prompt_build", &prompt_payload);
        assert_eq!(effective["sessionId"], "s-ctx");
        assert_eq!(effective["prompt"], "deploy service");
        let msgs = adapter.map_event("before_prompt_build", &effective, None);
        assert_eq!(msgs.len(), 1);
        match &msgs[0].event {
            AclpEvent::InputSubmitted(p) => {
                assert_eq!(p.session_id, "s-ctx");
                assert_eq!(
                    p.content,
                    vec![aclp::events::ContentBlock::Text {
                        text: "deploy service".to_owned()
                    }]
                );
            }
            other => panic!("expected InputSubmitted, got {other:?}"),
        }

        let err_payload = json!({
            "ctx": {
                "sessionKey": "agent:main:whatsapp:dm:1",
                "toolName": "write",
                "toolCallId": "tc-9",
                "params": {"path": "/etc/passwd"},
                "result": {"ok": false},
                "error": {"message": "permission denied"}
            }
        });
        let (adapter, err_effective) =
            select_adapter_and_payload(HarnessId::Openclaw, "after_tool_call", &err_payload);
        assert_eq!(err_effective["toolName"], "write");
        assert_eq!(err_effective["toolCallId"], "tc-9");
        assert_eq!(err_effective["params"], json!({"path": "/etc/passwd"}));
        assert_eq!(err_effective["result"], json!({"ok": false}));
        assert_eq!(err_effective["error"], "permission denied");
        let err_msgs = adapter.map_event("after_tool_call", &err_effective, None);
        assert_eq!(err_msgs.len(), 1);
        match &err_msgs[0].event {
            AclpEvent::ToolFinished(p) => {
                assert_eq!(p.call.id.as_deref(), Some("tc-9"));
                assert_eq!(p.call.name, "write");
                match &p.outcome {
                    aclp::events::ToolCompletion::Failed { error, .. } => {
                        assert_eq!(
                            error.as_ref().map(|e| e.message.as_str()),
                            Some("permission denied")
                        );
                    }
                    other => panic!("expected Failed, got {other:?}"),
                }
            }
            other => panic!("expected ToolFinished, got {other:?}"),
        }
    }
}
