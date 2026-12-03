use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};

use crate::args::has;
use crate::commands::tool::base_of;
use crate::harness::plan::mcp_endpoint_url;
use crate::harness::settings::read_settings;
use crate::http::{client, failure_text};
use crate::result::CommandResult;
use crate::sys::Sys;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const ERR_PARSE: i64 = -32700;
const ERR_SERVER: i64 = -32000;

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
    mut reader: R,
    mut writer: W,
    endpoint: &str,
    token: Option<&str>,
) -> Result<(), String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let http = client()?;
    let bearer = token.map(str::trim).filter(|t| !t.is_empty());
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
            .body(trimmed.to_owned());
        if let Some(tok) = bearer {
            req = req.bearer_auth(tok);
        }
        if let Some(ref sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }

        let res = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                if expects_response {
                    let msg = format!(
                        "MCP server request failed ({endpoint}): {}",
                        failure_text(&e)
                    );
                    let err_line = jsonrpc_error(request_id, ERR_SERVER, &msg);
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

        if status == reqwest::StatusCode::ACCEPTED
            || status == reqwest::StatusCode::NO_CONTENT
            || body.trim().is_empty()
        {
            let err_line = jsonrpc_error(
                request_id,
                ERR_SERVER,
                &format!(
                    "MCP server returned empty response (HTTP {})",
                    status.as_u16()
                ),
            );
            if !write_line(&mut writer, &err_line).await? {
                break;
            }
            continue;
        }

        if content_type.contains("text/event-stream") {
            let frames = parse_sse_messages(&body);
            if frames.is_empty() {
                let err_line = jsonrpc_error(
                    request_id,
                    ERR_SERVER,
                    &format!(
                        "MCP SSE response contained no JSON-RPC payload (HTTP {})",
                        status.as_u16()
                    ),
                );
                if !write_line(&mut writer, &err_line).await? {
                    break;
                }
                continue;
            }
            let mut open = true;
            for frame in frames {
                if !write_line(&mut writer, &frame).await? {
                    open = false;
                    break;
                }
            }
            if !open {
                break;
            }
            continue;
        }

        let out_line = match serde_json::from_str::<Value>(body.trim()) {
            Ok(val) if is_jsonrpc_response(&val) => serde_json::to_string(&val)
                .unwrap_or_else(|_| jsonrpc_error(request_id, ERR_SERVER, "serialization failed")),
            Ok(val) if !status.is_success() => {
                let detail = extract_http_error_detail(&val, status.as_u16(), &body);
                jsonrpc_error(request_id, ERR_SERVER, &detail)
            }
            Ok(val) => serde_json::to_string(&val)
                .unwrap_or_else(|_| jsonrpc_error(request_id, ERR_SERVER, "serialization failed")),
            Err(_) => {
                let trimmed_body = body.trim();
                let detail = if trimmed_body.is_empty() {
                    format!("HTTP {}", status.as_u16())
                } else {
                    format!("HTTP {}: {trimmed_body}", status.as_u16())
                };
                jsonrpc_error(request_id, ERR_SERVER, &detail)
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
    let token = read_settings(&sys.env).token;
    let reader = BufReader::new(tokio::io::stdin());
    let writer = tokio::io::stdout();
    match bridge_io(reader, writer, &endpoint, token.as_deref()).await {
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
            env: bfm_engine::core::compat::Env::new(),
        };
        let help = run_mcp(&strs(&["--help"]), None, &sys).await;
        assert_eq!(help.exit_code, 0);
        let text = help.out.join("\n");
        assert!(
            text.contains("superaligned mcp [harness] [options]"),
            "{text}"
        );
        assert!(
            help.out
                .iter()
                .any(|l| l.contains("[harness]") && l.contains("Optional compatibility label")),
            "{:?}",
            help.out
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
                        "tools": [{"name": "recall_run"}],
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
            Some("tok-secret"),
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
        assert_eq!(r2["result"]["tools"][0]["name"], "recall_run");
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
            None,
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
            None,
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
}
