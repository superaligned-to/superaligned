use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::mcp::Mcp;

pub const DEFAULT_CHATGPT_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
pub const DEFAULT_CHATGPT_API_BASE: &str = "https://api.openai.com/v1";
pub const DEFAULT_INFERENCE_STORE: &str = "~/.superaligned/inference.json";
pub const CHATGPT_PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";

const REFRESH_SKEW_SECS: i64 = 120;
const LOCK_WAIT_STEP: Duration = Duration::from_millis(25);
const LOCK_MAX_WAIT: Duration = Duration::from_secs(5);
const MAX_SSE_BYTES: usize = 8 * 1024 * 1024;

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

pub fn validate_endpoint_url(label: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid {label} URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!("{label} must not embed credentials"));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| format!("{label} must include a host"))?;
    match parsed.scheme() {
        "https" => Ok(trimmed.to_owned()),
        "http" if is_loopback_host(host) => Ok(trimmed.to_owned()),
        other => Err(format!(
            "{label} must use https:// (http:// is allowed only for loopback hosts, got {other}://{host})"
        )),
    }
}

fn origin_of(raw: &str) -> Option<String> {
    let u = Url::parse(raw.trim()).ok()?;
    let host = u.host_str()?;
    let port = u.port().map_or_else(String::new, |p| format!(":{p}"));
    Some(format!(
        "{}://{}{}",
        u.scheme(),
        host.to_ascii_lowercase(),
        port
    ))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceStore {
    #[serde(default)]
    pub chatgpt: ChatGptStore,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptStore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    #[serde(default)]
    pub profiles: Vec<ChatGptProfile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGptProfile {
    pub id: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub sharing_eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl ChatGptProfile {
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.access_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    }

    #[must_use]
    pub fn needs_refresh(&self, now_secs: i64) -> bool {
        let Some(raw) = self.expires_at.as_deref() else {
            return false;
        };
        let Ok(dt) = DateTime::parse_from_rfc3339(raw) else {
            return true;
        };
        dt.timestamp() <= now_secs + REFRESH_SKEW_SECS
    }
}

struct LockGuard {
    _file: File,
}

fn lock_path_for(store_path: &Path) -> PathBuf {
    store_path.with_extension("lock")
}

fn ensure_private_parent(path: &Path) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let mut b = DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        b.mode(0o700);
    }
    b.create(parent)
        .map_err(|e| format!("create {}: {e}", parent.display()))
}

fn acquire_lock_blocking(store_path: &Path) -> Result<LockGuard, String> {
    let lock_path = lock_path_for(store_path);
    ensure_private_parent(&lock_path)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| format!("open lock {}: {e}", lock_path.display()))?;
    let deadline = std::time::Instant::now() + LOCK_MAX_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(LockGuard { _file: file }),
            Err(TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for ChatGPT credential lock {}",
                        lock_path.display()
                    ));
                }
                std::thread::sleep(LOCK_WAIT_STEP);
            }
            Err(TryLockError::Error(e)) => {
                return Err(format!("lock {}: {e}", lock_path.display()));
            }
        }
    }
}

async fn acquire_lock_async(store_path: &Path) -> Result<LockGuard, String> {
    let owned = store_path.to_path_buf();
    tokio::task::spawn_blocking(move || acquire_lock_blocking(&owned))
        .await
        .map_err(|e| format!("ChatGPT credential lock task failed: {e}"))?
}

fn write_store_atomic(path: &Path, store: &InferenceStore) -> Result<(), String> {
    ensure_private_parent(path)?;
    let body = serde_json::to_string_pretty(store)
        .map_err(|e| format!("serialize inference store: {e}"))?;
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.write_all(b"\n")?;
        drop(f);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", path.display()));
    }
    Ok(())
}

fn read_store(path: &Path) -> Result<InferenceStore, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        format!(
            "ChatGPT credentials not found at {} ({e}); run `superaligned inference connect chatgpt`",
            path.display()
        )
    })?;
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn active_index(store: &InferenceStore) -> Option<usize> {
    if let Some(active_id) = store.chatgpt.active_profile_id.as_deref()
        && let Some(idx) = store
            .chatgpt
            .profiles
            .iter()
            .position(|p| p.id == active_id)
    {
        return Some(idx);
    }
    (!store.chatgpt.profiles.is_empty()).then_some(0)
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn has_plan_usage_scope(scope: Option<&str>) -> bool {
    scope.is_some_and(|s| s.split_whitespace().any(|p| p == CHATGPT_PLAN_SCOPE))
}

pub async fn ensure_fresh_access_token(
    http: &reqwest::Client,
    store_path: &Path,
    token_url: &str,
    resource: &str,
    stale_access_token: Option<&str>,
) -> Result<String, String> {
    validate_endpoint_url("ChatGPT token URL", token_url)?;
    validate_endpoint_url("ChatGPT resource URL", resource)?;
    let _lock = acquire_lock_async(store_path).await?;
    let mut store = read_store(store_path)?;
    let Some(idx) = active_index(&store) else {
        return Err(
            "ChatGPT is not connected; run `superaligned inference connect chatgpt`".to_owned(),
        );
    };
    let current = store.chatgpt.profiles[idx].clone();
    if !current.is_connected() {
        return Err(
            "ChatGPT is disconnected; run `superaligned inference connect chatgpt`".to_owned(),
        );
    }
    if !current.sharing_eligible {
        return Err(
            "Connected ChatGPT account is not eligible for direct plan usage; upgrade to Plus/Pro or switch to an API key"
                .to_owned(),
        );
    }
    if let Some(stored_issuer) = current.issuer.as_deref()
        && origin_of(stored_issuer) != origin_of(token_url)
    {
        return Err(format!(
            "Stored ChatGPT credentials belong to issuer {stored_issuer}, refusing to send to {token_url}"
        ));
    }
    let now_secs = now_unix_secs();
    let token_matches_stale =
        stale_access_token.is_some_and(|stale| current.access_token.as_deref() == Some(stale));
    if !token_matches_stale && !current.needs_refresh(now_secs) {
        return current
            .access_token
            .ok_or_else(|| "ChatGPT access token missing".to_owned());
    }
    let Some(rt) = current
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(
            "ChatGPT token expired and no refresh token is available; run `superaligned inference connect chatgpt`"
                .to_owned(),
        );
    };
    let form_body = {
        let mut form_ser = url::form_urlencoded::Serializer::new(String::new());
        form_ser
            .append_pair("grant_type", "refresh_token")
            .append_pair("client_id", current.client_id.as_str())
            .append_pair("refresh_token", rt)
            .append_pair("resource", resource);
        form_ser.finish()
    };
    let res = http
        .post(token_url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body)
        .send()
        .await
        .map_err(|e| format!("ChatGPT token refresh failed: {e}"))?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let code = body.get("error").and_then(Value::as_str).unwrap_or("");
        let revoked = status.as_u16() == 401
            || (status.as_u16() == 400
                && matches!(
                    code,
                    "invalid_grant" | "unauthorized_client" | "invalid_token"
                ));
        if revoked {
            let slot = &mut store.chatgpt.profiles[idx];
            slot.access_token = None;
            slot.refresh_token = None;
            slot.id_token = None;
            slot.expires_at = None;
            slot.updated_at = Some(Utc::now().to_rfc3339());
            let _ = write_store_atomic(store_path, &store);
            return Err(
                "ChatGPT session expired or revoked; run `superaligned inference connect chatgpt`"
                    .to_owned(),
            );
        }
        return Err(format!("ChatGPT token refresh returned HTTP {status}"));
    }
    let Some(access_token) = body
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err("ChatGPT token refresh response missing access_token".to_owned());
    };
    let now = Utc::now();
    let expires_at = body
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|&s| s > 0)
        .map(|s| (now + chrono::Duration::seconds(s)).to_rfc3339());
    let next_scope = body
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| current.scope.clone());
    let is_free = current
        .plan
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("free"));
    let eligible = has_plan_usage_scope(next_scope.as_deref()) && !is_free;

    let slot = &mut store.chatgpt.profiles[idx];
    slot.access_token = Some(access_token.to_owned());
    if let Some(new_rt) = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        slot.refresh_token = Some(new_rt.to_owned());
    }
    if let Some(new_id) = body
        .get("id_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        slot.id_token = Some(new_id.to_owned());
    }
    slot.expires_at = expires_at;
    slot.scope = next_scope;
    slot.sharing_eligible = eligible;
    slot.updated_at = Some(now.to_rfc3339());
    write_store_atomic(store_path, &store)?;
    if !eligible {
        return Err(
            "ChatGPT plan usage scope is no longer granted; reconnect via `superaligned inference connect chatgpt`"
                .to_owned(),
        );
    }
    Ok(access_token.to_owned())
}

pub async fn discover_default_model(
    http: &reqwest::Client,
    api_base: &str,
    access_token: &str,
) -> Result<String, String> {
    let url = format!("{}/models", api_base.trim_end_matches('/'));
    let res = http
        .get(&url)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("discover ChatGPT models: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("ChatGPT models returned HTTP {}", res.status()));
    }
    let body: Value = res
        .json()
        .await
        .map_err(|e| format!("decode ChatGPT models response: {e}"))?;
    if let Some(models) = body.get("models").and_then(Value::as_array) {
        for item in models {
            if matches!(
                item.get("visibility").and_then(Value::as_str),
                Some(v) if v != "list"
            ) {
                continue;
            }
            if let Some(slug) = item
                .get("slug")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(slug.to_owned());
            }
        }
    }
    if let Some(data) = body.get("data").and_then(Value::as_array) {
        for item in data {
            if let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Ok(id.to_owned());
            }
        }
    }
    Err(
        "no eligible ChatGPT models returned by /v1/models; set llm_model in worker.toml"
            .to_owned(),
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FunctionCall {
    call_id: String,
    name: String,
    arguments: String,
    raw_item: Value,
}

fn parse_sse_completed_output(sse_text: &str) -> Result<Vec<Value>, String> {
    let mut completed_output: Option<Vec<Value>> = None;
    let mut item_done: Vec<Value> = Vec::new();
    let mut data_lines: Vec<&str> = Vec::new();

    let mut flush_event = |lines: &mut Vec<&str>| -> Result<(), String> {
        if lines.is_empty() {
            return Ok(());
        }
        let payload = lines.join("\n");
        lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return Ok(());
        }
        let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
            return Ok(());
        };
        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
        match ev_type {
            "response.failed" => {
                let code = ev
                    .pointer("/response/error/code")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown_error");
                let msg = ev
                    .pointer("/response/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if msg.is_empty() {
                    return Err(format!("ChatGPT response failed: {code}"));
                }
                return Err(format!("ChatGPT response failed ({code}): {msg}"));
            }
            "error" => {
                let msg = ev
                    .pointer("/error/message")
                    .or_else(|| ev.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("stream error");
                return Err(format!("ChatGPT stream error: {msg}"));
            }
            "response.output_item.done" => {
                if let Some(item) = ev.get("item") {
                    item_done.push(item.clone());
                }
            }
            "response.completed" => {
                let out = ev
                    .pointer("/response/output")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                completed_output = Some(out);
            }
            _ => {}
        }
        Ok(())
    };

    for raw_line in sse_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            flush_event(&mut data_lines)?;
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start());
        }
    }
    flush_event(&mut data_lines)?;

    match completed_output {
        Some(out) if !out.is_empty() => Ok(out),
        Some(_) => Ok(item_done),
        None => Err("ChatGPT response stream ended without response.completed".to_owned()),
    }
}

fn extract_function_calls(output: &[Value]) -> Vec<FunctionCall> {
    let mut calls = Vec::new();
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let Some(call_id) = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let arguments = match item.get("arguments") {
            None | Some(Value::Null) => "{}".to_owned(),
            Some(Value::String(s)) if s.trim().is_empty() => "{}".to_owned(),
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
        };
        let raw_item = json!({
            "type": "function_call",
            "call_id": call_id,
            "name": name,
            "arguments": &arguments,
        });
        calls.push(FunctionCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            arguments,
            raw_item,
        });
    }
    calls
}

#[expect(
    clippy::too_many_arguments,
    reason = "public responses runner takes HTTP client, auth config, model, MCP client, graph, and prompts"
)]
pub async fn run_responses_agent(
    http: &reqwest::Client,
    store_path: &Path,
    token_url: &str,
    api_base: &str,
    configured_model: Option<&str>,
    mcp: &Mcp,
    graph: &str,
    system_prompt: &str,
    task: &str,
) -> Result<String, String> {
    validate_endpoint_url("ChatGPT token URL", token_url)?;
    let resource = validate_endpoint_url("ChatGPT API base", api_base)?;
    let mut access_token =
        ensure_fresh_access_token(http, store_path, token_url, &resource, None).await?;
    let model = match configured_model.map(str::trim).filter(|s| !s.is_empty()) {
        Some(m) => m.to_owned(),
        None => match discover_default_model(http, &resource, &access_token).await {
            Ok(m) => m,
            Err(_) => {
                let failed = access_token.clone();
                access_token = ensure_fresh_access_token(
                    http,
                    store_path,
                    token_url,
                    &resource,
                    Some(&failed),
                )
                .await?;
                discover_default_model(http, &resource, &access_token).await?
            }
        },
    };

    let tools: Vec<Value> = mcp
        .tools_for(graph)
        .await?
        .into_iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t["name"],
                "description": t["description"],
                "parameters": t["inputSchema"],
            })
        })
        .collect();

    let responses_url = format!("{resource}/responses");
    let mut input: Vec<Value> = vec![json!({ "role": "user", "content": task })];
    let mut log = String::new();

    for _ in 0..crate::agent::MAX_ROUNDS {
        let payload = json!({
            "model": model,
            "instructions": system_prompt,
            "input": input,
            "tools": tools,
            "store": false,
            "stream": true,
        });

        let mut response = None;
        for attempt in 0..2 {
            let mut res = http
                .post(&responses_url)
                .bearer_auth(&access_token)
                .header("accept", "text/event-stream")
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("ChatGPT responses request: {e}"))?;
            let status = res.status();
            if status.as_u16() == 401 && attempt == 0 {
                let failed = access_token.clone();
                access_token = ensure_fresh_access_token(
                    http,
                    store_path,
                    token_url,
                    &resource,
                    Some(&failed),
                )
                .await?;
                continue;
            }
            if !status.is_success() {
                let text = res.text().await.unwrap_or_default();
                let safe = crate::agent::redact_secrets(
                    &crate::agent::redact_secrets(&text, Some(&access_token)),
                    mcp.token.as_deref(),
                );
                return Err(format!("ChatGPT returned HTTP {status}: {safe}"));
            }
            let ct = res
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let mut buf = Vec::new();
            while let Some(chunk) = res
                .chunk()
                .await
                .map_err(|e| format!("read ChatGPT response stream: {e}"))?
            {
                if buf.len().saturating_add(chunk.len()) > MAX_SSE_BYTES {
                    return Err("ChatGPT response stream exceeded size limit".to_owned());
                }
                buf.extend_from_slice(&chunk);
            }
            let text = String::from_utf8_lossy(&buf).into_owned();
            let output = if ct.contains("application/json") && !text.contains("data:") {
                let parsed: Value = serde_json::from_str(&text)
                    .map_err(|e| format!("decode ChatGPT JSON response: {e}"))?;
                parsed
                    .get("output")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            } else {
                parse_sse_completed_output(&text)?
            };
            response = Some(output);
            break;
        }
        let Some(output) = response else {
            return Err("ChatGPT responses request failed after token refresh".to_owned());
        };
        let calls = extract_function_calls(&output);
        if calls.is_empty() {
            return Ok(log);
        }
        for call in calls {
            input.push(call.raw_item);
            let raw_args = Value::String(call.arguments);
            let (out, ok) = match crate::agent::parse_tool_arguments(Some(&raw_args)) {
                Some(a) => mcp.call_checked(&call.name, a).await?,
                None => ("error: arguments are not a JSON object".to_owned(), false),
            };
            if ok {
                log.push_str(&call.name);
                log.push('\n');
            }
            input.push(json!({
                "type": "function_call_output",
                "call_id": call.call_id,
                "output": out,
            }));
        }
    }
    Err(format!(
        "ChatGPT responses agent exceeded {} tool rounds without finishing",
        crate::agent::MAX_ROUNDS
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use tokio::net::TcpListener;

    use super::*;
    use crate::mcp::TOOLS;

    #[test]
    fn parses_sse_completed_function_calls_and_reports_failed_stream() {
        let sse = "\
event: response.output_item.done\n\
data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"ontology_get\",\"arguments\":\"{\\\"graph\\\":\\\"default\\\"}\"}}\n\n\
event: response.completed\n\
data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"fc_1\",\"name\":\"ontology_get\",\"arguments\":\"{\\\"graph\\\":\\\"default\\\"}\"}]}}\n\n";
        let out = parse_sse_completed_output(sse).unwrap_or_else(|e| panic!("{e}"));
        let calls = extract_function_calls(&out);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "ontology_get");
        assert_eq!(calls[0].call_id, "fc_1");

        let failed = "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"cap reached\"}}}\n\n";
        let err = parse_sse_completed_output(failed)
            .err()
            .unwrap_or_else(|| panic!("expected failure"));
        assert!(err.contains("rate_limit_exceeded"), "{err}");

        let truncated = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n";
        assert!(parse_sse_completed_output(truncated).is_err());
    }

    #[tokio::test]
    async fn responses_agent_refreshes_rotating_token_discovers_model_and_calls_mcp() {
        #[derive(Clone)]
        struct MockState {
            round: Arc<Mutex<u32>>,
            refreshed: Arc<Mutex<u32>>,
            mcp_calls: Arc<Mutex<Vec<String>>>,
        }
        let state = MockState {
            round: Arc::new(Mutex::new(0)),
            refreshed: Arc::new(Mutex::new(0)),
            mcp_calls: Arc::new(Mutex::new(Vec::new())),
        };

        let router = Router::new()
            .route(
                "/api/accounts/oauth/token",
                post(|State(st): State<MockState>, body: String| async move {
                    assert!(body.contains("grant_type=refresh_token"), "{body}");
                    assert!(body.contains("refresh_token=rt_old"), "{body}");
                    if let Ok(mut n) = st.refreshed.lock() {
                        *n += 1;
                    }
                    Json(json!({
                        "access_token": "at_fresh",
                        "refresh_token": "rt_new",
                        "expires_in": 3600,
                        "scope": "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
                    }))
                }),
            )
            .route(
                "/models",
                get(|headers: HeaderMap| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth != "Bearer at_fresh" {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "expired"})))
                            .into_response();
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "models": [
                                {"slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list"}
                            ]
                        })),
                    )
                        .into_response()
                }),
            )
            .route(
                "/responses",
                post(
                    |State(st): State<MockState>, headers: HeaderMap, Json(body): Json<Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        assert_eq!(auth, "Bearer at_fresh");
                        assert_eq!(body["store"], false);
                        assert_eq!(body["stream"], true);
                        assert_eq!(body["model"], "gpt-6.2-sol");
                        let r = {
                            let mut g = st.round.lock().unwrap_or_else(|e| panic!("{e}"));
                            *g += 1;
                            *g
                        };
                        let sse = if r == 1 {
                            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"ontology_get\",\"arguments\":\"{\\\"graph\\\":\\\"default\\\"}\"}]}}\n\n"
                        } else {
                            let has_output = body["input"]
                                .as_array()
                                .is_some_and(|a| a.iter().any(|x| x["type"] == "function_call_output"));
                            assert!(has_output, "missing function_call_output in {body}");
                            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}]}}\n\n"
                        };
                        ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                    },
                ),
            )
            .route(
                "/mcp",
                post(|State(st): State<MockState>, Json(req): Json<Value>| async move {
                    let id = req["id"].clone();
                    let method = req["method"].as_str().unwrap_or("");
                    if method == "tools/list" {
                        let tools: Vec<Value> = TOOLS
                            .iter()
                            .map(|n| json!({"name": n, "description": n, "inputSchema": {"type": "object"}}))
                            .collect();
                        return Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}));
                    }
                    if method == "tools/call" {
                        let name = req.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
                        if let Ok(mut calls) = st.mcp_calls.lock() {
                            calls.push(name.to_owned());
                        }
                        return Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"content": [{"type": "text", "text": "{\"ok\":true}"}]}
                        }));
                    }
                    Json(json!({"jsonrpc": "2.0", "id": id, "result": {}}))
                }),
            )
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");

        let dir = std::env::temp_dir().join(format!(
            "bfm-worker-chatgpt-ut-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store_path = dir.join("inference.json");
        let initial = InferenceStore {
            chatgpt: ChatGptStore {
                host_id: Some("urn:uuid:11111111-1111-4111-8111-111111111111".to_owned()),
                active_profile_id: Some("p1".to_owned()),
                profiles: vec![ChatGptProfile {
                    id: "p1".to_owned(),
                    client_id: "oaiapp_1".to_owned(),
                    issuer: Some(base.clone()),
                    sub: Some("sub1".to_owned()),
                    email: Some("alice@example.com".to_owned()),
                    name: Some("Alice".to_owned()),
                    plan: Some("plus".to_owned()),
                    scope: Some(
                        "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct"
                            .to_owned(),
                    ),
                    sharing_eligible: true,
                    access_token: Some("at_stale".to_owned()),
                    refresh_token: Some("rt_old".to_owned()),
                    id_token: None,
                    expires_at: Some("2020-01-01T00:00:00Z".to_owned()),
                    updated_at: None,
                }],
            },
        };
        write_store_atomic(&store_path, &initial).unwrap_or_else(|e| panic!("{e}"));

        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::new();
        let mcp = Mcp::new(&base, None).unwrap_or_else(|e| panic!("{e}"));
        let log = run_responses_agent(
            &http,
            &store_path,
            &format!("{base}/api/accounts/oauth/token"),
            &base,
            None,
            &mcp,
            "default",
            "sys",
            "task",
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(log.trim(), "ontology_get");
        assert_eq!(*state.refreshed.lock().unwrap_or_else(|e| panic!("{e}")), 1);
        assert_eq!(
            state
                .mcp_calls
                .lock()
                .unwrap_or_else(|e| panic!("{e}"))
                .as_slice(),
            &["ontology_get"]
        );
        let reloaded = read_store(&store_path).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            reloaded.chatgpt.profiles[0].access_token.as_deref(),
            Some("at_fresh")
        );
        assert_eq!(
            reloaded.chatgpt.profiles[0].refresh_token.as_deref(),
            Some("rt_new")
        );

        let reused = ensure_fresh_access_token(
            &http,
            &store_path,
            &format!("{base}/api/accounts/oauth/token"),
            &base,
            Some("at_stale"),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(reused, "at_fresh");
        assert_eq!(*state.refreshed.lock().unwrap_or_else(|e| panic!("{e}")), 1);

        assert!(validate_endpoint_url("issuer", "http://evil.example").is_err());
        let with_userinfo = format!("https://{}:{}@auth.openai.com", "alice", "example");
        assert!(validate_endpoint_url("issuer", &with_userinfo).is_err());
        assert!(validate_endpoint_url("issuer", "http://127.0.0.1:9999").is_ok());

        let mismatch = ensure_fresh_access_token(
            &http,
            &store_path,
            "https://other-issuer.example/api/accounts/oauth/token",
            "https://api.openai.com/v1",
            None,
        )
        .await;
        assert!(mismatch.is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let file_mode = std::fs::metadata(&store_path)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn responses_agent_handles_arg_shapes_failed_calls_and_max_rounds() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Clone)]
        struct TestState {
            mode: Arc<Mutex<&'static str>>,
            round: Arc<AtomicUsize>,
            mcp_calls: Arc<Mutex<Vec<(String, Value)>>>,
        }
        let state = TestState {
            mode: Arc::new(Mutex::new("args")),
            round: Arc::new(AtomicUsize::new(0)),
            mcp_calls: Arc::new(Mutex::new(Vec::new())),
        };
        let router = Router::new()
            .route(
                "/responses",
                post(|State(st): State<TestState>, Json(_body): Json<Value>| async move {
                    let mode = *st.mode.lock().unwrap_or_else(|e| panic!("{e}"));
                    let r = st.round.fetch_add(1, Ordering::SeqCst);
                    let sse = match mode {
                        "args" => {
                            if r == 0 {
                                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"ontology_get\",\"arguments\":\"\"},{\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"search\",\"arguments\":{\"query\":\"rust\"}},{\"type\":\"function_call\",\"call_id\":\"c3\",\"name\":\"get\",\"arguments\":\"{\"}]}}\n\n"
                            } else {
                                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}]}}\n\n"
                            }
                        }
                        "bad_tool" => {
                            if r == 0 {
                                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"ontology_get\",\"arguments\":\"{\"}]}}\n\n"
                            } else {
                                "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"done\"}]}]}}\n\n"
                            }
                        }
                        _ => {
                            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"ontology_get\",\"arguments\":\"{}\"}]}}\n\n"
                        }
                    };
                    ([(axum::http::header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
                }),
            )
            .route(
                "/mcp",
                post(|State(st): State<TestState>, Json(req): Json<Value>| async move {
                    let id = req["id"].clone();
                    let method = req["method"].as_str().unwrap_or("");
                    if method == "tools/list" {
                        let tools: Vec<Value> = TOOLS
                            .iter()
                            .map(|n| json!({"name": n, "description": n, "inputSchema": {"type": "object"}}))
                            .collect();
                        return Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}));
                    }
                    let name = req.pointer("/params/name").and_then(Value::as_str).unwrap_or("").to_owned();
                    let args = req.pointer("/params/arguments").cloned().unwrap_or(Value::Null);
                    if let Ok(mut list) = st.mcp_calls.lock() {
                        list.push((name.clone(), args));
                    }
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"content": [{"type": "text", "text": "{\"ok\":true}"}]}
                    }))
                }),
            )
            .with_state(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base = format!("http://{addr}");
        let dir = std::env::temp_dir().join(format!(
            "bfm-worker-chatgpt-args-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let store_path = dir.join("inference.json");
        let future_exp = "2099-01-01T00:00:00Z".to_owned();
        let store = InferenceStore {
            chatgpt: ChatGptStore {
                host_id: Some("urn:uuid:11111111-1111-4111-8111-111111111111".to_owned()),
                active_profile_id: Some("p1".to_owned()),
                profiles: vec![ChatGptProfile {
                    id: "p1".to_owned(),
                    client_id: "oaiapp_1".to_owned(),
                    issuer: Some(base.clone()),
                    sub: Some("sub1".to_owned()),
                    email: None,
                    name: None,
                    plan: None,
                    scope: None,
                    sharing_eligible: true,
                    access_token: Some("at_valid".to_owned()),
                    refresh_token: Some("rt_valid".to_owned()),
                    id_token: None,
                    expires_at: Some(future_exp),
                    updated_at: None,
                }],
            },
        };
        write_store_atomic(&store_path, &store).unwrap_or_else(|e| panic!("{e}"));

        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::new();
        let mcp = Mcp::new(&base, None).unwrap_or_else(|e| panic!("{e}"));

        let log = run_responses_agent(
            &http,
            &store_path,
            &format!("{base}/api/accounts/oauth/token"),
            &base,
            Some("gpt-6.2-sol"),
            &mcp,
            "default",
            "sys",
            "task",
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(log, "ontology_get\nsearch\n");
        let recorded = state
            .mcp_calls
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .clone();
        assert_eq!(
            recorded,
            vec![
                ("ontology_get".to_owned(), json!({})),
                ("search".to_owned(), json!({"query": "rust"}))
            ]
        );

        *state.mode.lock().unwrap_or_else(|e| panic!("{e}")) = "bad_tool";
        state.round.store(0, Ordering::SeqCst);
        let bad_log = run_responses_agent(
            &http,
            &store_path,
            &format!("{base}/api/accounts/oauth/token"),
            &base,
            Some("gpt-6.2-sol"),
            &mcp,
            "default",
            "sys",
            "task",
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        assert!(!bad_log.contains("ontology_get\n"), "{bad_log}");

        *state.mode.lock().unwrap_or_else(|e| panic!("{e}")) = "loop";
        state.round.store(0, Ordering::SeqCst);
        let loop_err = run_responses_agent(
            &http,
            &store_path,
            &format!("{base}/api/accounts/oauth/token"),
            &base,
            Some("gpt-6.2-sol"),
            &mcp,
            "default",
            "sys",
            "task",
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected MAX_ROUNDS error"));
        assert!(loop_err.contains("exceeded"), "{loop_err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
