use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;

use aclp::events::{
    ContentBlock, ContextCompactionRequestedParams, InputSubmittedParams, ModelCompletion,
    ModelFinishedParams, SessionEndedParams, SessionStartedParams, ToolCompletion,
    ToolFinishedParams, WorkspaceChange, WorkspaceChangedParams,
};
use aclp::{CallbackError, Callbacks, Discovery, ResultSchema, Server, ServerOptions};
use bfm::aclp::{
    CONTEXT_RESULT_SCHEMA, DEFAULT_MAX_BYTES, DEFAULT_MAX_ITEMS, build_context_items,
    context_result_schema, prompt_text,
};
use bfm::{Client, Recall};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};

use crate::buffer::{Buffer, Turn};
use crate::config::GraphRouter;

mod http_hooks;
mod session;

use session::{Sessions, Workspace};

pub use bfm::aclp::{ContextItem, ContextReply};
pub use http_hooks::MAX_HOOK_BODY_BYTES;

pub const CONTEXT_SCHEMA: &str = CONTEXT_RESULT_SCHEMA;

pub const MAX_ITEMS: usize = DEFAULT_MAX_ITEMS;
pub const MAX_BYTES: usize = DEFAULT_MAX_BYTES;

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

const SUMMARY_KEYS: [&str; 6] = [
    "file_path",
    "filePath",
    "path",
    "command",
    "description",
    "pattern",
];

pub fn context_schema() -> Result<ResultSchema<ContextReply>, String> {
    context_result_schema().map_err(|e| e.to_string())
}

#[must_use]
pub fn is_mutating(name: &str) -> bool {
    MUTATING.contains(&name)
}

fn text_of(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[must_use]
pub fn prompt(params: &InputSubmittedParams) -> String {
    prompt_text(params)
}

#[must_use]
pub fn skipped(prompt: &str) -> bool {
    let p = prompt.trim();
    p.starts_with("<task-notification") || session::low_info(p)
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

#[must_use]
pub fn tool_text(params: &ToolFinishedParams) -> Option<String> {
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
    Some(summary(name, params.call.arguments.as_ref(), status))
}

#[must_use]
pub fn reply_text(params: &ModelFinishedParams) -> Option<String> {
    let ModelCompletion::Succeeded { output: Some(out) } = &params.outcome else {
        return None;
    };
    if out.calls.as_ref().is_some_and(|c| !c.is_empty()) {
        return None;
    }
    let text = text_of(&out.content);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[must_use]
pub fn build_items(
    memories: Vec<ContextItem>,
    max_items: usize,
    max_bytes: usize,
) -> Vec<ContextItem> {
    let filtered = memories
        .into_iter()
        .filter(|m| m.id.as_deref().is_some_and(|id| !id.is_empty()))
        .collect();
    build_context_items(filtered, max_items, max_bytes)
}

struct Hooks {
    client: Client,
    routes: GraphRouter,
    buf: Arc<Buffer>,
    sessions: Sessions,
    wake: Arc<Notify>,
}

impl Hooks {
    fn capture(&self, session: &str, role: &str, content: String) {
        let turn = Turn {
            id: format!("turn-{}", uuid::Uuid::new_v4().simple()),
            role: role.to_owned(),
            content,
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            workspace: self.sessions.workspace(session),
            workspace_path: self.sessions.workspace_path(session),
        };
        if let Err(e) = self.buf.push(session, turn) {
            eprintln!("bfm-worker: aclp: {e}");
        }
    }

    async fn recall(&self, session: &str, query: &str) -> Result<Vec<ContextItem>, String> {
        let workspace_name = self.sessions.workspace(session);
        let workspace_path = self.sessions.workspace_path(session);
        let graph = self
            .routes
            .graph_for_session(workspace_path.as_deref(), workspace_name.as_deref());
        let mut req = Recall::new(query)
            .limit(MAX_ITEMS as u32)
            .session_key(session)
            .with_memories(true)
            .abstain(true);
        if let Some(w) = workspace_name {
            req = req.workspace(w);
        }
        let res = self
            .client
            .graphs()
            .recall(graph, &req)
            .await
            .map_err(|e| format!("recall: {e}"))?;
        let items = res
            .memories
            .unwrap_or_default()
            .into_iter()
            .map(|m| ContextItem::with_id(m.id, m.content))
            .collect();
        Ok(build_items(items, MAX_ITEMS, MAX_BYTES))
    }

    fn on_session_started(&self, params: &SessionStartedParams, workspace: Option<Workspace>) {
        if let Some(w) = workspace {
            self.sessions.set_workspace(&params.session_id, Some(w));
        }
    }

    async fn on_input_submitted(
        &self,
        params: &InputSubmittedParams,
        workspace: Option<Workspace>,
    ) -> Result<ContextReply, String> {
        let prompt = prompt(params);
        let id = params.session_id.as_str();
        let resolved_ws = params
            .structured_content
            .as_ref()
            .and_then(Workspace::from_structured)
            .or(workspace);
        if let Some(w) = resolved_ws {
            self.sessions.set_workspace(id, Some(w));
        }
        if !prompt.is_empty() {
            self.capture(id, "user", prompt.clone());
        }
        if skipped(&prompt) {
            return Ok(ContextReply::default());
        }
        let query = self.sessions.query(id, &prompt, None);
        let context = self.recall(id, &query).await?;
        Ok(ContextReply { context })
    }

    fn on_tool_finished(&self, params: &ToolFinishedParams, workspace: Option<Workspace>) {
        if let Some(w) = workspace {
            self.sessions.set_workspace(&params.session_id, Some(w));
        }
        if let Some(t) = tool_text(params) {
            self.capture(&params.session_id, "assistant", t);
        }
    }

    fn on_model_finished(&self, params: &ModelFinishedParams, workspace: Option<Workspace>) {
        if let Some(w) = workspace {
            self.sessions.set_workspace(&params.session_id, Some(w));
        }
        if let Some(t) = reply_text(params) {
            self.capture(&params.session_id, "assistant", t);
        }
    }

    fn on_workspace_changed(&self, params: &WorkspaceChangedParams) {
        if let Some(id) = &params.session_id {
            let w = match params.change {
                WorkspaceChange::Closed => None,
                WorkspaceChange::Opened | WorkspaceChange::Updated => {
                    Workspace::from_ref(&params.workspace.uri, params.workspace.name.as_deref())
                }
            };
            self.sessions.set_workspace(id, w);
        }
    }

    fn on_compaction_requested(
        &self,
        params: &ContextCompactionRequestedParams,
        workspace: Option<Workspace>,
    ) {
        if let Some(w) = workspace {
            self.sessions.set_workspace(&params.session_id, Some(w));
        }
        self.buf.flush_now(&params.session_id);
        self.wake.notify_one();
    }

    fn on_session_ended(&self, params: &SessionEndedParams) {
        self.sessions.end(&params.session_id);
        self.buf.end(&params.session_id);
        self.wake.notify_one();
    }

    fn capture_assistant(&self, session: &str, text: String, workspace: Option<Workspace>) {
        if let Some(w) = workspace {
            self.sessions.set_workspace(session, Some(w));
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            self.capture(session, "assistant", trimmed.to_owned());
        }
    }
}

fn callbacks(hooks: &Arc<Hooks>, schema: &ResultSchema<ContextReply>) -> Callbacks {
    let (start, input, tool, reply, moved, compact, end) = (
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
    );
    Callbacks::new()
        .request(schema, move |params: InputSubmittedParams| {
            let hooks = Arc::clone(&input);
            async move { hooks.on_input_submitted(&params, None).await }
        })
        .notification(move |params: ToolFinishedParams| {
            tool.on_tool_finished(&params, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: ModelFinishedParams| {
            reply.on_model_finished(&params, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: SessionStartedParams| {
            start.on_session_started(&params, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: WorkspaceChangedParams| {
            moved.on_workspace_changed(&params);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: ContextCompactionRequestedParams| {
            compact.on_compaction_requested(&params, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: SessionEndedParams| {
            end.on_session_ended(&params);
            async { Ok::<_, Infallible>(()) }
        })
}

pub async fn serve(
    listener: TcpListener,
    client: Client,
    routes: GraphRouter,
    buf: Arc<Buffer>,
    wake: Arc<Notify>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    let public_addr = listener.local_addr().ok();
    let internal_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("bind internal aclp listener: {e}"))?;
    let internal_addr = internal_listener
        .local_addr()
        .map_err(|e| format!("internal aclp listener addr: {e}"))?;

    let mut opts = ServerOptions::new().on_error(|err: &CallbackError| {
        eprintln!("bfm-worker: aclp: {err}");
    });
    if let Some(addr) = public_addr {
        opts = opts.discovery(Discovery::new(format!("http://{addr}/aclp")).name("bfm"));
    }
    let schema = context_schema()?;
    let hooks = Arc::new(Hooks {
        client,
        routes,
        buf,
        sessions: Sessions::default(),
        wake,
    });
    let server = Server::new(callbacks(&hooks, &schema), opts).map_err(|e| format!("aclp: {e}"))?;
    let (internal_stop, internal_rx) = oneshot::channel::<()>();
    let internal_task = tokio::spawn(async move {
        server
            .serve(internal_listener, async {
                let _ = internal_rx.await;
            })
            .await;
    });

    http_hooks::serve_front(listener, internal_addr, hooks, shutdown).await;

    let _ = internal_stop.send(());
    let _ = internal_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use aclp::events::{ObservedToolCall, Payload};
    use serde_json::json;

    use super::*;

    fn tool(name: &str, outcome: ToolCompletion) -> ToolFinishedParams {
        ToolFinishedParams {
            session_id: "s".to_owned(),
            run_id: None,
            agent_id: None,
            call: ObservedToolCall {
                id: None,
                name: name.to_owned(),
                arguments: Some(json!({"file_path": "src/a.rs", "output": "private result"})),
            },
            outcome,
        }
    }

    fn item(id: &str, content: &str) -> ContextItem {
        ContextItem::with_id(id, content)
    }

    #[test]
    fn mutation_summary_keeps_paths_without_tool_output() {
        let args = json!({"path": ["src/a.rs", "src/b.rs"], "output": "private result"});
        assert_eq!(
            summary("edit", Some(&args), None),
            "tool: edit\npath: src/a.rs\npath: src/b.rs"
        );
    }

    #[test]
    fn only_mutating_tools_that_ran_are_captured() {
        assert_eq!(
            tool_text(&tool("Write", ToolCompletion::Succeeded { output: None })).as_deref(),
            Some("tool: Write\nfile_path: src/a.rs\nstatus: success")
        );
        let failed = ToolCompletion::Failed {
            error: None,
            output: Some(Payload {
                content: Vec::new(),
                structured_content: None,
            }),
        };
        assert!(tool_text(&tool("Bash", failed)).is_some_and(|t| t.ends_with("status: failure")));
        assert!(tool_text(&tool("Read", ToolCompletion::Succeeded { output: None })).is_none());
        assert!(tool_text(&tool("Write", ToolCompletion::Denied { reason: None })).is_none());
    }

    #[test]
    fn items_respect_the_count_and_byte_budgets() {
        let many: Vec<_> = (0..20).map(|i| item(&format!("m{i}"), "x")).collect();
        assert_eq!(build_items(many, MAX_ITEMS, MAX_BYTES).len(), MAX_ITEMS);
        let big = vec![item("a", &"x".repeat(5000)), item("b", &"y".repeat(5000))];
        assert_eq!(build_items(big, MAX_ITEMS, MAX_BYTES).len(), 1);
        assert!(build_items(vec![item("", "x")], MAX_ITEMS, MAX_BYTES).is_empty());
    }

    #[test]
    fn the_context_schema_compiles_and_skipped_prompts_are_recognised() {
        assert!(context_schema().is_ok());
        assert!(skipped("  "));
        assert!(skipped("<task-notification>done</task-notification>"));
        assert!(skipped("Yeah okay, amazing thanks..."));
        assert!(!skipped("where does it deploy?"));
    }
}
