use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;

use aclp::events::{
    ContentBlock, InputSubmittedParams, ModelCompletion, ModelFinishedParams, SessionEndedParams,
    SessionStartedParams, ToolCompletion, ToolFinishedParams, WorkspaceChange,
    WorkspaceChangedParams,
};
use aclp::{CallbackError, Callbacks, Discovery, ResultSchema, Server, ServerOptions};
use bfm::Client;
use bfm::Recall;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::buffer::{Buffer, Turn};

mod session;

use session::{Sessions, Workspace};

pub const CONTEXT_SCHEMA: &str = r#"{"type":"object","properties":{"context":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string","minLength":1},"content":{"type":"string"}},"required":["id","content"],"additionalProperties":false}}},"required":["context"],"additionalProperties":false}"#;

pub const MAX_ITEMS: usize = 8;
pub const MAX_BYTES: usize = 8192;
const BUDGET_MS: u32 = 3000;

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextItem {
    pub id: String,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReply {
    pub context: Vec<ContextItem>,
}

pub fn context_schema() -> Result<ResultSchema<ContextReply>, String> {
    let schema = serde_json::from_str(CONTEXT_SCHEMA).map_err(|e| e.to_string())?;
    ResultSchema::new(schema).map_err(|e| e.to_string())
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
    text_of(&params.content)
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

struct Hooks {
    client: Client,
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
        };
        if let Err(e) = self.buf.push(session, turn) {
            eprintln!("bfm-worker: aclp: {e}");
        }
    }

    async fn recall(&self, session: &str, query: &str) -> Result<Vec<ContextItem>, String> {
        let mut req = Recall::new(query)
            .limit(MAX_ITEMS as u32)
            .session_key(session)
            .semantic_budget_ms(BUDGET_MS)
            .with_memories(true)
            .abstain(true);
        if let Some(w) = self.sessions.workspace(session) {
            req = req.workspace(w);
        }
        let res = self
            .client
            .recalls()
            .run(&req)
            .await
            .map_err(|e| format!("recall: {e}"))?;
        let items = res
            .memories
            .unwrap_or_default()
            .into_iter()
            .map(|m| ContextItem {
                id: m.id,
                content: m.content,
            })
            .collect();
        Ok(build_items(items, MAX_ITEMS, MAX_BYTES))
    }
}

fn callbacks(hooks: &Arc<Hooks>, schema: &ResultSchema<ContextReply>) -> Callbacks {
    let (input, tool, reply, moved, end) = (
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
        Arc::clone(hooks),
    );
    Callbacks::new()
        .request(schema, move |params: InputSubmittedParams| {
            let hooks = Arc::clone(&input);
            async move {
                let prompt = prompt(&params);
                let id = params.session_id.as_str();
                if let Some(w) = params
                    .structured_content
                    .as_ref()
                    .and_then(Workspace::from_structured)
                {
                    hooks.sessions.set_workspace(id, Some(w));
                }
                if !prompt.is_empty() {
                    hooks.capture(id, "user", prompt.clone());
                }
                if skipped(&prompt) {
                    return Ok(ContextReply::default());
                }
                let query = hooks.sessions.query(id, &prompt, None);
                let context = hooks.recall(id, &query).await?;
                Ok::<_, String>(ContextReply { context })
            }
        })
        .notification(move |params: ToolFinishedParams| {
            if let Some(t) = tool_text(&params) {
                tool.capture(&params.session_id, "assistant", t);
            }
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: ModelFinishedParams| {
            if let Some(t) = reply_text(&params) {
                reply.capture(&params.session_id, "assistant", t);
            }
            async { Ok::<_, Infallible>(()) }
        })
        .notification(|_: SessionStartedParams| async { Ok::<_, Infallible>(()) })
        .notification(move |params: WorkspaceChangedParams| {
            if let Some(id) = &params.session_id {
                let w = match params.change {
                    WorkspaceChange::Closed => None,
                    WorkspaceChange::Opened | WorkspaceChange::Updated => {
                        Workspace::from_ref(&params.workspace.uri, params.workspace.name.as_deref())
                    }
                };
                moved.sessions.set_workspace(id, w);
            }
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |params: SessionEndedParams| {
            end.sessions.end(&params.session_id);
            end.buf.end(&params.session_id);
            end.wake.notify_one();
            async { Ok::<_, Infallible>(()) }
        })
}

pub async fn serve(
    listener: TcpListener,
    client: Client,
    buf: Arc<Buffer>,
    wake: Arc<Notify>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), String> {
    let mut opts = ServerOptions::new().on_error(|err: &CallbackError| {
        eprintln!("bfm-worker: aclp: {err}");
    });
    if let Ok(addr) = listener.local_addr() {
        opts = opts.discovery(Discovery::new(format!("http://{addr}/aclp")).name("bfm"));
    }
    let schema = context_schema()?;
    let hooks = Arc::new(Hooks {
        client,
        buf,
        sessions: Sessions::default(),
        wake,
    });
    let server = Server::new(callbacks(&hooks, &schema), opts).map_err(|e| format!("aclp: {e}"))?;
    server.serve(listener, shutdown).await;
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
        ContextItem {
            id: id.to_owned(),
            content: content.to_owned(),
        }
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
