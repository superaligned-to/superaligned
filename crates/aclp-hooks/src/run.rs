use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp::events::{ClientInfo, SoftwareRef};
use aclp::{Client, ClientError, ClientOptions, ResultSchema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::adapters::adapter_for;
use crate::credentials::read_file_credential;
use crate::error::HookError;
use crate::health::record_health;
use crate::paths::HookEnv;
use crate::registry::{OnError, ServerAuth, ServerEntry, on_error_for, servers_for_harness};
use crate::types::{ALL_HARNESSES, AclpEvent, HarnessId, HookMessage, HookOutput, Outcome};

pub const CLIENT_NAME: &str = "aclp";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub const NOTIFY_TIMEOUT_MS: u64 = 5_000;
pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
pub const MAX_CONTEXT_BYTES: usize = 32_768;
pub const MAX_STDIN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReply {
    pub context: Vec<ContextItem>,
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

fn resolve_authorization(env: &HookEnv, server: &ServerEntry) -> Result<Option<String>, String> {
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
    }
}

struct ServerRunResult {
    name: String,
    failure: Option<String>,
    context: Vec<String>,
    blocked: Option<String>,
}

#[derive(Clone)]
struct ServerDispatchContext {
    env: HookEnv,
    info: ClientInfo,
    messages: Arc<[HookMessage]>,
    context_schema: ResultSchema<ContextReply>,
    tool_schema: ResultSchema<ToolGuardReply>,
    notify_timeout_ms: u64,
    request_timeout_ms: u64,
}

fn record_request_failure(
    server: &ServerEntry,
    method: &str,
    reason: String,
    blocked: &mut Option<String>,
    failures: &Mutex<Vec<String>>,
) {
    if on_error_for(method, server.on_error) == OnError::Deny && blocked.is_none() {
        *blocked = Some(format!("{}: {reason}", server.name));
    }
    if let Ok(mut list) = failures.lock() {
        list.push(reason);
    }
}

fn setup_failure(server: ServerEntry, wanted: &[&HookMessage], reason: String) -> ServerRunResult {
    let should_block = wanted.iter().any(|m| {
        m.guarded
            && server.requests.iter().any(|r| r == m.method())
            && on_error_for(m.method(), server.on_error) == OnError::Deny
    });
    let blocked = should_block.then(|| format!("{}: {reason}", server.name));
    ServerRunResult {
        name: server.name,
        failure: Some(reason),
        context: Vec::new(),
        blocked,
    }
}

async fn run_for_server(
    ctx: ServerDispatchContext,
    server: ServerEntry,
) -> Option<ServerRunResult> {
    let wanted: Vec<&HookMessage> = ctx
        .messages
        .iter()
        .filter(|m| server.events.iter().any(|e| e == m.method()))
        .collect();
    if wanted.is_empty() {
        return None;
    }

    let has_guarded = wanted
        .iter()
        .any(|m| m.guarded && server.requests.iter().any(|r| r == m.method()));
    let timeout = Duration::from_millis(if has_guarded {
        ctx.request_timeout_ms
    } else {
        ctx.notify_timeout_ms
    });

    let auth_header = match resolve_authorization(&ctx.env, &server) {
        Ok(header) => header,
        Err(reason) => return Some(setup_failure(server, &wanted, reason)),
    };

    let failures: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let failure_sink = Arc::clone(&failures);
    let mut opts = ClientOptions::new(&server.endpoint)
        .timeout(timeout)
        .client(ctx.info)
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
        Err(err) => return Some(setup_failure(server, &wanted, err.to_string())),
    };

    let mut context = Vec::new();
    let mut blocked: Option<String> = None;

    for message in &wanted {
        let is_request = message.guarded && server.requests.iter().any(|r| r == message.method());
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
                match client.request(params, &ctx.tool_schema).await {
                    Ok(reply) if reply.decision == Some(ToolDecision::Deny) => {
                        let detail = reply.reason.unwrap_or_else(|| "denied".to_owned());
                        if blocked.is_none() {
                            blocked = Some(format!("{}: {detail}", server.name));
                        }
                    }
                    Ok(reply) => context.extend(reply.context.into_iter().map(|c| c.content)),
                    Err(err) => record_request_failure(
                        &server,
                        message.method(),
                        err.to_string(),
                        &mut blocked,
                        &failures,
                    ),
                }
            }
            other => match request_context(&client, other, &ctx.context_schema).await {
                Ok(reply) => context.extend(reply.context.into_iter().map(|c| c.content)),
                Err(err) => record_request_failure(
                    &server,
                    message.method(),
                    err.to_string(),
                    &mut blocked,
                    &failures,
                ),
            },
        }
    }

    if let Err(flush_err) = client.flush().await
        && let Ok(mut list) = failures.lock()
    {
        list.extend(flush_err.failures().iter().map(ToString::to_string));
    }

    let first_failure = failures.lock().ok().and_then(|list| list.first().cloned());
    Some(ServerRunResult {
        name: server.name,
        failure: first_failure,
        context,
        blocked,
    })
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

    let servers = match &opts.servers {
        Some(list) => list.clone(),
        None => servers_for_harness(env, harness)?,
    };
    if servers.is_empty() {
        return Ok(Outcome::default());
    }

    let base_ctx = ServerDispatchContext {
        env: env.clone(),
        info: client_info(harness, opts.harness_version.as_deref()),
        messages: Arc::from(messages.to_vec()),
        context_schema: context_result_schema()?,
        tool_schema: tool_guard_result_schema()?,
        notify_timeout_ms: opts.notify_timeout_ms.unwrap_or(NOTIFY_TIMEOUT_MS),
        request_timeout_ms: opts.request_timeout_ms.unwrap_or(REQUEST_TIMEOUT_MS),
    };

    let mut handles = Vec::with_capacity(servers.len());
    for server in servers {
        let ctx = base_ctx.clone();
        handles.push(tokio::spawn(
            async move { run_for_server(ctx, server).await },
        ));
    }

    let mut health_results: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut context = Vec::new();
    let mut blocked: Option<String> = None;

    for handle in handles {
        if let Ok(Some(res)) = handle.await {
            health_results.insert(res.name, res.failure);
            if blocked.is_none()
                && let Some(reason) = res.blocked
            {
                blocked = Some(reason);
            }
            context.extend(res.context);
        }
    }

    let _ = record_health(env, &health_results);

    match blocked {
        Some(reason) => Ok(Outcome {
            context: Vec::new(),
            blocked: Some(reason),
        }),
        None => Ok(Outcome {
            context: cap_context(context),
            blocked: None,
        }),
    }
}

pub async fn fire(
    harness: HarnessId,
    event: &str,
    payload: &Value,
    env: &HookEnv,
    opts: &DispatchOptions,
) -> Result<Outcome, HookError> {
    let messages = adapter_for(harness).map_event(event, payload, Some(env));
    if messages.is_empty() {
        return Ok(Outcome::default());
    }
    dispatch(env, harness, &messages, opts).await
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

    adapter_for(harness_id).render(event, &outcome, Some(&payload))
}
