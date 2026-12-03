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

use session::{SessionScope, Sessions, Workspace};

pub use bfm::aclp::{ContextItem, ContextReply};
pub use http_hooks::MAX_HOOK_BODY_BYTES;
pub use session::SessionScope as HookSessionScope;

pub const CONTEXT_SCHEMA: &str = CONTEXT_RESULT_SCHEMA;

pub const MAX_ITEMS: usize = DEFAULT_MAX_ITEMS;
pub const MAX_BYTES: usize = DEFAULT_MAX_BYTES;

const MUTATING: &[&str] = &[
    "write",
    "edit",
    "multiedit",
    "bash",
    "apply_patch",
    "exec_command",
    "patch",
    "shell",
    "exec",
    "process",
    "message",
    "browser",
    "memory_write",
    "memory_set",
    "canvas",
    "cron",
    "nodes",
    "gateway",
    "sessions_send",
    "sessions_spawn",
    "run_shell_command",
    "write_file",
    "replace",
    "run_command",
    "write_code",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
    "send_command_input",
    "execute_command",
    "replace_in_file",
    "run_commands",
    "apply_diff",
    "insert_content",
    "search_and_replace",
    "fs_write",
    "execute_bash",
    "str_replace",
    "str_replace_editor",
    "file_editor",
    "terminal",
    "execute_ipython_cell",
    "execute_code",
    "create_new_file",
    "edit_existing_file",
    "single_find_and_replace",
    "multi_edit",
    "run_terminal_command",
    "run_terminal_cmd",
    "str-replace-editor",
    "save-file",
    "remove-files",
    "launch-process",
    "write-process",
    "notebookedit",
    "strreplace",
    "delete",
    "delete_file",
    "edit_file",
    "create_file",
    "create",
    "execute",
    "applypatch",
    "shell_command",
    "local_shell",
    "write_stdin",
    "replace_string_in_file",
    "insert_edit_into_file",
    "run_in_terminal",
    "powershell",
    "developer__text_editor",
    "developer__shell",
    "text_editor",
];

const SUMMARY_KEYS: &[&str] = &[
    "file_path",
    "filePath",
    "path",
    "command",
    "description",
    "pattern",
    "action",
    "url",
    "channel",
    "cmd",
    "command_line",
    "CommandLine",
    "TargetFile",
    "filepath",
    "file_paths",
];

#[derive(Clone, Debug)]
pub struct ServeMeta {
    pub provider: String,
    pub model: Option<String>,
    pub default_graph: String,
    pub aclp_token: Option<String>,
    pub allow_dm_in_groups: bool,
    pub capture_tools: Vec<String>,
}

pub fn context_schema() -> Result<ResultSchema<ContextReply>, String> {
    context_result_schema().map_err(|e| e.to_string())
}

#[must_use]
pub fn is_mutating(name: &str) -> bool {
    let trimmed = name.trim();
    MUTATING.iter().any(|m| m.eq_ignore_ascii_case(trimmed))
}

#[must_use]
pub fn is_captured_tool(name: &str, extra: &[String]) -> bool {
    let trimmed = name.trim();
    is_mutating(trimmed) || extra.iter().any(|t| t.eq_ignore_ascii_case(trimmed))
}

#[must_use]
pub(super) fn is_capture_only_value(v: &Value) -> bool {
    v.get("captureOnly")
        .or_else(|| v.get("capture_only"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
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
    for &k in SUMMARY_KEYS {
        if let Some(v) = arg(args, k) {
            lines.push(format!("{k}: {v}"));
        } else if matches!(k, "path" | "file_path" | "filePath" | "file_paths")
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
    tool_text_with(params, &[])
}

#[must_use]
pub fn tool_text_with(params: &ToolFinishedParams, extra_tools: &[String]) -> Option<String> {
    let name = params.call.name.as_str();
    if !is_captured_tool(name, extra_tools) {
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

#[must_use]
pub fn format_recalled_memory(mem: &bfm::RecalledMemory) -> String {
    let category = mem
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let entity_ref = mem
        .entity_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rel_lines: Vec<String> = mem
        .relations
        .iter()
        .filter_map(|rel| {
            let edge = rel.edge.trim();
            let target = rel
                .target_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| rel.target.trim());
            (!edge.is_empty() && !target.is_empty()).then(|| format!("  -> {edge} {target}"))
        })
        .take(2)
        .collect();

    if category.is_none() && entity_ref.is_none() && rel_lines.is_empty() {
        return mem.content.clone();
    }

    let mut out = if category.is_some() || entity_ref.is_some() {
        let mut meta = Vec::new();
        if let Some(cat) = category {
            meta.push(cat.to_owned());
        }
        let id = mem.id.trim();
        if !id.is_empty() {
            meta.push(format!("id:{id}"));
        }
        if let Some(entity) = entity_ref {
            meta.push(format!("about {entity}"));
        }
        format!("[{}] {}", meta.join(" | "), mem.content)
    } else {
        mem.content.clone()
    };

    for line in rel_lines {
        out.push('\n');
        out.push_str(&line);
    }
    out
}

struct Hooks {
    client: Client,
    routes: GraphRouter,
    buf: Arc<Buffer>,
    sessions: Sessions,
    wake: Arc<Notify>,
    meta: ServeMeta,
}

fn scope_with_agent(scope: Option<SessionScope>, agent_id: Option<&str>) -> Option<SessionScope> {
    let trimmed = agent_id.map(str::trim).filter(|s| !s.is_empty());
    match (scope, trimmed) {
        (Some(mut sc), Some(id)) => {
            if sc.agent_id.is_none() {
                sc.agent_id = Some(id.to_owned());
            }
            Some(sc)
        }
        (Some(sc), None) => Some(sc),
        (None, Some(id)) => Some(SessionScope {
            agent_id: Some(id.to_owned()),
            ..SessionScope::default()
        }),
        (None, None) => None,
    }
}

impl Hooks {
    fn capture(&self, session: &str, role: &str, content: String) {
        if !self.sessions.record_turn(session, role, &content) {
            return;
        }
        let turn = Turn {
            id: format!("turn-{}", uuid::Uuid::new_v4().simple()),
            role: role.to_owned(),
            content,
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            workspace: self.sessions.effective_workspace(session),
            workspace_path: self.sessions.workspace_path(session),
            agent_id: self.sessions.agent_id(session),
            is_group: self.sessions.is_group(session),
        };
        if let Err(e) = self.buf.push(session, turn) {
            eprintln!("bfm-worker: aclp: {e}");
        }
    }

    async fn filter_group_memories(
        &self,
        graph: &str,
        group_ws: &str,
        memories: Vec<bfm::RecalledMemory>,
    ) -> Vec<bfm::RecalledMemory> {
        if memories.is_empty() {
            return memories;
        }
        let mut allowed = vec![false; memories.len()];
        let mut set = tokio::task::JoinSet::new();
        for (idx, mem) in memories.iter().enumerate() {
            if let Some(ws) = mem.workspace.as_deref() {
                if let Some(slot) = allowed.get_mut(idx) {
                    *slot = ws == group_ws;
                }
                continue;
            }
            let client = self.client.clone();
            let graph = graph.to_owned();
            let id = mem.id.clone();
            let expected = group_ws.to_owned();
            set.spawn(async move {
                let ok = match client
                    .graphs()
                    .get_node(&graph, &id, &bfm::GraphView::new())
                    .await
                {
                    Ok(node) => node
                        .properties
                        .get("workspace")
                        .and_then(Value::as_str)
                        .is_some_and(|w| w == expected),
                    Err(_) => false,
                };
                (idx, ok)
            });
        }
        while let Some(res) = set.join_next().await {
            if let Ok((idx, ok)) = res
                && let Some(slot) = allowed.get_mut(idx)
            {
                *slot = ok;
            }
        }
        memories
            .into_iter()
            .enumerate()
            .filter_map(|(idx, mem)| allowed.get(idx).copied().unwrap_or(false).then_some(mem))
            .collect()
    }

    async fn recall(&self, session: &str, query: &str) -> Result<Vec<ContextItem>, String> {
        let agent_id = self.sessions.agent_id(session);
        let workspace_name = self.sessions.effective_workspace(session);
        let workspace_path = self.sessions.workspace_path(session);
        let is_group = self.sessions.is_group(session);
        let graph = self.routes.graph_for_scoped(
            agent_id.as_deref(),
            workspace_path.as_deref(),
            workspace_name.as_deref(),
        );
        let mut req = Recall::new(query)
            .limit(MAX_ITEMS as u32)
            .session_key(session)
            .include_source(false)
            .with_memories(true)
            .abstain(true);
        let isolated_group_ws = if is_group && !self.meta.allow_dm_in_groups {
            let group_ws =
                workspace_name.unwrap_or_else(|| format!("openclaw:group:default:{session}"));
            req = req.workspace(group_ws.clone());
            Some(group_ws)
        } else {
            if let Some(w) = workspace_name {
                req = req.workspace(w);
            }
            None
        };
        let res = self
            .client
            .graphs()
            .recall(graph, &req)
            .await
            .map_err(|e| format!("recall: {e}"))?;
        let mut memories = res.memories.unwrap_or_default();
        if let Some(group_ws) = isolated_group_ws.as_deref() {
            memories = self.filter_group_memories(graph, group_ws, memories).await;
        }
        let items = memories
            .into_iter()
            .map(|m| {
                let content = format_recalled_memory(&m);
                ContextItem::with_id(m.id, content)
            })
            .collect();
        Ok(build_items(items, MAX_ITEMS, MAX_BYTES))
    }

    fn on_session_started(
        &self,
        params: &SessionStartedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.sessions.merge_scope(
            &params.session_id,
            scope_with_agent(scope, params.agent_id.as_deref()),
        );
        if let Some(w) = workspace {
            self.sessions.set_workspace(&params.session_id, Some(w));
        }
    }

    async fn on_input_submitted(
        &self,
        params: &InputSubmittedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
        capture_only: bool,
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
        let structured_scope = params
            .structured_content
            .as_ref()
            .and_then(|v| SessionScope::from_value(v, Some(id)));
        let merged_scope = match (scope, structured_scope) {
            (Some(mut a), Some(b)) => {
                a.merge(b);
                Some(a)
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        self.sessions.merge_scope(
            id,
            scope_with_agent(merged_scope, params.agent_id.as_deref()),
        );
        if !prompt.is_empty() {
            self.capture(id, "user", prompt.clone());
        }
        let skip_recall = capture_only
            || params
                .structured_content
                .as_ref()
                .is_some_and(is_capture_only_value);
        if skip_recall || skipped(&prompt) {
            return Ok(ContextReply::default());
        }
        let query = self.sessions.query(id, &prompt, None);
        let context = self.recall(id, &query).await?;
        Ok(ContextReply { context })
    }

    fn on_tool_finished(
        &self,
        params: &ToolFinishedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.sessions.merge_scope(
            &params.session_id,
            scope_with_agent(scope, params.agent_id.as_deref()),
        );
        if let Some(w) = workspace {
            self.sessions.set_workspace(&params.session_id, Some(w));
        }
        if let Some(t) = tool_text_with(params, &self.meta.capture_tools) {
            self.capture(&params.session_id, "assistant", t);
        }
    }

    fn on_model_finished(
        &self,
        params: &ModelFinishedParams,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.sessions.merge_scope(
            &params.session_id,
            scope_with_agent(scope, params.agent_id.as_deref()),
        );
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
        scope: Option<SessionScope>,
    ) {
        self.sessions.merge_scope(
            &params.session_id,
            scope_with_agent(scope, params.agent_id.as_deref()),
        );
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

    fn capture_assistant(
        &self,
        session: &str,
        text: String,
        workspace: Option<Workspace>,
        scope: Option<SessionScope>,
    ) {
        self.sessions.merge_scope(session, scope);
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
            async move { hooks.on_input_submitted(&params, None, None, false).await }
        })
        .notification(move |params: ToolFinishedParams| {
            tool.on_tool_finished(&params, None, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: ModelFinishedParams| {
            reply.on_model_finished(&params, None, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: SessionStartedParams| {
            start.on_session_started(&params, None, None);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: WorkspaceChangedParams| {
            moved.on_workspace_changed(&params);
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: ContextCompactionRequestedParams| {
            compact.on_compaction_requested(&params, None, None);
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
    meta: ServeMeta,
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
        meta,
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
        let extra_args = json!({
            "cmd": "cargo test",
            "command_line": "npm run build",
            "CommandLine": "make",
            "TargetFile": "src/target.rs",
            "filepath": "src/fp.rs",
            "file_paths": ["a.rs", "b.rs"]
        });
        assert_eq!(
            summary("run_command", Some(&extra_args), Some("success")),
            "tool: run_command\ncmd: cargo test\ncommand_line: npm run build\nCommandLine: make\nTargetFile: src/target.rs\nfilepath: src/fp.rs\nfile_paths: a.rs\nfile_paths: b.rs\nstatus: success"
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
    fn openclaw_and_custom_tools_are_captured_case_insensitively() {
        for name in [
            "Write",
            "write",
            "EDIT",
            "MultiEdit",
            "Bash",
            "apply_patch",
            "exec_command",
            "patch",
            "shell",
            "exec",
            "process",
            "message",
            "browser",
            "memory_write",
            "memory_set",
            "canvas",
            "cron",
            "nodes",
            "gateway",
            "sessions_send",
            "sessions_spawn",
            "run_shell_command",
            "write_file",
            "replace",
            "run_command",
            "write_code",
            "write_to_file",
            "replace_file_content",
            "multi_replace_file_content",
            "send_command_input",
            "execute_command",
            "replace_in_file",
            "run_commands",
            "apply_diff",
            "insert_content",
            "search_and_replace",
            "fs_write",
            "execute_bash",
            "str_replace",
            "str_replace_editor",
            "file_editor",
            "terminal",
            "execute_ipython_cell",
            "execute_code",
            "create_new_file",
            "edit_existing_file",
            "single_find_and_replace",
            "multi_edit",
            "run_terminal_command",
            "run_terminal_cmd",
            "str-replace-editor",
            "save-file",
            "remove-files",
            "launch-process",
            "write-process",
            "NotebookEdit",
            "StrReplace",
            "delete",
            "delete_file",
            "edit_file",
            "create_file",
            "create",
            "Execute",
            "applypatch",
            "shell_command",
            "local_shell",
            "write_stdin",
            "replace_string_in_file",
            "insert_edit_into_file",
            "run_in_terminal",
            "powershell",
            "developer__text_editor",
            "developer__shell",
            "text_editor",
        ] {
            assert!(is_mutating(name), "expected {name} to be mutating");
            assert!(
                tool_text(&tool(name, ToolCompletion::Succeeded { output: None })).is_some(),
                "expected {name} to be captured"
            );
        }
        assert!(!is_mutating("memory_search"));
        assert!(!is_mutating("read"));
        let extra = vec!["custom_deploy".to_owned()];
        assert!(is_captured_tool("CUSTOM_DEPLOY", &extra));
        assert!(
            tool_text_with(
                &tool("custom_deploy", ToolCompletion::Succeeded { output: None }),
                &extra
            )
            .is_some()
        );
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

    #[test]
    fn format_recalled_memory_preserves_plain_content_and_renders_enriched_metadata() {
        let plain: bfm::RecalledMemory =
            serde_json::from_value(json!({"id": "m0", "content": "Orbit deploys via Coolify"}))
                .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(format_recalled_memory(&plain), "Orbit deploys via Coolify");

        let blank_meta: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m0",
            "content": "Orbit deploys via Coolify",
            "category": "   ",
            "entityRef": ""
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&blank_meta),
            "Orbit deploys via Coolify"
        );

        let enriched: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m1",
            "content": "Orbit deploys via Coolify",
            "category": "decision",
            "entityRef": "repository:orbit",
            "workspace": "orbit",
            "relations": [
                {"edge": "depends_on", "target": "n1", "targetLabel": "PostgreSQL 18"},
                {"edge": "supersedes", "target": "m0", "targetLabel": "   "},
                {"edge": "related", "target": "n3", "targetLabel": "truncated"}
            ]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&enriched),
            "[decision | id:m1 | about repository:orbit] Orbit deploys via Coolify\n  -> depends_on PostgreSQL 18\n  -> supersedes m0"
        );

        let category_only: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m2",
            "content": "Prefer strict lints",
            "category": "preference"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&category_only),
            "[preference | id:m2] Prefer strict lints"
        );

        let entity_only: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m3",
            "content": "Runs on port 8787",
            "entityRef": "service:api"
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&entity_only),
            "[id:m3 | about service:api] Runs on port 8787"
        );

        let relations_only: bfm::RecalledMemory = serde_json::from_value(json!({
            "id": "m4",
            "content": "Retries failed webhooks",
            "relations": [
                {"edge": "about", "target": "service:billing"}
            ]
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            format_recalled_memory(&relations_only),
            "Retries failed webhooks\n  -> about service:billing"
        );
    }
}
