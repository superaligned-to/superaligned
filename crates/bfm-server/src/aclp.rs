use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use aclp::events::{
    ContentBlock, InputSubmittedParams, ModelCompletion, ModelFinishedParams, SessionEndedParams,
    SessionStartedParams, ToolCompletion, ToolFinishedParams, WorkspaceChange,
    WorkspaceChangedParams,
};
use aclp::{CallbackError, Callbacks, Discovery, ResultSchema, Server, ServerOptions};
use bfm_core::access::{AccessContext, Capabilities};
use bfm_core::js_json::JsonValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::seam::{Backend, McpCall};
use bfm_core::log;

mod session;

use session::{Sessions, Workspace};

/// The `input.submitted` result contract, shared with every ACLP client BFM installs.
pub const CONTEXT_SCHEMA: &str = r#"{"type":"object","properties":{"context":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string","minLength":1},"content":{"type":"string"}},"required":["id","content"],"additionalProperties":false}}},"required":["context"],"additionalProperties":false}"#;

const MAX_ITEMS: usize = 8;

const MAX_BYTES: usize = 8192;

const QUEUE: usize = 256;

const DRAIN: Duration = Duration::from_secs(4);

// Observe-policy names predate this transport; persisted `observeEvents`
// settings still use them, so recall and capture keep their labels.
const RECALL_EVENT: &str = "context.resolve";

const MUTATING: [&str; 10] = [
    "Write",
    "Edit",
    "MultiEdit",
    "Bash",
    "apply_patch",
    "exec_command",
    "edit",
    "patch",
    "write",
    "shell",
];

#[must_use]
pub fn is_mutating(name: &str) -> bool {
    MUTATING.contains(&name)
}

const SUMMARY_KEYS: [&str; 6] = [
    "file_path",
    "filePath",
    "path",
    "command",
    "description",
    "pattern",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub id: String,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReply {
    pub context: Vec<ContextItem>,
}

/// Compiles [`CONTEXT_SCHEMA`].
///
/// # Errors
///
/// Only if the constant stops being a valid Draft-07 schema, which the tests rule out.
pub fn context_schema() -> Result<ResultSchema<ContextReply>, String> {
    let schema = serde_json::from_str(CONTEXT_SCHEMA).map_err(|e| e.to_string())?;

    ResultSchema::new(schema).map_err(|e| e.to_string())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Job {
    session: String,
    role: &'static str,
    content: String,
    event: &'static str,
    flush: bool,
    /// The session's repository or directory when the job was queued.
    workspace: Option<String>,
}

struct Ctx {
    backend: Arc<dyn Backend>,
    read_namespaces: Vec<String>,
    write_namespace: String,
}

struct Hooks {
    ctx: Arc<Ctx>,
    jobs: mpsc::Sender<Job>,
    sessions: Sessions,
}

fn text(v: &str) -> JsonValue {
    JsonValue::String(v.to_owned())
}

fn object(fields: Vec<(&str, JsonValue)>) -> JsonValue {
    JsonValue::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

#[must_use]
pub fn prompt(params: &InputSubmittedParams) -> String {
    params
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn arg<'a>(args: Option<&'a Value>, key: &str) -> Option<&'a str> {
    args?
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

#[must_use]
pub fn summary(name: &str, args: Option<&Value>, status: Option<&str>) -> String {
    let mut lines = vec![format!("tool: {name}")];

    for k in SUMMARY_KEYS {
        if let Some(v) = arg(args, k) {
            lines.push(format!("{k}: {v}"));
        } else if matches!(k, "path" | "file_path" | "filePath")
            && let Some(paths) = args.and_then(|a| a.get(k)).and_then(Value::as_array)
        {
            let named = paths.iter().take(32).filter_map(Value::as_str);

            for path in named.filter(|p| !p.is_empty()) {
                lines.push(format!("{k}: {path}"));
            }
        }
    }

    if let Some(s) = status {
        lines.push(format!("status: {s}"));
    }

    lines.join("\n")
}

/// The capture a tool observation queues, if the tool ran and can change the workspace.
#[must_use]
pub fn tool_job(params: &ToolFinishedParams) -> Option<Job> {
    let name = params.call.name.as_str();

    if !is_mutating(name) {
        return None;
    }

    let status = match &params.outcome {
        ToolCompletion::Succeeded { .. } => Some("success"),
        ToolCompletion::Failed { .. } => Some("failure"),
        ToolCompletion::Cancelled { .. } => Some("cancelled"),
        ToolCompletion::Unknown { .. } => None,
        ToolCompletion::Denied { .. } => return None,
    };

    Some(Job {
        session: params.session_id.clone(),
        role: "assistant",
        content: summary(name, params.call.arguments.as_ref(), status),
        event: "tool.completed",
        flush: false,
        workspace: None,
    })
}

/// The capture of a model's reply: the text of a step that called no tools,
/// which is what the agent said to the user rather than how it got there.
#[must_use]
pub fn reply_job(params: &ModelFinishedParams) -> Option<Job> {
    let ModelCompletion::Succeeded { output: Some(out) } = &params.outcome else {
        return None;
    };

    if out.calls.as_ref().is_some_and(|c| !c.is_empty()) {
        return None;
    }

    let text = out
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");

    let text = text.trim();

    if text.is_empty() {
        return None;
    }

    // Observe-policy names predate assistant capture; a reply is a message of
    // the conversation like the prompt, so it shares the prompt's switch.
    Some(Job {
        session: params.session_id.clone(),
        role: "assistant",
        content: text.to_owned(),
        event: "message.received",
        flush: false,
        workspace: None,
    })
}

#[must_use]
pub fn build_items(
    memories: Vec<ContextItem>,
    max_items: usize,
    max_bytes: usize,
) -> Vec<ContextItem> {
    let mut kept: Vec<ContextItem> = Vec::new();

    let mut bytes = 2usize;

    for item in memories.into_iter().filter(|m| !m.id.is_empty()) {
        if kept.len() >= max_items {
            break;
        }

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

fn memories(result: &JsonValue) -> Vec<ContextItem> {
    let entries = result.get("memories").and_then(JsonValue::as_array);

    entries
        .into_iter()
        .flatten()
        .filter_map(|m| {
            Some(ContextItem {
                id: m.get("id")?.as_str()?.to_owned(),
                content: m.get("content")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

impl Ctx {
    async fn tool(&self, name: &str, args: JsonValue) -> Result<JsonValue, String> {
        self.backend.refresh().await.map_err(|f| f.message)?;

        let access = AccessContext {
            token_id: "local",
            read_namespaces: &self.read_namespaces,
            write_namespace: &self.write_namespace,
            capabilities: Capabilities { admin: true },
        };

        let rpc = object(vec![
            ("jsonrpc", text("2.0")),
            ("id", text("aclp")),
            ("method", text("tools/call")),
            (
                "params",
                object(vec![("name", text(name)), ("arguments", args)]),
            ),
        ]);

        let out = self
            .backend
            .mcp(&McpCall {
                principal: &(),
                access: &access,
                agent: None,
                rpc: &rpc,
            })
            .await
            .map_err(|f| f.message)?;

        if let Some(err) = out.get("error") {
            let msg = err.get("message").and_then(JsonValue::as_str);

            return Err(format!("{name}: {}", msg.unwrap_or("failed")));
        }

        let body = out
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(JsonValue::as_array)
            .and_then(|c| c.first())
            .and_then(|c| c.get("text"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| format!("{name}: empty result"))?;

        JsonValue::from_json_str(body).map_err(|e| format!("{name}: {e}"))
    }

    async fn recall(
        &self,
        session: &str,
        prompt: &str,
        workspace: Option<&str>,
    ) -> Result<Vec<ContextItem>, String> {
        let mut args = vec![
            ("prompt", text(prompt)),
            ("limit", JsonValue::Number(MAX_ITEMS as f64)),
            ("sessionKey", text(session)),
            ("harnessEvent", text(RECALL_EVENT)),
            ("withMemories", JsonValue::Bool(true)),
        ];

        if let Some(w) = workspace {
            args.push(("workspace", text(w)));
        }

        let recalled = self.tool("recall_run", object(args)).await?;

        Ok(build_items(memories(&recalled), MAX_ITEMS, MAX_BYTES))
    }

    async fn observe(&self, job: Job) {
        let mut args = vec![
            ("sessionKey", text(&job.session)),
            ("role", text(job.role)),
            ("content", JsonValue::String(job.content)),
            ("harnessEvent", text(job.event)),
        ];

        if job.flush {
            args.push(("flush", JsonValue::Bool(true)));
        }

        if let Some(w) = job.workspace {
            args.push(("workspace", JsonValue::String(w)));
        }

        if let Err(err) = self.tool("turn_observe", object(args)).await {
            log::warn("server", &format!("aclp: turn_observe: {err}"), &[]);
        }
    }
}

impl Hooks {
    fn enqueue(&self, mut job: Job) {
        if job.workspace.is_none() {
            job.workspace = self.sessions.workspace(&job.session);
        }

        if self.jobs.try_send(job).is_err() {
            log::warn("server", "aclp: capture queue full; dropped", &[]);
        }
    }

    fn capture_prompt(&self, params: &InputSubmittedParams, prompt: &str) {
        if prompt.is_empty() {
            return;
        }

        self.enqueue(Job {
            session: params.session_id.clone(),
            role: "user",
            content: prompt.to_owned(),
            event: "message.received",
            flush: false,
            workspace: None,
        });
    }
}

fn callbacks(hooks: &Arc<Hooks>, schema: &ResultSchema<ContextReply>) -> Callbacks {
    let input = Arc::clone(hooks);

    let tool = Arc::clone(hooks);

    let end = Arc::clone(hooks);

    let moved = Arc::clone(hooks);

    let reply = Arc::clone(hooks);

    Callbacks::new()
        .request(schema, move |params: InputSubmittedParams| {
            let hooks = Arc::clone(&input);

            async move {
                let prompt = prompt(&params);

                let workspace = params
                    .structured_content
                    .as_ref()
                    .and_then(Workspace::from_structured);

                if workspace.is_some() {
                    hooks.sessions.set_workspace(&params.session_id, workspace);
                }

                hooks.capture_prompt(&params, &prompt);

                if bfm_core::recall::gated(&prompt) {
                    return Ok(ContextReply::default());
                }

                let query = hooks.sessions.query(&params.session_id, &prompt, None);

                let here = hooks.sessions.workspace(&params.session_id);

                let context = hooks
                    .ctx
                    .recall(&params.session_id, &query, here.as_deref())
                    .await?;

                Ok::<_, String>(ContextReply { context })
            }
        })
        .notification(move |params: ToolFinishedParams| {
            if let Some(job) = tool_job(&params) {
                tool.enqueue(job);
            }

            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: ModelFinishedParams| {
            if let Some(job) = reply_job(&params) {
                reply.enqueue(job);
            }

            async { Ok::<_, Infallible>(()) }
        })
        .notification(|_: SessionStartedParams| async { Ok::<_, Infallible>(()) })
        .notification(move |params: WorkspaceChangedParams| {
            if let Some(id) = &params.session_id {
                let workspace = match params.change {
                    WorkspaceChange::Closed => None,
                    WorkspaceChange::Opened | WorkspaceChange::Updated => {
                        Workspace::from_ref(&params.workspace.uri, params.workspace.name.as_deref())
                    }
                };

                moved.sessions.set_workspace(id, workspace);
            }

            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: SessionEndedParams| {
            let workspace = end.sessions.workspace(&params.session_id);

            end.sessions.end(&params.session_id);

            end.enqueue(Job {
                session: params.session_id,
                role: "assistant",
                content: String::new(),
                event: "session.ended",
                flush: true,
                workspace,
            });

            async { Ok::<_, Infallible>(()) }
        })
}

/// Serves ACLP callbacks on `listener` until `shutdown`, then drains queued captures.
///
/// A prompt sent as a request is captured and answered with recalled context; sent as a
/// notification it is only captured. Recall and capture run through the in-process MCP
/// tools, so namespace scoping and `observeEvents` policy match the `/mcp` surface.
pub async fn serve(
    listener: TcpListener,
    backend: Arc<dyn Backend>,
    read_namespaces: Vec<String>,
    write_namespace: String,
    shutdown: impl Future<Output = ()>,
) {
    let (jobs, mut rx) = mpsc::channel(QUEUE);

    let ctx = Arc::new(Ctx {
        backend,
        read_namespaces,
        write_namespace,
    });

    let worker = Arc::clone(&ctx);

    let mut forward = tokio::spawn(async move {
        while let Some(job) = rx.recv().await {
            worker.observe(job).await;
        }
    });

    let mut opts = ServerOptions::new().on_error(|err: &CallbackError| {
        log::warn("server", &format!("aclp: {err}"), &[]);
    });

    if let Ok(addr) = listener.local_addr() {
        opts = opts.discovery(Discovery::new(format!("http://{addr}/aclp")).name("bfm"));
    }

    let schema = match context_schema() {
        Ok(schema) => schema,
        Err(err) => {
            log::warn("server", &format!("aclp: server not started: {err}"), &[]);
            return;
        }
    };

    let callbacks = callbacks(
        &Arc::new(Hooks {
            ctx,
            jobs,
            sessions: Sessions::default(),
        }),
        &schema,
    );

    match Server::new(callbacks, opts) {
        Ok(server) => server.serve(listener, shutdown).await,
        Err(err) => log::warn("server", &format!("aclp: server not started: {err}"), &[]),
    }

    if tokio::time::timeout(DRAIN, &mut forward).await.is_err() {
        forward.abort();
        log::warn("server", "aclp: capture drain deadline elapsed", &[]);
    }
}

#[cfg(test)]
mod tests;
