use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aclp::events::{ClientInfo, SoftwareRef};
use aclp::{Client, ClientError, ClientOptions, ResultSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::adapters::adapter_for;
use crate::cloud::Bearer;
use crate::credentials::read_file_credential;
use crate::error::HookError;
use crate::health::{load_health, record_health};
use crate::hook_log::{HookLogEntry, HookRunOutcome, log_hook};
use crate::paths::{HookEnv, Platform};
use crate::registry::{OnError, ServerAuth, ServerEntry, servers_for_harness};
use crate::types::{ALL_HARNESSES, AclpEvent, HarnessId, HookMessage, HookOutput, Outcome};

pub const CLIENT_NAME: &str = "aclp";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MEMORY_READ_ONLY_ENV: &str = "SUPERALIGNED_MEMORY_READ_ONLY";

#[must_use]
pub fn is_memory_read_only(env: &HookEnv) -> bool {
    env.var(MEMORY_READ_ONLY_ENV)
        .is_some_and(|raw| matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

fn allowed_in_read_only(message: &HookMessage) -> bool {
    message.guarded && matches!(message.event, AclpEvent::InputSubmitted(_))
}

fn in_terminal(env: &HookEnv) -> bool {
    match env.var("TERM") {
        Some(term) => !matches!(term, "dumb" | "linux"),
        None => env.platform == Platform::Windows && env.var("PWD").is_none(),
    }
}

fn app_sends_turns(env: &HookEnv) -> bool {
    env.var("SUPERALIGNED_APP_THREAD") == Some("1")
        && (env.var("SUPERALIGNED_SPACE_ID").is_some() || !in_terminal(env))
}

pub const NOTIFY_TIMEOUT_MS: u64 = 5_000;
pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
pub const MIN_TIMEOUT_MS: u64 = 500;
pub const HARNESS_MARGIN_MS: u64 = 1_000;
pub const MAX_CONTEXT_BYTES: usize = 32_768;
pub const MAX_STDIN_BYTES: usize = 4 * 1024 * 1024;
const CIRCUIT_OPEN_SECS: i64 = 5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReply {
    pub context: Vec<ContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolDecision {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolGuardReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ToolDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<ContextItem>,
}

pub fn context_result_schema() -> Result<ResultSchema<ContextReply>, HookError> {
    ResultSchema::new(json!({
        "type": "object",
        "properties": {
            "context": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "content": { "type": "string" } },
                    "required": ["content"]
                }
            },
            "warnings": {
                "type": "array",
                "items": { "type": "string" }
            },
            "notices": {
                "type": "array",
                "items": { "type": "string" }
            }
        },
        "required": ["context"]
    }))
    .map_err(|err| HookError::protocol(err.to_string()))
}

pub fn tool_guard_result_schema() -> Result<ResultSchema<ToolGuardReply>, HookError> {
    ResultSchema::new(json!({
        "type": "object",
        "properties": {
            "decision": { "type": "string", "enum": ["allow", "deny"] },
            "reason": { "type": "string" },
            "context": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": { "content": { "type": "string" } },
                    "required": ["content"]
                }
            }
        }
    }))
    .map_err(|err| HookError::protocol(err.to_string()))
}

#[must_use]
pub fn client_info(harness: HarnessId, harness_version: Option<&str>) -> ClientInfo {
    ClientInfo {
        name: CLIENT_NAME.to_owned(),
        version: Some(VERSION.to_owned()),
        harness: Some(SoftwareRef {
            name: harness.as_str().to_owned(),
            version: harness_version.map(str::to_owned),
        }),
    }
}

#[derive(Debug, Clone, Default)]
pub struct DispatchOptions {
    pub harness_version: Option<String>,
    pub servers: Option<Vec<ServerEntry>>,
    pub notify_timeout_ms: Option<u64>,
    pub request_timeout_ms: Option<u64>,
    pub hook_timeout_ms: Option<u64>,
    pub event: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub env: Option<HookEnv>,
    pub dispatch: DispatchOptions,
}

fn cap_context(parts: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut used = 0usize;
    for part in parts {
        let size = part.len();
        if part.trim().is_empty() || used.saturating_add(size) > MAX_CONTEXT_BYTES {
            continue;
        }
        used += size;
        out.push(part);
    }
    out
}

async fn resolve_authorization(
    env: &HookEnv,
    server: &ServerEntry,
    rejected: Option<&str>,
    limit: Duration,
) -> Result<Option<String>, String> {
    let cloud = Bearer::for_url(&env.home, &server.endpoint);
    if cloud.is_some() {
        let rejected = rejected.and_then(|h| h.strip_prefix("Bearer "));
        let token = cloud.token_within(rejected, limit).await?;
        return Ok(token.map(|t| format!("Bearer {t}")));
    }
    match &server.auth {
        ServerAuth::None => Ok(None),
        ServerAuth::Token | ServerAuth::Oauth { .. } => {
            let cred = read_file_credential(env, &server.name)
                .map_err(|e| format!("{}: {e}", server.name))?;
            match cred {
                Some(c) => Ok(Some(format!("Bearer {}", c.access_token))),
                None => Err(format!("{} has no credential", server.name)),
            }
        }
    }
}

fn notify_event(client: &Client, event: &AclpEvent) -> Result<(), ClientError> {
    match event {
        AclpEvent::SessionStarted(p) => client.notify(p),
        AclpEvent::SessionEnded(p) => client.notify(p),
        AclpEvent::InputSubmitted(p) => client.notify(p),
        AclpEvent::ToolRequested(p) => client.notify(p),
        AclpEvent::ToolFinished(p) => client.notify(p),
        AclpEvent::ContextCompactionRequested(p) => client.notify(p),
        AclpEvent::ModelFinished(p) => client.notify(p),
        AclpEvent::AgentStarted(p) => client.notify(p),
        AclpEvent::AgentFinished(p) => client.notify(p),
        AclpEvent::RunFinished(p) => client.notify(p),
        AclpEvent::WorkspaceChanged(p) => client.notify(p),
    }
}

async fn request_context(
    client: &Client,
    event: &AclpEvent,
    schema: &ResultSchema<ContextReply>,
) -> Result<ContextReply, ClientError> {
    match event {
        AclpEvent::SessionStarted(p) => client.request(p, schema).await,
        AclpEvent::SessionEnded(p) => client.request(p, schema).await,
        AclpEvent::InputSubmitted(p) => client.request(p, schema).await,
        AclpEvent::ToolRequested(p) => client.request(p, schema).await,
        AclpEvent::ToolFinished(p) => client.request(p, schema).await,
        AclpEvent::ContextCompactionRequested(p) => client.request(p, schema).await,
        AclpEvent::ModelFinished(p) => client.request(p, schema).await,
        AclpEvent::AgentStarted(p) => client.request(p, schema).await,
        AclpEvent::AgentFinished(p) => client.request(p, schema).await,
        AclpEvent::RunFinished(p) => client.request(p, schema).await,
        AclpEvent::WorkspaceChanged(p) => client.request(p, schema).await,
    }
}

struct ServerRunResult {
    name: String,
    failure: Option<String>,
    warnings: Vec<String>,
    notices: Vec<String>,
    context: Vec<String>,
    blocked: Option<String>,
    denied: bool,
}

#[derive(Clone)]
struct ServerDispatchContext {
    env: HookEnv,
    info: ClientInfo,
    messages: Arc<[HookMessage]>,
    context_schema: Option<ResultSchema<ContextReply>>,
    tool_schema: Option<ResultSchema<ToolGuardReply>>,
    notify_timeout_ms: u64,
    request_timeout_ms: u64,
    read_only: bool,
    health: Arc<BTreeMap<String, crate::health::HealthEntry>>,
}

fn record_request_failure(
    server: &ServerEntry,
    reason: String,
    blocked: &mut Option<String>,
    failures: &Mutex<Vec<String>>,
) {
    if server.on_error == Some(OnError::Deny) && blocked.is_none() {
        *blocked = Some(format!("{}: {reason}", server.name));
    }
    if let Ok(mut list) = failures.lock() {
        list.push(reason);
    }
}

fn setup_failure(server: ServerEntry, wanted: &[&HookMessage], reason: String) -> ServerRunResult {
    let should_block = server.on_error == Some(OnError::Deny)
        && wanted
            .iter()
            .any(|m| m.guarded && server.requests.iter().any(|r| r == m.method()));
    let blocked = should_block.then(|| format!("{}: {reason}", server.name));
    ServerRunResult {
        name: server.name,
        failure: Some(reason),
        warnings: Vec::new(),
        notices: Vec::new(),
        context: Vec::new(),
        blocked,
        denied: false,
    }
}

fn circuit_open(
    health: &BTreeMap<String, crate::health::HealthEntry>,
    server: &str,
) -> Option<String> {
    let entry = health.get(server)?;
    if entry.ok {
        return None;
    }
    let err = entry.error.as_deref()?;
    let at = chrono::DateTime::parse_from_rfc3339(&entry.at).ok()?;
    let age = chrono::Utc::now().signed_duration_since(at.with_timezone(&chrono::Utc));
    if age.num_seconds() < 0 || age.num_seconds() >= CIRCUIT_OPEN_SECS {
        return None;
    }
    let lower = err.to_ascii_lowercase();
    if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection refused")
        || lower.contains("connect")
        || lower.contains("dns")
        || lower.contains("unreachable")
    {
        return Some(err.to_owned());
    }
    None
}

async fn run_for_server(
    ctx: ServerDispatchContext,
    server: ServerEntry,
) -> Option<ServerRunResult> {
    let wanted: Vec<&HookMessage> = ctx
        .messages
        .iter()
        .filter(|m| {
            server.events.iter().any(|e| e == m.method())
                && (!ctx.read_only
                    || (m.guarded && server.requests.iter().any(|r| r == m.method())))
        })
        .collect();
    if wanted.is_empty() {
        return None;
    }

    let has_guarded = wanted
        .iter()
        .any(|m| m.guarded && server.requests.iter().any(|r| r == m.method()));
    if !has_guarded && let Some(prev) = circuit_open(&ctx.health, &server.name) {
        return Some(setup_failure(
            server,
            &wanted,
            format!("skipped (recent error: {prev})"),
        ));
    }

    let budget_ms = if has_guarded {
        ctx.request_timeout_ms
    } else {
        ctx.notify_timeout_ms
    };
    let deadline = Instant::now() + Duration::from_millis(budget_ms);
    let remaining = || deadline.saturating_duration_since(Instant::now());

    let auth = resolve_authorization(&ctx.env, &server, None, remaining()).await;
    let res = send_to_server(&ctx, server.clone(), &wanted, auth.clone(), remaining()).await;
    let refused = ClientError::Status(401).to_string();
    let Ok(Some(old)) = auth else {
        return Some(res);
    };
    if res.failure.as_ref() != Some(&refused) || remaining().is_zero() {
        return Some(res);
    }
    match resolve_authorization(&ctx.env, &server, Some(&old), remaining()).await {
        Ok(Some(next)) if next == old => Some(res),
        next => {
            if remaining().is_zero() {
                return Some(res);
            }
            Some(send_to_server(&ctx, server, &wanted, next, remaining()).await)
        }
    }
}

async fn send_to_server(
    ctx: &ServerDispatchContext,
    server: ServerEntry,
    wanted: &[&HookMessage],
    auth: Result<Option<String>, String>,
    timeout: Duration,
) -> ServerRunResult {
    let auth_header = match auth {
        Ok(header) => header,
        Err(reason) => return setup_failure(server, wanted, reason),
    };

    if timeout.is_zero() {
        return setup_failure(server, wanted, "timed out".to_owned());
    }

    let failures: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let failure_sink = Arc::clone(&failures);
    let mut opts = ClientOptions::new(&server.endpoint)
        .timeout(timeout)
        .client(ctx.info.clone())
        .on_error(move |err| {
            if let Ok(mut list) = failure_sink.lock() {
                list.push(err.to_string());
            }
        });
    if let Some(header) = auth_header {
        opts = opts.authorization(header);
    }

    let client = match Client::new(opts) {
        Ok(client) => client,
        Err(err) => return setup_failure(server, wanted, err.to_string()),
    };

    let mut context = Vec::new();
    let mut warnings = Vec::new();
    let mut notices = Vec::new();
    let mut blocked: Option<String> = None;
    let mut denied = false;

    let shared_deadline = Instant::now() + timeout;
    for message in wanted {
        let is_request = message.guarded && server.requests.iter().any(|r| r == message.method());
        if matches!(message.event, AclpEvent::SessionStarted(_)) {
            let remaining = shared_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if is_request {
                    record_request_failure(
                        &server,
                        ClientError::Deadline.to_string(),
                        &mut blocked,
                        &failures,
                    );
                } else if let Ok(mut list) = failures.lock() {
                    list.push(ClientError::Deadline.to_string());
                }
                continue;
            }
            match tokio::time::timeout(remaining, client.flush()).await {
                Ok(Ok(())) => {}
                Ok(Err(flush_err)) => {
                    let timed_out = flush_err
                        .failures()
                        .iter()
                        .any(|e| matches!(e, ClientError::Deadline));
                    if let Ok(mut list) = failures.lock() {
                        list.extend(flush_err.failures().iter().map(ToString::to_string));
                    }
                    if timed_out {
                        if is_request && server.on_error == Some(OnError::Deny) && blocked.is_none()
                        {
                            blocked = Some(format!("{}: {}", server.name, ClientError::Deadline));
                        }
                        continue;
                    }
                }
                Err(_) => {
                    if is_request {
                        record_request_failure(
                            &server,
                            ClientError::Deadline.to_string(),
                            &mut blocked,
                            &failures,
                        );
                    } else if let Ok(mut list) = failures.lock() {
                        list.push(ClientError::Deadline.to_string());
                    }
                    continue;
                }
            }
        }
        if !is_request {
            if let Err(err) = notify_event(&client, &message.event)
                && let Ok(mut list) = failures.lock()
            {
                list.push(err.to_string());
            }
            continue;
        }
        match &message.event {
            AclpEvent::ToolRequested(params) => {
                let Some(tool_schema) = &ctx.tool_schema else {
                    record_request_failure(
                        &server,
                        "missing tool guard schema".to_owned(),
                        &mut blocked,
                        &failures,
                    );
                    continue;
                };
                match client.request(params, tool_schema).await {
                    Ok(reply) if reply.decision == Some(ToolDecision::Deny) => {
                        let detail = reply.reason.unwrap_or_else(|| "denied".to_owned());
                        denied = true;
                        if blocked.is_none() {
                            blocked = Some(format!("{}: {detail}", server.name));
                        }
                    }
                    Ok(reply) => context.extend(reply.context.into_iter().map(|c| c.content)),
                    Err(err) => {
                        record_request_failure(&server, err.to_string(), &mut blocked, &failures)
                    }
                }
            }
            other => {
                let Some(context_schema) = &ctx.context_schema else {
                    record_request_failure(
                        &server,
                        "missing context schema".to_owned(),
                        &mut blocked,
                        &failures,
                    );
                    continue;
                };
                let res = if matches!(other, AclpEvent::SessionStarted(_)) {
                    let remaining = shared_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        Err(ClientError::Deadline)
                    } else {
                        tokio::time::timeout(
                            remaining,
                            request_context(&client, other, context_schema),
                        )
                        .await
                        .unwrap_or(Err(ClientError::Deadline))
                    }
                } else {
                    request_context(&client, other, context_schema).await
                };
                match res {
                    Ok(reply) => {
                        context.extend(reply.context.into_iter().map(|c| c.content));
                        warnings.extend(
                            reply
                                .warnings
                                .into_iter()
                                .map(|w| w.trim().to_owned())
                                .filter(|w| !w.is_empty()),
                        );
                        notices.extend(reply.notices);
                    }
                    Err(err) => {
                        record_request_failure(&server, err.to_string(), &mut blocked, &failures)
                    }
                }
            }
        }
    }

    if let Err(flush_err) = client.flush().await
        && let Ok(mut list) = failures.lock()
    {
        list.extend(flush_err.failures().iter().map(ToString::to_string));
    }

    let first_failure = failures.lock().ok().and_then(|list| list.first().cloned());
    ServerRunResult {
        name: server.name,
        failure: first_failure,
        warnings,
        notices,
        context,
        blocked,
        denied,
    }
}

pub async fn dispatch(
    env: &HookEnv,
    harness: HarnessId,
    messages: &[HookMessage],
    opts: &DispatchOptions,
) -> Result<Outcome, HookError> {
    if messages.is_empty() {
        return Ok(Outcome::default());
    }

    let read_only = is_memory_read_only(env);
    let filtered: Vec<HookMessage> = if read_only {
        messages
            .iter()
            .filter(|m| allowed_in_read_only(m))
            .cloned()
            .collect()
    } else {
        messages.to_vec()
    };
    if filtered.is_empty() {
        return Ok(Outcome::default());
    }

    let mut servers = match &opts.servers {
        Some(list) => list.clone(),
        None => servers_for_harness(env, harness)?,
    };
    if app_sends_turns(env) {
        servers.retain(|s| !matches!(s.name.as_str(), "superaligned" | "bfm"));
    }
    if servers.is_empty() {
        return Ok(Outcome::default());
    }

    let needs_tool_schema = filtered.iter().any(|m| {
        m.guarded
            && matches!(m.event, AclpEvent::ToolRequested(_))
            && servers
                .iter()
                .any(|s| s.requests.iter().any(|r| r == m.method()))
    });
    let needs_context_schema = filtered.iter().any(|m| {
        m.guarded
            && !matches!(m.event, AclpEvent::ToolRequested(_))
            && servers
                .iter()
                .any(|s| s.requests.iter().any(|r| r == m.method()))
    });
    let base_ctx = ServerDispatchContext {
        env: env.clone(),
        info: client_info(harness, opts.harness_version.as_deref()),
        messages: Arc::from(filtered),
        context_schema: if needs_context_schema {
            Some(context_result_schema()?)
        } else {
            None
        },
        tool_schema: if needs_tool_schema {
            Some(tool_guard_result_schema()?)
        } else {
            None
        },
        notify_timeout_ms: deadline(opts.notify_timeout_ms, NOTIFY_TIMEOUT_MS, opts),
        request_timeout_ms: deadline(opts.request_timeout_ms, REQUEST_TIMEOUT_MS, opts),
        read_only,
        health: Arc::new(load_health(env).unwrap_or_default()),
    };
    let event = opts
        .event
        .clone()
        .unwrap_or_else(|| messages[0].method().to_owned());

    let mut handles = Vec::with_capacity(servers.len());
    for server in servers {
        let ctx = base_ctx.clone();
        handles.push(tokio::spawn(async move {
            let started = Instant::now();
            run_for_server(ctx, server)
                .await
                .map(|res| (res, started.elapsed()))
        }));
    }

    let mut health_results: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut context = Vec::new();
    let mut notices = Vec::new();
    let mut blocked: Option<String> = None;
    let mut failed: Vec<String> = Vec::new();

    for handle in handles {
        if let Ok(Some((res, elapsed))) = handle.await {
            let outcome = if res.denied {
                HookRunOutcome::Denied
            } else if res.failure.is_some() {
                HookRunOutcome::Failed
            } else {
                HookRunOutcome::Ok
            };
            log_hook(
                env,
                &HookLogEntry {
                    harness: harness.as_str(),
                    event: &event,
                    server: &res.name,
                    duration_ms: elapsed.as_millis(),
                    outcome,
                    error: res.failure.as_deref(),
                },
            );
            if let Some(reason) = &res.failure {
                failed.push(format!("{}: {reason}", res.name));
            }
            for warning in &res.warnings {
                failed.push(format!("{}: {warning}", res.name));
            }
            health_results.insert(res.name, res.failure);
            if blocked.is_none()
                && let Some(reason) = res.blocked
            {
                blocked = Some(reason);
            }
            context.extend(res.context);
            notices.extend(res.notices);
        }
    }

    let _ = record_health(env, &health_results);

    let failed = (!failed.is_empty()).then(|| failed.join("; "));

    match blocked {
        Some(reason) => Ok(Outcome {
            context: Vec::new(),
            blocked: Some(reason),
            failed,
            notices,
        }),
        None => Ok(Outcome {
            context: cap_context(context),
            blocked: None,
            failed,
            notices,
        }),
    }
}

fn deadline(explicit: Option<u64>, base: u64, opts: &DispatchOptions) -> u64 {
    explicit.unwrap_or_else(|| {
        opts.hook_timeout_ms.map_or(base, |hook| {
            hook.saturating_sub(HARNESS_MARGIN_MS).max(MIN_TIMEOUT_MS)
        })
    })
}

pub async fn fire(
    harness: HarnessId,
    event: &str,
    payload: &Value,
    env: &HookEnv,
    opts: &DispatchOptions,
) -> Result<Outcome, HookError> {
    let adapter = adapter_for(harness);
    let messages = adapter.map_event(event, payload, Some(env));
    if messages.is_empty() {
        return Ok(Outcome::default());
    }
    let mut opts = opts.clone();
    opts.event.get_or_insert_with(|| event.to_owned());
    if opts.hook_timeout_ms.is_none() {
        opts.hook_timeout_ms = adapter.timeout_ms(event);
    }
    dispatch(env, harness, &messages, &opts).await
}

pub async fn run_hook(harness: &str, event: &str, stdin: &str, opts: RunOptions) -> HookOutput {
    let Some(harness_id) = HarnessId::parse(harness) else {
        let names: Vec<&str> = ALL_HARNESSES.iter().map(|h| h.as_str()).collect();
        return HookOutput::stderr(
            format!("usage: aclp-hook <{}> <native-event>\n", names.join("|")),
            0,
        );
    };
    if event.is_empty() {
        let names: Vec<&str> = ALL_HARNESSES.iter().map(|h| h.as_str()).collect();
        return HookOutput::stderr(
            format!("usage: aclp-hook <{}> <native-event>\n", names.join("|")),
            0,
        );
    }
    if stdin.len() > MAX_STDIN_BYTES {
        return HookOutput::stderr("aclp-hook: Hook payload exceeds 4 MiB\n", 0);
    }

    let payload: Value = if stdin.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        match serde_json::from_str(stdin) {
            Ok(val) => val,
            Err(_) => {
                return HookOutput::stderr("aclp-hook: the hook payload is not JSON\n", 0);
            }
        }
    };

    let env = opts.env.unwrap_or_else(HookEnv::current);
    let outcome = match fire(harness_id, event, &payload, &env, &opts.dispatch).await {
        Ok(outcome) => outcome,
        Err(err) => return HookOutput::stderr(format!("aclp-hook: {err}\n"), 0),
    };

    let mut output = adapter_for(harness_id).render(event, &outcome, Some(&payload));
    if let Some(failed) = &outcome.failed
        && output.exit_code == 0
        && output.stderr.is_none()
    {
        output.stderr = Some(format!("ACLP warning, continuing without it: {failed}\n"));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_is_installed_timeout_minus_margin() {
        let opts = DispatchOptions {
            hook_timeout_ms: Some(15_000),
            ..DispatchOptions::default()
        };

        assert_eq!(deadline(None, REQUEST_TIMEOUT_MS, &opts), 14_000);
        assert_eq!(deadline(Some(300), REQUEST_TIMEOUT_MS, &opts), 300);

        let short = DispatchOptions {
            hook_timeout_ms: Some(5_000),
            ..DispatchOptions::default()
        };

        assert_eq!(deadline(None, REQUEST_TIMEOUT_MS, &short), 4_000);
        assert_eq!(
            deadline(None, REQUEST_TIMEOUT_MS, &DispatchOptions::default()),
            REQUEST_TIMEOUT_MS
        );
    }

    #[test]
    fn adapters_report_the_installed_timeouts() {
        let claude = adapter_for(HarnessId::ClaudeCode);

        assert_eq!(claude.timeout_ms("UserPromptSubmit"), Some(15_000));
        assert_eq!(claude.timeout_ms("PreToolUse"), Some(5_000));
    }

    #[test]
    fn memory_read_only_env_flag_parses_truthy_and_falsy_values() {
        let base = HookEnv::with_paths("/tmp", "/tmp");
        assert!(!is_memory_read_only(&base));
        for truthy in ["1", "true", "TRUE", " True "] {
            let env = base.clone().with_var(MEMORY_READ_ONLY_ENV, truthy);
            assert!(is_memory_read_only(&env), "{truthy:?}");
        }
        for falsy in ["", "0", "false", "FALSE", "no"] {
            let env = base.clone().with_var(MEMORY_READ_ONLY_ENV, falsy);
            assert!(!is_memory_read_only(&env), "{falsy:?}");
        }
    }

    #[test]
    fn the_app_sends_the_turns_of_its_chats_but_not_of_a_terminal() {
        type Var = (&'static str, &'static str);
        const CHAT: Var = ("SUPERALIGNED_APP_THREAD", "1");
        const SPACE: Var = ("SUPERALIGNED_SPACE_ID", "sp-1");
        const TERM: Var = ("TERM", "xterm-256color");
        const PWD: Var = ("PWD", "/work");
        let cases: [(Platform, &[Var], bool); 16] = [
            (Platform::Linux, &[], false),
            (Platform::Linux, &[SPACE], false),
            (Platform::Linux, &[("SUPERALIGNED_APP_THREAD", "0")], false),
            (Platform::Linux, &[CHAT], true),
            (Platform::Linux, &[CHAT, PWD], true),
            (Platform::Linux, &[CHAT, ("TERM", "dumb")], true),
            (Platform::Linux, &[CHAT, ("TERM", "linux")], true),
            (Platform::Linux, &[CHAT, TERM], false),
            (Platform::MacOs, &[CHAT], true),
            (Platform::MacOs, &[CHAT, PWD, TERM], false),
            (Platform::MacOs, &[CHAT, SPACE], true),
            (Platform::MacOs, &[CHAT, SPACE, TERM], true),
            (Platform::Windows, &[CHAT, PWD], true),
            (Platform::Windows, &[CHAT], false),
            (Platform::Windows, &[CHAT, PWD, TERM], false),
            (Platform::Windows, &[CHAT, SPACE], true),
        ];
        for (platform, vars, expected) in cases {
            let env = vars.iter().fold(
                HookEnv::with_paths("/tmp", "/tmp").with_platform(platform),
                |env, (k, v)| env.with_var(*k, *v),
            );
            assert_eq!(app_sends_turns(&env), expected, "{platform:?} {vars:?}");
        }
    }
}
