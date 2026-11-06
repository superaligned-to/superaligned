mod changes;
mod forward;
#[cfg(test)]
mod tests;
mod upstream;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_context_lifecycle_protocol::protocol::{
    AuthGrantType, AuthMetadata, AuthorizationServer, Event, EventType, Id, Item, Limits,
    NonEmptyString, NonEmptyVec, PositiveCounter, Profile, ReceiptParams, ResolveParams, Scope,
    ScopeKind, ServerIdentity,
};
use agent_context_lifecycle_protocol::server::{
    EventContext, Handler, HandlerError, ResolveContext, Server, ServerOptions,
};
use agent_context_lifecycle_protocol::stdio::{ClosureReason, StreamOptions, serve_streams};
use memory_core::js_json::JsonValue;
use memory_service::env_compat::Env;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use crate::harness::credential::{AccessRequest, AccessResolution, resolve_access};
use crate::harness::http_client;
use crate::harness::settings::{read_settings, settings_path};
use changes::{POLL_EVERY, Served};
use forward::{Job, QUEUE};
use upstream::{Fail, Link, Upstream, object, text};

const SERVER_ID: &str = "memory";
const SERVER_NAME: &str = "Memory";
const SERVER_MAX_FRAME: u64 = 1_048_576;
const SERVER_MAX_INFLIGHT: u64 = 4;
const TIMEOUT_MS: u64 = 120_000;
const DISCOVERY_TIMEOUT_MS: u64 = 2_000;
const DRAIN_CAP_MS: u64 = 4_000;
// Internal one-process opt-in; never persisted in client settings or SDK wire
// data. The SDK's resolve deadline supplies the actual remaining work budget.
pub(crate) const NATIVE_SEMANTIC_BUDGET_ENV: &str = "MEMORY_NATIVE_SEMANTIC_BUDGET";
const PROTECTED_RESOURCE_PATH: &str = "/.well-known/oauth-protected-resource";
const AS_METADATA_PATH: &str = "/.well-known/oauth-authorization-server";
const BRIDGE_GRANTS: [AuthGrantType; 3] = [
    AuthGrantType::AuthorizationCode,
    AuthGrantType::DeviceCode,
    AuthGrantType::ClientCredentials,
];

#[derive(Clone, Debug, PartialEq)]
pub struct Memory {
    pub id: String,
    pub content: String,
}

#[derive(Debug, PartialEq)]
pub struct Query {
    pub prompt: String,
    pub max_items: usize,
    pub max_bytes: usize,
}

fn strings(value: Option<&JsonValue>) -> Vec<String> {
    value
        .and_then(JsonValue::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn size(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

pub fn query(req: &ResolveParams) -> Option<Query> {
    if req.scope.kind != ScopeKind::Project {
        return None;
    }
    let prompt = req.input.current_task.clone().unwrap_or_default();
    let max_items = size(req.budget.max_items.get());
    if prompt.is_empty() || max_items == 0 {
        return None;
    }
    Some(Query {
        prompt,
        max_items,
        max_bytes: size(req.budget.max_bytes.get()),
    })
}

pub fn build_items(
    scope: &Scope,
    memories: &[Memory],
    max_items: usize,
    max_bytes: usize,
) -> Vec<Item> {
    let mut kept: Vec<Item> = Vec::new();
    let mut bytes = 2usize;
    for m in memories {
        if kept.len() >= max_items {
            break;
        }
        let Ok(id) = Id::new(m.id.clone()) else {
            continue;
        };
        let item = Item {
            id,
            content: m.content.clone(),
            scope: scope.clone(),
            relevance: None,
            source_refs: Some(Vec::new()),
        };
        let len = serde_json::to_vec(&item).map_or(usize::MAX, |b| b.len());
        let len = len.saturating_add(usize::from(!kept.is_empty()));
        if bytes.saturating_add(len) > max_bytes {
            break;
        }
        bytes += len;
        kept.push(item);
    }
    kept
}

pub fn auth_metadata(
    base: &url::Url,
    prm: Option<&JsonValue>,
    metadata: Option<&JsonValue>,
) -> Option<AuthMetadata> {
    let resource = prm
        .and_then(|p| p.get("resource"))
        .and_then(JsonValue::as_str)
        .map_or_else(
            || base.join("/mcp").map(|u| u.to_string()).unwrap_or_default(),
            str::to_owned,
        );
    let authorization_server = strings(prm.and_then(|p| p.get("authorization_servers")))
        .into_iter()
        .next()
        .unwrap_or_else(|| base.as_str().trim_end_matches('/').to_owned());
    let advertised = strings(prm.and_then(|p| p.get("scopes_supported")));
    let scopes = if advertised.is_empty() {
        vec!["memory".to_owned()]
    } else {
        advertised
    };
    let supported = strings(metadata.and_then(|m| m.get("grant_types_supported")));
    let grant_types: Vec<AuthGrantType> = BRIDGE_GRANTS
        .into_iter()
        .filter(|g| supported.iter().any(|s| s == g.as_str()))
        .collect();
    let grant_types = if grant_types.is_empty() {
        vec![AuthGrantType::AuthorizationCode]
    } else {
        grant_types
    };
    Some(AuthMetadata::OAuth2 {
        resource: NonEmptyString::new(resource).ok()?,
        authorization_server: AuthorizationServer::new(authorization_server).ok()?,
        scopes: scopes
            .into_iter()
            .filter_map(|s| NonEmptyString::new(s).ok())
            .collect(),
        grant_types: Some(NonEmptyVec::new(grant_types).ok()?),
    })
}

pub fn parse_included(result_text: &str) -> Vec<String> {
    JsonValue::from_json_str(result_text)
        .ok()
        .and_then(|v| {
            v.get("includedMemories")
                .and_then(JsonValue::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|m| m.get("id").and_then(JsonValue::as_str).map(str::to_owned))
                        .collect()
                })
        })
        .unwrap_or_default()
}

pub fn parse_memories(result_text: &str) -> Vec<Memory> {
    JsonValue::from_json_str(result_text)
        .ok()
        .and_then(|v| {
            v.get("memories").and_then(JsonValue::as_array).map(|a| {
                a.iter()
                    .filter_map(|m| {
                        Some(Memory {
                            id: m.get("id")?.as_str()?.to_owned(),
                            content: m.get("content")?.as_str()?.to_owned(),
                        })
                    })
                    .collect()
            })
        })
        .unwrap_or_default()
}

async fn fetch_json(client: &reqwest::Client, base: &url::Url, path: &str) -> Option<JsonValue> {
    let target = base.join(path).ok()?;
    let res = client
        .get(target)
        .timeout(Duration::from_millis(DISCOVERY_TIMEOUT_MS))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let bytes = res.bytes().await.ok()?;
    JsonValue::from_json_str(&String::from_utf8_lossy(&bytes)).ok()
}

async fn discover(client: &reqwest::Client, base: &url::Url) -> Option<AuthMetadata> {
    let prm = fetch_json(client, base, PROTECTED_RESOURCE_PATH).await;
    let issuer = prm
        .as_ref()
        .and_then(|p| strings(p.get("authorization_servers")).into_iter().next())
        .and_then(|u| url::Url::parse(&u).ok())
        .unwrap_or_else(|| base.clone());
    let metadata = fetch_json(client, &issuer, AS_METADATA_PATH).await;
    auth_metadata(base, prm.as_ref(), metadata.as_ref())
}

pub struct Bridge {
    up: Arc<Upstream>,
    jobs: mpsc::Sender<Job>,
    served: Arc<Mutex<Served>>,
}

#[cfg(test)]
fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn remaining_work(deadline: Instant) -> Result<Duration, Fail> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(upstream::fail("context deadline elapsed"))
    } else {
        Ok(remaining)
    }
}

impl Bridge {
    async fn recall(
        &self,
        scope: &Scope,
        session: &str,
        q: &Query,
        token: Option<&str>,
        deadline: Instant,
    ) -> Result<Vec<Item>, Fail> {
        let mut args = vec![
            ("prompt", text(&q.prompt)),
            ("limit", JsonValue::Number(q.max_items as f64)),
            ("sessionKey", text(session)),
            ("harnessEvent", text("context.resolve")),
        ];
        if !self.up.settings.namespace.is_empty() {
            args.push(("namespace", text(&self.up.settings.namespace)));
        }
        let timeout = remaining_work(deadline)?;
        if self.up.native_semantic_budget {
            // Leave tail time for fresh lexical/graph retrieval, fetching the
            // selected memories, rendering and IPC. Service setup is charged
            // against this soft budget before query embedding starts.
            let semantic_ms = timeout.as_millis().saturating_sub(1000).clamp(1, 30000);
            args.push(("semanticBudgetMs", JsonValue::Number(semantic_ms as f64)));
        }
        let recalled = self
            .up
            .call_tool("recall_run", object(args), token, timeout)
            .await?;
        let ids = parse_included(&recalled);
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let fetched = self
            .up
            .call_tool(
                "memory_get_many",
                object(vec![(
                    "ids",
                    JsonValue::Array(ids.iter().map(|id| text(id)).collect()),
                )]),
                token,
                remaining_work(deadline)?,
            )
            .await?;
        let memories = parse_memories(&fetched);
        Ok(build_items(scope, &memories, q.max_items, q.max_bytes))
    }
}

impl Handler for Bridge {
    async fn resolve(&self, ctx: ResolveContext) -> Result<Vec<Item>, HandlerError> {
        let req = ctx.request();
        let Some(q) = query(req) else {
            return Ok(Vec::new());
        };
        self.up.remember_host(ctx.access_token()).await;
        let deadline = Instant::now() + ctx.remaining().min(Duration::from_millis(TIMEOUT_MS));
        let session = req.session_id.as_str();
        let items = self
            .recall(&req.scope, session, &q, ctx.access_token(), deadline)
            .await
            .map_err(|f| {
                self.up.log(format!("aclp: {}", f.message));
                f.err
            })?;
        if ctx.connection().profiles.contains(&Profile::ChangesV1)
            && let Ok(mut s) = self.served.lock()
        {
            s.record(
                session,
                items.iter().map(|i| i.id.as_str()).map(str::to_owned),
            );
        }
        Ok(items)
    }

    async fn on_event(&self, ev: Event, _ctx: EventContext) -> Result<(), HandlerError> {
        if ev.event_type == EventType::SessionEnded
            && let Ok(mut s) = self.served.lock()
        {
            s.forget(ev.session_id.as_str());
        }
        for job in forward::jobs(&ev) {
            if self.jobs.try_send(job).is_err() {
                self.up.log("aclp: event_queue_full; dropped".to_owned());
            }
        }
        Ok(())
    }

    async fn on_receipt(&self, _receipt: ReceiptParams) -> Result<(), HandlerError> {
        Ok(())
    }

    async fn authenticate(&self, token: &str) -> bool {
        self.up.remember_host(Some(token)).await;
        true
    }
}

fn options(auth: Option<AuthMetadata>) -> Option<ServerOptions> {
    let identity = ServerIdentity {
        id: Id::new(SERVER_ID).ok()?,
        name: SERVER_NAME.to_owned(),
    };
    let limits = Limits {
        max_frame_bytes: PositiveCounter::new(SERVER_MAX_FRAME).ok()?,
        max_inflight_resolves: PositiveCounter::new(SERVER_MAX_INFLIGHT).ok()?,
    };
    let mut opts = ServerOptions::new(identity, limits);
    opts.profiles = vec![Profile::EventsV1, Profile::ChangesV1];
    if let Some(a) = auth {
        opts.profiles.push(Profile::AuthV1);
        opts.auth = Some(a);
    }
    Some(opts)
}

fn flush_logs(logs: &mut mpsc::UnboundedReceiver<String>, stderr: &mut dyn Write) {
    while let Ok(line) = logs.try_recv() {
        let _ = writeln!(stderr, "{line}");
    }
}

async fn serve<R, W>(
    link: Link,
    metadata: Option<AuthMetadata>,
    poll_every: Duration,
    stdin: R,
    stdout: W,
    stderr: &mut dyn Write,
) -> i32
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (log, mut logs) = mpsc::unbounded_channel::<String>();
    let Some(mut opts) = options(metadata) else {
        let _ = writeln!(stderr, "memory: the aclp bridge could not start");
        return 1;
    };
    let diag = log.clone();
    opts.diagnostics = Some(Arc::new(move |code: &str| {
        let _ = diag.send(format!("aclp: {code}"));
    }));
    let up = Arc::new(Upstream::new(link, log));
    let (jobs, rx) = mpsc::channel(QUEUE);
    let served = Arc::new(Mutex::new(Served::default()));
    let bridge = Bridge {
        up: Arc::clone(&up),
        jobs,
        served: Arc::clone(&served),
    };
    let (Ok(server), Ok(transport)) = (
        Server::new(opts, bridge),
        serve_streams(stdin, stdout, StreamOptions::default()),
    ) else {
        let _ = writeln!(stderr, "memory: the aclp bridge could not start");
        return 1;
    };
    let mut fwd = tokio::spawn(forward::forward(Arc::clone(&up), rx));
    let poller = tokio::spawn(changes::poll(
        Arc::clone(&up),
        served,
        server.handle(),
        poll_every,
    ));
    let run = server.serve(transport);
    tokio::pin!(run);
    let closure = loop {
        tokio::select! {
            c = &mut run => break c,
            Some(line) = logs.recv() => {
                let _ = writeln!(stderr, "{line}");
            }
        }
    };
    poller.abort();
    let grace = Duration::from_millis(up.settings.timeout_ms.min(DRAIN_CAP_MS));
    if tokio::time::timeout(grace, &mut fwd).await.is_err() {
        fwd.abort();
        let _ = writeln!(stderr, "aclp: forward_grace_elapsed");
    }
    flush_logs(&mut logs, stderr);
    match (closure.reason, closure.code) {
        (ClosureReason::Eof | ClosureReason::Closed, _) => 0,
        (_, Some(code)) => {
            let _ = writeln!(stderr, "aclp: {code}; closing");
            1
        }
        (reason, None) => {
            let _ = writeln!(stderr, "aclp: {reason:?}; closing");
            1
        }
    }
}

pub async fn run<R, W>(stdin: R, stdout: W, stderr: &mut dyn Write, env: &Env, home: &str) -> i32
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let settings = read_settings(env, home);
    if settings.url.as_deref().is_none_or(str::is_empty) {
        let _ = writeln!(stderr, "memory: no harness settings; run `memory install`");
        return 1;
    }
    let req = AccessRequest {
        url: settings.url.clone().unwrap_or_default(),
        client_id: settings.client_id.clone(),
        legacy_token: settings.token.clone(),
        settings_file: settings_path(env, home),
        timeout_ms: Some(settings.timeout_ms),
        now_ms: None,
    };
    let (auth, access) = match resolve_access(&req).await {
        AccessResolution::Refused { message, .. } => {
            let _ = writeln!(stderr, "memory: {message}");
            return 1;
        }
        AccessResolution::Token(t) => (Some(format!("Bearer {t}")), Some(req)),
        AccessResolution::None => (None, None),
    };
    let Some(client) = http_client() else {
        let _ = writeln!(stderr, "memory: the aclp bridge could not start");
        return 1;
    };
    let base = settings
        .url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok());
    let metadata = match (&auth, &base) {
        (None, Some(base)) => discover(&client, base).await,
        _ => None,
    };
    let link = Link {
        settings,
        native_semantic_budget: env
            .get(NATIVE_SEMANTIC_BUDGET_ENV)
            .is_some_and(|value| value == "1"),
        auth,
        access,
        client,
    };
    serve(link, metadata, POLL_EVERY, stdin, stdout, stderr).await
}
