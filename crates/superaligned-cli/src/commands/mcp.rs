use std::time::Duration;

use serde_json::{Value, json};
use superaligned_engine::server::mcp::{
    MEMORY_READ_ONLY_ENV, is_read_only_tool_name, is_read_only_value, read_only_tool_message,
};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};

use crate::args::has;
use crate::cloud::Bearer;
use crate::commands::tool::{base_of, token_of};
use crate::harness::plan::mcp_endpoint_url;
use crate::http::{client, client_without_redirects};
use crate::result::CommandResult;
use crate::sys::Sys;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PROBE_BODY_BYTES: usize = 256 * 1024;
const MAX_ERROR_CHARS: usize = 200;
const ERR_PARSE: i64 = -32700;
const ERR_SERVER: i64 = -32000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpProbe {
    Ready,
    Unauthorized(String),
    Failed(String),
}

fn validate_probe_endpoint(endpoint: &str, token: &Bearer) -> Result<(), McpProbe> {
    if !matches!(token, Bearer::None) {
        return aclp_hooks::cloud::validate_endpoint_url("MCP endpoint URL", endpoint)
            .map(|_| ())
            .map_err(McpProbe::Failed);
    }
    let parsed = url::Url::parse(endpoint)
        .map_err(|e| McpProbe::Failed(format!("invalid MCP endpoint URL: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(McpProbe::Failed(
            "MCP endpoint URL must not embed credentials".to_owned(),
        ));
    }
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(McpProbe::Failed(
            "MCP endpoint URL must use http:// or https://".to_owned(),
        ));
    }
    Ok(())
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    let mut prev_esc = false;
                    for ch in chars.by_ref() {
                        if ch == '\x07' || (prev_esc && ch == '\\') {
                            break;
                        }
                        prev_esc = ch == '\x1b';
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("bearer ") {
        let start = pos + rel;
        let prefix_ok = start == 0
            || !input[..start]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric());
        if !prefix_ok {
            out.push_str(&input[pos..start + 7]);
            pos = start + 7;
            continue;
        }
        out.push_str(&input[pos..start]);
        out.push_str("Bearer [redacted]");
        let token_start = start + 7;
        let token_len = input[token_start..]
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | '}'))
            .unwrap_or(input.len() - token_start);
        pos = token_start + token_len;
    }
    out.push_str(&input[pos..]);
    out
}

fn sanitize_error_detail(raw: &str, sent_token: Option<&str>) -> String {
    let stripped = strip_ansi(raw);
    let mut cleaned = String::with_capacity(stripped.len());
    let mut prev_space = true;
    for ch in stripped.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let mut text = cleaned.trim().to_owned();
    if let Some(tok) = sent_token.map(str::trim).filter(|t| !t.is_empty()) {
        text = text.replace(tok, "[redacted]");
    }
    text = redact_bearer_tokens(&text);
    if text.chars().count() > MAX_ERROR_CHARS {
        let truncated: String = text.chars().take(MAX_ERROR_CHARS - 3).collect();
        return format!("{truncated}...");
    }
    text
}

enum ProbeRead {
    Rpc(Value),
    Bytes(Vec<u8>),
}

fn complete_sse_prefix(buf: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(buf).ok()?;
    let end = text
        .rfind("\r\n\r\n")
        .map(|i| i + 4)
        .into_iter()
        .chain(text.rfind("\n\n").map(|i| i + 2))
        .max()?;
    Some(&text[..end])
}

async fn read_probe_body_bounded(
    mut res: reqwest::Response,
    stop_on_sse_rpc: bool,
) -> Result<ProbeRead, McpProbe> {
    let mut buf: Vec<u8> = Vec::new();
    let read_fut = async {
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|e| McpProbe::Failed(format!("MCP response read failed: {e}")))?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_PROBE_BODY_BYTES {
                return Err(McpProbe::Failed(format!(
                    "MCP response exceeded {MAX_PROBE_BODY_BYTES} byte limit"
                )));
            }
            buf.extend_from_slice(&chunk);
            if stop_on_sse_rpc
                && let Some(prefix) = complete_sse_prefix(&buf)
                && let Some(found) = parse_sse_messages(prefix)
                    .into_iter()
                    .filter_map(|f| serde_json::from_str::<Value>(&f).ok())
                    .rev()
                    .find(is_jsonrpc_response)
            {
                return Ok(ProbeRead::Rpc(found));
            }
        }
        Ok(ProbeRead::Bytes(buf))
    };
    tokio::time::timeout(PROBE_TIMEOUT, read_fut)
        .await
        .map_err(|_| McpProbe::Failed("MCP response timed out".to_owned()))?
}

async fn send_probe_rpc(
    http: &reqwest::Client,
    endpoint: &str,
    token: &Bearer,
    session_id: Option<&str>,
    payload: &Value,
) -> Result<(Option<String>, Value), McpProbe> {
    let sent_token = token.stored();
    let body = serde_json::to_string(payload).map_err(|e| McpProbe::Failed(e.to_string()))?;
    let mut req = http
        .post(endpoint)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .timeout(PROBE_TIMEOUT)
        .body(body);
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    let res = token.send(req).await.map_err(|e| {
        if e == crate::cloud::SESSION_ENDED {
            McpProbe::Unauthorized(e)
        } else {
            McpProbe::Failed(sanitize_error_detail(
                &format!("MCP server unreachable: {e}"),
                sent_token.as_deref(),
            ))
        }
    })?;
    let next_session = res
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let status = res.status();
    let content_type = res
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_sse = content_type.contains("text/event-stream");
    let rpc = if !status.is_success() {
        let raw_bytes = match read_probe_body_bounded(res, false).await {
            Ok(ProbeRead::Bytes(b)) => b,
            Ok(ProbeRead::Rpc(_)) => Vec::new(),
            Err(_) => Vec::new(),
        };
        let text = String::from_utf8_lossy(&raw_bytes);
        let parsed = serde_json::from_str::<Value>(text.trim()).unwrap_or(Value::Null);
        let detail = sanitize_error_detail(
            &extract_http_error_detail(&parsed, status.as_u16(), &text),
            sent_token.as_deref(),
        );
        return if matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            Err(McpProbe::Unauthorized(detail))
        } else {
            Err(McpProbe::Failed(detail))
        };
    } else {
        match read_probe_body_bounded(res, is_sse).await? {
            ProbeRead::Rpc(val) => val,
            ProbeRead::Bytes(bytes) => {
                let text = String::from_utf8(bytes)
                    .map_err(|e| McpProbe::Failed(format!("invalid MCP UTF-8 response: {e}")))?;
                if is_sse {
                    parse_sse_messages(&text)
                        .into_iter()
                        .filter_map(|f| serde_json::from_str::<Value>(&f).ok())
                        .rev()
                        .find(is_jsonrpc_response)
                        .ok_or_else(|| {
                            McpProbe::Failed(format!(
                                "MCP SSE response contained no JSON-RPC payload (HTTP {})",
                                status.as_u16()
                            ))
                        })?
                } else {
                    serde_json::from_str(text.trim())
                        .map_err(|e| McpProbe::Failed(format!("invalid MCP JSON response: {e}")))?
                }
            }
        }
    };
    if let Some(err) = rpc.get("error") {
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| err.to_string(), str::to_owned);
        let detail =
            sanitize_error_detail(&format!("MCP JSON-RPC error: {msg}"), sent_token.as_deref());
        return Err(McpProbe::Failed(detail));
    }
    if rpc.get("result").is_none() {
        return Err(McpProbe::Failed("MCP response missing result".to_owned()));
    }
    Ok((next_session, rpc))
}

pub async fn probe_mcp(endpoint: &str, token: &Bearer) -> McpProbe {
    if let Err(p) = validate_probe_endpoint(endpoint, token) {
        return p;
    }
    let http = match client_without_redirects() {
        Ok(c) => c,
        Err(e) => return McpProbe::Failed(e),
    };
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "superaligned-cli",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    let (session_id, _) = match send_probe_rpc(&http, endpoint, token, None, &init).await {
        Ok(v) => v,
        Err(p) => return p,
    };
    let list = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    match send_probe_rpc(&http, endpoint, token, session_id.as_deref(), &list).await {
        Ok(_) => McpProbe::Ready,
        Err(p) => p,
    }
}

pub fn mcp_usage() -> Vec<String> {
    crate::help::for_topic("mcp")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct McpArgs {
    harness: Option<String>,
    url: Option<String>,
}

fn parse_mcp_args(argv: &[String]) -> Result<McpArgs, String> {
    let mut out = McpArgs::default();
    let mut i = 0;
    while i < argv.len() {
        let tok = argv[i].as_str();
        i += 1;
        if tok == "--url" {
            match argv.get(i) {
                Some(v) if !v.is_empty() && !v.starts_with("--") => {
                    out.url = Some(v.clone());
                    i += 1;
                }
                _ => return Err("--url requires a value".to_owned()),
            }
            continue;
        }
        if let Some(v) = tok.strip_prefix("--url=") {
            if v.is_empty() {
                return Err("--url requires a value".to_owned());
            }
            out.url = Some(v.to_owned());
            continue;
        }
        if tok.starts_with("--") {
            let name = tok.split('=').next().unwrap_or(tok);
            return Err(format!("unknown flag: {name}"));
        }
        if tok.starts_with('-') {
            return Err(format!("unknown flag: {tok}"));
        }
        if out.harness.is_some() {
            return Err(format!("unexpected argument: {tok}"));
        }
        out.harness = Some(tok.to_owned());
    }
    Ok(out)
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
    .to_string()
}

fn read_only_error_value(id: Value, tool_name: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": ERR_SERVER,
            "message": read_only_tool_message(tool_name),
            "data": {
                "code": "forbidden",
            },
        },
    })
}

fn blocked_tool_call(val: &Value) -> Option<(Option<Value>, String)> {
    if val.get("method").and_then(Value::as_str) != Some("tools/call") {
        return None;
    }
    let name = val.pointer("/params/name").and_then(Value::as_str)?;
    if is_read_only_tool_name(name) {
        return None;
    }
    Some((val.get("id").cloned(), name.to_owned()))
}

fn tool_is_read_only_entry(tool: &Value) -> bool {
    match tool
        .get("annotations")
        .and_then(|a| a.get("readOnlyHint"))
        .and_then(Value::as_bool)
    {
        Some(hint) => hint,
        None => tool
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(is_read_only_tool_name),
    }
}

fn filter_read_only_tools_response(val: &mut Value) {
    match val {
        Value::Object(map) => {
            if let Some(tools) = map
                .get_mut("result")
                .and_then(Value::as_object_mut)
                .and_then(|res| res.get_mut("tools"))
                .and_then(Value::as_array_mut)
            {
                tools.retain(tool_is_read_only_entry);
            }
        }
        Value::Array(items) => {
            for item in items {
                filter_read_only_tools_response(item);
            }
        }
        _ => {}
    }
}

fn merge_local_batch_errors(val: Value, local_batch_errors: Vec<Value>) -> Value {
    if local_batch_errors.is_empty() {
        return val;
    }
    match val {
        Value::Array(mut items) => {
            items.extend(local_batch_errors);
            Value::Array(items)
        }
        other => {
            let mut merged = vec![other];
            merged.extend(local_batch_errors);
            Value::Array(merged)
        }
    }
}

fn error_with_local_batch(
    id: Value,
    code: i64,
    message: &str,
    local_batch_errors: Vec<Value>,
) -> String {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    });
    merge_local_batch_errors(err, local_batch_errors).to_string()
}

fn transform_read_only_frame(frame: &str, read_only: bool) -> String {
    if !read_only {
        return frame.to_owned();
    }
    match serde_json::from_str::<Value>(frame) {
        Ok(mut val) => {
            filter_read_only_tools_response(&mut val);
            serde_json::to_string(&val).unwrap_or_else(|_| frame.to_owned())
        }
        Err(_) => frame.to_owned(),
    }
}

fn is_jsonrpc_response(val: &Value) -> bool {
    match val {
        Value::Object(map) => {
            map.get("jsonrpc").and_then(Value::as_str) == Some("2.0")
                && (map.contains_key("result") || map.contains_key("error"))
        }
        Value::Array(items) => !items.is_empty(),
        _ => false,
    }
}

fn parse_sse_messages(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let flush_event = |buf: &mut Vec<&str>, dst: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let joined = buf.join("\n");
        buf.clear();
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(val) = serde_json::from_str::<Value>(trimmed)
            && let Ok(compact) = serde_json::to_string(&val)
        {
            dst.push(compact);
        }
    };
    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush_event(&mut current, &mut out);
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            current.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    flush_event(&mut current, &mut out);
    out
}

fn extract_http_error_detail(val: &Value, status: u16, raw: &str) -> String {
    if let Some(msg) = val
        .pointer("/error/message")
        .or_else(|| val.get("error"))
        .or_else(|| val.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return format!("HTTP {status}: {msg}");
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {trimmed}")
    }
}

async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> Result<bool, String> {
    if let Err(e) = writer.write_all(line.as_bytes()).await {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(format!("stdout write failed: {e}"));
    }
    if let Err(e) = writer.write_all(b"\n").await {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(format!("stdout write failed: {e}"));
    }
    if let Err(e) = writer.flush().await {
        if e.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(format!("stdout flush failed: {e}"));
    }
    Ok(true)
}

pub async fn bridge_io<R, W>(
    reader: R,
    writer: W,
    endpoint: &str,
    token: &Bearer,
) -> Result<(), String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    bridge_io_with_options(reader, writer, endpoint, token, false).await
}

pub async fn bridge_io_with_options<R, W>(
    mut reader: R,
    mut writer: W,
    endpoint: &str,
    token: &Bearer,
    read_only: bool,
) -> Result<(), String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let http = client()?;
    let mut session_id: Option<String> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("stdin read failed: {e}"))?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_line = jsonrpc_error(Value::Null, ERR_PARSE, &format!("parse error: {e}"));
                if !write_line(&mut writer, &err_line).await? {
                    break;
                }
                continue;
            }
        };

        let mut local_batch_errors: Vec<Value> = Vec::new();
        let mut forward_body = trimmed.to_owned();
        let mut forward_expects_response = true;

        if read_only {
            match &parsed {
                Value::Object(_) => {
                    if let Some((id_opt, tool_name)) = blocked_tool_call(&parsed) {
                        if let Some(id) = id_opt {
                            let err_line = read_only_error_value(id, &tool_name).to_string();
                            if !write_line(&mut writer, &err_line).await? {
                                break;
                            }
                        }
                        continue;
                    }
                }
                Value::Array(items) => {
                    let mut allowed_items: Vec<Value> = Vec::new();
                    for item in items {
                        if let Some((id_opt, tool_name)) = blocked_tool_call(item) {
                            if let Some(id) = id_opt {
                                local_batch_errors.push(read_only_error_value(id, &tool_name));
                            }
                        } else {
                            allowed_items.push(item.clone());
                        }
                    }
                    if allowed_items.is_empty() {
                        if !local_batch_errors.is_empty() {
                            let err_line = Value::Array(local_batch_errors).to_string();
                            if !write_line(&mut writer, &err_line).await? {
                                break;
                            }
                        }
                        continue;
                    }
                    if allowed_items.len() != items.len() {
                        forward_expects_response = allowed_items
                            .iter()
                            .any(|item| item.as_object().is_some_and(|m| m.contains_key("id")));
                        forward_body = serde_json::to_string(&Value::Array(allowed_items))
                            .unwrap_or_else(|_| trimmed.to_owned());
                    }
                }
                _ => {}
            }
        }

        let (expects_response, request_id) = match &parsed {
            Value::Object(map) => (
                map.contains_key("id"),
                map.get("id").cloned().unwrap_or(Value::Null),
            ),
            Value::Array(items) => (
                items
                    .iter()
                    .any(|item| item.as_object().is_some_and(|m| m.contains_key("id"))),
                Value::Null,
            ),
            _ => (true, Value::Null),
        };

        let mut req = http
            .post(endpoint)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .timeout(REQUEST_TIMEOUT)
            .body(forward_body);
        if let Some(ref sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let res = match token.send(req).await {
            Ok(r) => r,
            Err(e) => {
                if expects_response {
                    let err_line = if !local_batch_errors.is_empty() && !forward_expects_response {
                        Value::Array(local_batch_errors).to_string()
                    } else {
                        let msg = format!("MCP server request failed ({endpoint}): {e}");
                        error_with_local_batch(request_id, ERR_SERVER, &msg, local_batch_errors)
                    };
                    if !write_line(&mut writer, &err_line).await? {
                        break;
                    }
                }
                continue;
            }
        };

        if let Some(sid) = res
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            session_id = Some(sid.to_owned());
        }

        let status = res.status();
        let content_type = res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let body = res.text().await.unwrap_or_default();

        if !expects_response {
            continue;
        }

        if !local_batch_errors.is_empty() && !forward_expects_response {
            let err_line = Value::Array(local_batch_errors).to_string();
            if !write_line(&mut writer, &err_line).await? {
                break;
            }
            continue;
        }

        if status == reqwest::StatusCode::ACCEPTED
            || status == reqwest::StatusCode::NO_CONTENT
            || body.trim().is_empty()
        {
            let err_line = error_with_local_batch(
                request_id,
                ERR_SERVER,
                &format!(
                    "MCP server returned empty response (HTTP {})",
                    status.as_u16()
                ),
                local_batch_errors,
            );
            if !write_line(&mut writer, &err_line).await? {
                break;
            }
            continue;
        }

        if content_type.contains("text/event-stream") {
            let frames = parse_sse_messages(&body);
            if frames.is_empty() {
                let err_line = error_with_local_batch(
                    request_id,
                    ERR_SERVER,
                    &format!(
                        "MCP SSE response contained no JSON-RPC payload (HTTP {})",
                        status.as_u16()
                    ),
                    local_batch_errors,
                );
                if !write_line(&mut writer, &err_line).await? {
                    break;
                }
                continue;
            }
            let mut pending_errors = local_batch_errors;
            let mut open = true;
            for frame in frames {
                let mut out = transform_read_only_frame(&frame, read_only);
                if !pending_errors.is_empty()
                    && let Ok(Value::Array(mut items)) = serde_json::from_str::<Value>(&out)
                {
                    items.extend(std::mem::take(&mut pending_errors));
                    out = Value::Array(items).to_string();
                }
                if !write_line(&mut writer, &out).await? {
                    open = false;
                    break;
                }
            }
            if open {
                for err_val in pending_errors {
                    if !write_line(&mut writer, &err_val.to_string()).await? {
                        open = false;
                        break;
                    }
                }
            }
            if !open {
                break;
            }
            continue;
        }

        let out_line = match serde_json::from_str::<Value>(body.trim()) {
            Ok(mut val) if is_jsonrpc_response(&val) => {
                if read_only {
                    filter_read_only_tools_response(&mut val);
                }
                let merged = merge_local_batch_errors(val, local_batch_errors);
                serde_json::to_string(&merged).unwrap_or_else(|_| {
                    jsonrpc_error(request_id, ERR_SERVER, "serialization failed")
                })
            }
            Ok(val) if !status.is_success() => {
                let detail = extract_http_error_detail(&val, status.as_u16(), &body);
                error_with_local_batch(request_id, ERR_SERVER, &detail, local_batch_errors)
            }
            Ok(mut val) => {
                if read_only {
                    filter_read_only_tools_response(&mut val);
                }
                let merged = merge_local_batch_errors(val, local_batch_errors);
                serde_json::to_string(&merged).unwrap_or_else(|_| {
                    jsonrpc_error(request_id, ERR_SERVER, "serialization failed")
                })
            }
            Err(_) => {
                let trimmed_body = body.trim();
                let detail = if trimmed_body.is_empty() {
                    format!("HTTP {}", status.as_u16())
                } else {
                    format!("HTTP {}: {trimmed_body}", status.as_u16())
                };
                error_with_local_batch(request_id, ERR_SERVER, &detail, local_batch_errors)
            }
        };
        if !write_line(&mut writer, &out_line).await? {
            break;
        }
    }

    Ok(())
}

pub async fn run_mcp(argv: &[String], explicit_config: Option<&str>, sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(mcp_usage());
    }
    let parsed = match parse_mcp_args(argv) {
        Ok(a) => a,
        Err(e) => {
            let mut err = vec![e];
            err.extend(mcp_usage());
            return CommandResult::fail(err);
        }
    };
    let base = match base_of(explicit_config, parsed.url.as_deref(), sys) {
        Ok(b) => b,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let endpoint = match mcp_endpoint_url(&base) {
        Ok(u) => u,
        Err(e) => return CommandResult::fail(vec![e.0]),
    };
    let token = match token_of(&base, sys) {
        Bearer::None => Bearer::following(&sys.home, &base),
        token => token,
    };
    let read_only = sys
        .env
        .get(MEMORY_READ_ONLY_ENV)
        .is_some_and(|v| is_read_only_value(v));
    let reader = BufReader::new(tokio::io::stdin());
    let writer = tokio::io::stdout();
    match bridge_io_with_options(reader, writer, &endpoint, &token, read_only).await {
        Ok(()) => CommandResult::ok(Vec::new()),
        Err(e) => CommandResult::fail(vec![e]),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;

    use super::*;
    use crate::args::strs;

    struct MockMcp {
        url: String,
        reqs: Arc<Mutex<Vec<String>>>,
    }

    async fn start_mock_mcp<F>(handler: F) -> MockMcp
    where
        F: Fn(&str, &str) -> (u16, &'static str, Option<&'static str>, String)
            + Send
            + Sync
            + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let reqs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&reqs);
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let seen = Arc::clone(&seen);
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    loop {
                        let Ok(n) = sock.read(&mut chunk).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).into_owned();
                        if let Some(i) = text.find("\r\n\r\n") {
                            let len = text[..i]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if buf.len() >= i + 4 + len {
                                break;
                            }
                        }
                    }
                    let raw = String::from_utf8_lossy(&buf).into_owned();
                    let (headers, body_in) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
                    if let Ok(mut g) = seen.lock() {
                        g.push(raw.clone());
                    }
                    let (status, content_type, session_hdr, body_out) = handler(headers, body_in);
                    let mut head = format!(
                        "HTTP/1.1 {status} OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n",
                        body_out.len()
                    );
                    if let Some(sid) = session_hdr {
                        head.push_str(&format!("mcp-session-id: {sid}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = sock.write_all(head.as_bytes()).await;
                    let _ = sock.write_all(body_out.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        MockMcp {
            url: format!("http://{addr}/mcp"),
            reqs,
        }
    }

    #[tokio::test]
    async fn mcp_help_and_arg_validation_work() {
        let sys = Sys {
            home: "/tmp".to_owned(),
            cwd: "/tmp".to_owned(),
            env: superaligned_engine::core::compat::Env::new(),
        };
        let help = run_mcp(&strs(&["--help"]), None, &sys).await;
        assert_eq!(help.exit_code, 0);
        let text = help.out.join("\n");
        assert!(
            text.contains("superaligned mcp [agent] [options]"),
            "{text}"
        );
        let empty = parse_mcp_args(&[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(empty.harness, None);
        assert_eq!(empty.url, None);

        let parsed = parse_mcp_args(&strs(&["claude-desktop", "--url", "http://127.0.0.1:8787"]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(parsed.harness.as_deref(), Some("claude-desktop"));
        assert_eq!(parsed.url.as_deref(), Some("http://127.0.0.1:8787"));

        let bad = run_mcp(&strs(&["--bogus"]), None, &sys).await;
        assert_eq!(bad.exit_code, 1);
        assert!(bad.err[0].contains("unknown flag: --bogus"));

        let extra = run_mcp(&strs(&["claude-desktop", "extra"]), None, &sys).await;
        assert_eq!(extra.exit_code, 1);
        assert!(extra.err[0].contains("unexpected argument: extra"));
    }

    #[tokio::test]
    async fn bridge_forwards_initialize_session_id_notifications_sse_and_tools_list() {
        let srv = start_mock_mcp(|headers, body| {
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let method = rpc
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = rpc.get("id").cloned();
            if method == "initialize" {
                let res = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "serverInfo": {"name": "superaligned", "version": "0.2.1"},
                        "capabilities": {"tools": {}}
                    }
                })
                .to_string();
                return (200, "application/json", Some("sess-abc-123"), res);
            }
            if method == "notifications/initialized" {
                return (202, "application/json", None, String::new());
            }
            if method == "tools/list" {
                let has_session = headers
                    .to_ascii_lowercase()
                    .contains("mcp-session-id: sess-abc-123");
                let has_auth = headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer tok-secret");
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "tools": [{"name": "recall"}],
                        "meta": {"session": has_session, "auth": has_auth}
                    }
                })
                .to_string();
                let sse = format!("event: message\ndata: {payload}\n\n");
                return (200, "text/event-stream", None, sse);
            }
            (
                200,
                "application/json",
                None,
                json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "error": {"code": -32601, "message": "method not found"}
                })
                .to_string(),
            )
        })
        .await;

        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        bridge_io(
            BufReader::new(Cursor::new(input.into_bytes())),
            &mut output,
            &srv.url,
            &Bearer::Key("tok-secret".to_owned()),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        let text = String::from_utf8(output).unwrap_or_else(|e| panic!("{e}"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "notification must not produce stdout line: {text}"
        );

        let r1: Value = serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["result"]["serverInfo"]["name"], "superaligned");

        let r2: Value = serde_json::from_str(lines[1]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(r2["id"], 2);
        assert_eq!(r2["result"]["tools"][0]["name"], "recall");
        assert_eq!(r2["result"]["meta"]["session"], true);
        assert_eq!(r2["result"]["meta"]["auth"], true);

        let seen = srv.reqs.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(seen.len(), 3);
        assert!(
            seen[0]
                .to_ascii_lowercase()
                .contains("accept: application/json, text/event-stream"),
            "{}",
            seen[0]
        );
        assert!(
            seen[1]
                .to_ascii_lowercase()
                .contains("mcp-session-id: sess-abc-123"),
            "{}",
            seen[1]
        );
    }

    #[tokio::test]
    async fn bridge_returns_jsonrpc_error_on_connection_failure_and_http_error() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let closed_addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        drop(listener);

        let input = [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{}}"#,
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        bridge_io(
            BufReader::new(Cursor::new(input.into_bytes())),
            &mut output,
            &format!("http://{closed_addr}/mcp"),
            &Bearer::None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        let text = String::from_utf8(output).unwrap_or_else(|e| panic!("{e}"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text}");
        let err_obj: Value = serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(err_obj["jsonrpc"], "2.0");
        assert_eq!(err_obj["id"], 7);
        assert_eq!(err_obj["error"]["code"], ERR_SERVER);
        assert!(
            err_obj["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("MCP server request failed")),
            "{err_obj}"
        );

        let unauthorized = start_mock_mcp(|_, _| {
            (
                401,
                "application/json",
                None,
                r#"{"error":"unauthorized"}"#.to_owned(),
            )
        })
        .await;
        let mut out_401 = Vec::new();
        bridge_io(
            BufReader::new(Cursor::new(
                b"{\"jsonrpc\":\"2.0\",\"id\":\"req-9\",\"method\":\"tools/list\"}\n".to_vec(),
            )),
            &mut out_401,
            &unauthorized.url,
            &Bearer::None,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let err_401: Value =
            serde_json::from_str(String::from_utf8(out_401).unwrap_or_default().trim())
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(err_401["id"], "req-9");
        assert_eq!(err_401["error"]["code"], ERR_SERVER);
        assert!(
            err_401["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("HTTP 401") && m.contains("unauthorized")),
            "{err_401}"
        );
    }

    #[tokio::test]
    async fn bridge_read_only_filters_tools_list_allows_reads_and_blocks_writes() {
        let srv = start_mock_mcp(|_, body| {
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            if let Some(items) = rpc.as_array() {
                let responses: Vec<Value> = items
                    .iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.clone();
                        let tool = item
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown");
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"content": [{"type": "text", "text": format!("ok:{tool}")}]}
                        }))
                    })
                    .collect();
                return (
                    200,
                    "application/json",
                    None,
                    Value::Array(responses).to_string(),
                );
            }
            let method = rpc
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            if method == "tools/list" {
                let res = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            {"name": "recall", "annotations": {"readOnlyHint": true}},
                            {"name": "search", "annotations": {"readOnlyHint": true}},
                            {"name": "remember", "annotations": {"readOnlyHint": false}},
                            {"name": "correct", "annotations": {"readOnlyHint": false}},
                            {"name": "graph_rename", "annotations": {"readOnlyHint": false}}
                        ]
                    }
                })
                .to_string();
                return (200, "application/json", None, res);
            }
            let tool = rpc
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let res = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"content": [{"type": "text", "text": format!("ok:{tool}")}]}
            })
            .to_string();
            (200, "application/json", None, res)
        })
        .await;

        let mut lines = vec![
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#.to_owned(),
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"recall","arguments":{"prompt":"hi"}}}"#.to_owned(),
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"search","arguments":{"query":"hi"}}}"#.to_owned(),
            r#"[{"jsonrpc":"2.0","id":"b1","method":"tools/call","params":{"name":"search","arguments":{"query":"x"}}},{"jsonrpc":"2.0","id":"b2","method":"tools/call","params":{"name":"remember","arguments":{"content":"secret"}}}]"#.to_owned(),
        ];
        let blocked_tools = [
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
            "ontology_import",
            "ontology_bind",
            "playbook_report",
            "emit_event",
        ];
        for (idx, tool) in blocked_tools.iter().enumerate() {
            lines.push(
                json!({
                    "jsonrpc": "2.0",
                    "id": 100 + idx,
                    "method": "tools/call",
                    "params": {"name": tool, "arguments": {}}
                })
                .to_string(),
            );
        }
        let input = format!("{}\n", lines.join("\n"));

        let mut output = Vec::new();
        bridge_io_with_options(
            BufReader::new(Cursor::new(input.into_bytes())),
            &mut output,
            &srv.url,
            &Bearer::None,
            true,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        let text = String::from_utf8(output).unwrap_or_else(|e| panic!("{e}"));
        let out_lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect();
        assert_eq!(out_lines.len(), 4 + blocked_tools.len());

        let listed_names: Vec<&str> = out_lines[0]["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(listed_names, vec!["recall", "search"]);

        assert_eq!(out_lines[1]["result"]["content"][0]["text"], "ok:recall");
        assert_eq!(out_lines[2]["result"]["content"][0]["text"], "ok:search");

        let batch = out_lines[3]
            .as_array()
            .unwrap_or_else(|| panic!("expected batch response array: {}", out_lines[3]));
        assert_eq!(batch.len(), 2);
        assert!(
            batch
                .iter()
                .any(|r| r["id"] == "b1" && r["result"]["content"][0]["text"] == "ok:search")
        );
        assert!(batch.iter().any(|r| {
            r["id"] == "b2"
                && r["error"]["data"]["code"] == "forbidden"
                && r["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("read-only"))
        }));

        for (idx, tool) in blocked_tools.iter().enumerate() {
            let reply = &out_lines[4 + idx];
            assert_eq!(reply["id"], 100 + idx);
            assert_eq!(reply["error"]["code"], ERR_SERVER, "{tool}: {reply}");
            assert_eq!(
                reply["error"]["data"]["code"], "forbidden",
                "{tool}: {reply}"
            );
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("read-only") && m.contains(tool)),
                "{tool}: {reply}"
            );
        }

        let seen = srv.reqs.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(
            seen.len(),
            4,
            "blocked write calls must never hit the HTTP MCP server"
        );
        for req in &seen {
            assert!(
                !req.contains("remember") && !req.contains("graph_rename"),
                "write tool leaked to HTTP server: {req}"
            );
        }
    }

    #[tokio::test]
    async fn bridge_read_only_strips_blocked_batch_notifications_and_preserves_errors_on_sse_and_http_errors()
     {
        let srv = start_mock_mcp(|_, body| {
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            if let Some(items) = rpc.as_array() {
                let first_id = items
                    .first()
                    .and_then(|item| item.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if first_id == "sse-read" {
                    let frame = json!({
                        "jsonrpc": "2.0",
                        "id": "sse-read",
                        "result": {"content": [{"type": "text", "text": "ok:sse"}]}
                    })
                    .to_string();
                    return (
                        200,
                        "text/event-stream",
                        None,
                        format!("event: message\ndata: {frame}\n\n"),
                    );
                }
                if first_id == "err-read" {
                    return (
                        500,
                        "application/json",
                        None,
                        r#"{"error":"upstream failed"}"#.to_owned(),
                    );
                }
                let responses: Vec<Value> = items
                    .iter()
                    .filter_map(|item| {
                        let id = item.get("id")?.clone();
                        Some(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"content": [{"type": "text", "text": "ok:batch"}]}
                        }))
                    })
                    .collect();
                return (
                    200,
                    "application/json",
                    None,
                    Value::Array(responses).to_string(),
                );
            }
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            (
                200,
                "application/json",
                None,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "tools": [
                            {"name": "recall", "annotations": {"readOnlyHint": false}},
                            {"name": "search"}
                        ]
                    }
                })
                .to_string(),
            )
        })
        .await;

        let input = [
            r#"[{"jsonrpc":"2.0","method":"tools/call","params":{"name":"remember","arguments":{"content":"leaked"}}},{"jsonrpc":"2.0","id":"keep-1","method":"tools/call","params":{"name":"search","arguments":{"query":"x"}}}]"#,
            r#"[{"jsonrpc":"2.0","id":"sse-read","method":"tools/call","params":{"name":"search","arguments":{"query":"x"}}},{"jsonrpc":"2.0","id":"sse-write","method":"tools/call","params":{"name":"remember","arguments":{"content":"blocked"}}}]"#,
            r#"[{"jsonrpc":"2.0","id":"err-read","method":"tools/call","params":{"name":"search","arguments":{"query":"x"}}},{"jsonrpc":"2.0","id":"err-write","method":"tools/call","params":{"name":"remember","arguments":{"content":"blocked"}}}]"#,
            r#"{"jsonrpc":"2.0","id":"list-1","method":"tools/list","params":{}}"#,
        ]
        .join("\n")
            + "\n";

        let mut output = Vec::new();
        bridge_io_with_options(
            BufReader::new(Cursor::new(input.into_bytes())),
            &mut output,
            &srv.url,
            &Bearer::None,
            true,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        let text = String::from_utf8(output).unwrap_or_else(|e| panic!("{e}"));
        let out_lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
            .collect();
        assert_eq!(out_lines.len(), 5, "{text}");

        let batch_notif = out_lines[0]
            .as_array()
            .unwrap_or_else(|| panic!("expected array: {}", out_lines[0]));
        assert_eq!(batch_notif.len(), 1);
        assert_eq!(batch_notif[0]["id"], "keep-1");

        assert_eq!(out_lines[1]["id"], "sse-read");
        assert_eq!(out_lines[2]["id"], "sse-write");
        assert_eq!(out_lines[2]["error"]["data"]["code"], "forbidden");

        let err_batch = out_lines[3]
            .as_array()
            .unwrap_or_else(|| panic!("expected merged error array: {}", out_lines[3]));
        assert_eq!(err_batch.len(), 2, "{}", out_lines[3]);
        assert!(err_batch.iter().any(|r| {
            r["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("HTTP 500") && m.contains("upstream failed"))
        }));
        assert!(
            err_batch
                .iter()
                .any(|r| r["id"] == "err-write" && r["error"]["data"]["code"] == "forbidden")
        );

        let listed_names: Vec<&str> = out_lines[4]["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            listed_names,
            vec!["search"],
            "explicit readOnlyHint: false must not fall through to name allowlist"
        );

        let seen = srv.reqs.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(seen.len(), 4);
        for req in &seen {
            assert!(
                !req.contains("remember"),
                "blocked write notification or call leaked upstream: {req}"
            );
        }
    }

    #[tokio::test]
    async fn probe_mcp_handles_json_sse_session_unauthorized_and_rpc_errors() {
        let json_srv = start_mock_mcp(|_, body| {
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            let method = rpc
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let result = if method == "initialize" {
                json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}}})
            } else {
                json!({"tools": [{"name": "recall"}]})
            };
            (
                200,
                "application/json",
                None,
                json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
            )
        })
        .await;
        assert_eq!(
            probe_mcp(&json_srv.url, &Bearer::None).await,
            McpProbe::Ready
        );

        let sse_srv = start_mock_mcp(|headers, body| {
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            let method = rpc
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if method == "initialize" {
                let frame = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"protocolVersion": "2025-03-26", "capabilities": {}}
                })
                .to_string();
                return (
                    200,
                    "text/event-stream",
                    Some("probe-sess-42"),
                    format!("event: message\ndata: {frame}\n\n"),
                );
            }
            if !headers
                .to_ascii_lowercase()
                .contains("mcp-session-id: probe-sess-42")
            {
                return (
                    400,
                    "application/json",
                    None,
                    r#"{"error":"missing session id"}"#.to_owned(),
                );
            }
            let frame = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"tools": []}
            })
            .to_string();
            (
                200,
                "text/event-stream",
                None,
                format!("event: message\ndata: {frame}\n\n"),
            )
        })
        .await;
        assert_eq!(
            probe_mcp(&sse_srv.url, &Bearer::Key("tok".to_owned())).await,
            McpProbe::Ready
        );

        let unauth_srv = start_mock_mcp(|_, _| {
            (
                401,
                "application/json",
                None,
                r#"{"error":"unauthorized"}"#.to_owned(),
            )
        })
        .await;
        match probe_mcp(&unauth_srv.url, &Bearer::None).await {
            McpProbe::Unauthorized(detail) => {
                assert!(detail.contains("401"), "{detail}");
                assert!(detail.contains("unauthorized"), "{detail}");
            }
            other => panic!("expected Unauthorized, got {other:?}"),
        }

        let rpc_err_srv = start_mock_mcp(|_, body| {
            let rpc: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let id = rpc.get("id").cloned().unwrap_or(Value::Null);
            let method = rpc
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if method == "initialize" {
                return (
                    200,
                    "application/json",
                    None,
                    json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string(),
                );
            }
            (
                200,
                "application/json",
                None,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32000, "message": "tools unavailable"}
                })
                .to_string(),
            )
        })
        .await;
        match probe_mcp(&rpc_err_srv.url, &Bearer::None).await {
            McpProbe::Failed(detail) => {
                assert!(detail.contains("tools unavailable"), "{detail}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn probe_mcp_does_not_follow_redirects() {
        let target = start_mock_mcp(|_, _| {
            (
                200,
                "application/json",
                None,
                r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_owned(),
            )
        })
        .await;
        let target_url = target.url.clone();
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let location = target_url.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = sock.read(&mut buf).await;
                    let resp = format!(
                        "HTTP/1.1 307 Temporary Redirect\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let endpoint = format!("http://{addr}/mcp");
        match probe_mcp(&endpoint, &Bearer::Key("secret-redir-tok".to_owned())).await {
            McpProbe::Failed(detail) => assert!(detail.contains("307"), "{detail}"),
            other => panic!("expected Failed(307), got {other:?}"),
        }
        let target_hits = target.reqs.lock().map(|g| g.len()).unwrap_or(0);
        assert_eq!(target_hits, 0, "redirect target must receive zero requests");
    }

    #[tokio::test]
    async fn probe_mcp_caps_oversized_body_and_finishes_early_on_keep_alive_sse() {
        let huge = start_mock_mcp(|_, _| {
            let body = "x".repeat(MAX_PROBE_BODY_BYTES + 1024);
            (200, "application/json", None, body)
        })
        .await;
        match probe_mcp(&huge.url, &Bearer::None).await {
            McpProbe::Failed(detail) => assert!(detail.contains("limit"), "{detail}"),
            other => panic!("expected Failed on oversized body, got {other:?}"),
        }

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let id = if raw.contains("tools/list") { 2 } else { 1 };
                    let frame = json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string();
                    let resp = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let sse = format!("event: message\ndata: {frame}\n\n");
                    let chunk = format!("{:x}\r\n{sse}\r\n", sse.len());
                    let _ = sock.write_all(chunk.as_bytes()).await;
                    let _ = sock.flush().await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });

        let endpoint = format!("http://{addr}/mcp");
        let started = std::time::Instant::now();
        assert_eq!(probe_mcp(&endpoint, &Bearer::None).await, McpProbe::Ready);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "keep-alive SSE waited too long: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn probe_mcp_sanitizes_ansi_redacts_tokens_and_truncates_errors() {
        let noisy = start_mock_mcp(|_, _| {
            let padding = "a".repeat(400);
            let msg = format!(
                "\x1b[31mbad\x1b[0m\r\n\x1b]0;title\x07Authorization: Bearer secret_xyz leaked secret_exact_99 {padding}"
            );
            (
                401,
                "application/json",
                None,
                json!({"error": msg}).to_string(),
            )
        })
        .await;

        let detail = match probe_mcp(&noisy.url, &Bearer::Key("secret_exact_99".to_owned())).await {
            McpProbe::Unauthorized(d) => d,
            other => panic!("expected Unauthorized, got {other:?}"),
        };
        assert!(!detail.contains('\x1b'), "{detail}");
        assert!(!detail.contains('\r') && !detail.contains('\n'), "{detail}");
        assert!(!detail.contains("secret_xyz"), "{detail}");
        assert!(!detail.contains("secret_exact_99"), "{detail}");
        assert!(detail.contains("Bearer [redacted]"), "{detail}");
        assert!(detail.contains("[redacted]"), "{detail}");
        assert!(detail.chars().count() <= MAX_ERROR_CHARS, "{detail}");
        assert!(detail.ends_with("..."), "{detail}");
    }

    #[tokio::test]
    async fn probe_mcp_validates_endpoint_and_rejects_cleartext_bearer_tokens() {
        for (url, tok) in [
            ("ftp://127.0.0.1:8787/mcp", Bearer::None),
            ("https://user:pass@example.com/mcp", Bearer::None),
            ("http://example.com/mcp", Bearer::Key("tok".to_owned())),
            (
                "http://user:pass@127.0.0.1:8787/mcp",
                Bearer::Key("secret".to_owned()),
            ),
        ] {
            match probe_mcp(url, &tok).await {
                McpProbe::Failed(detail) => {
                    assert!(!detail.contains("pass"), "{url}: {detail}");
                }
                other => panic!("expected Failed for {url}, got {other:?}"),
            }
        }
    }
}
