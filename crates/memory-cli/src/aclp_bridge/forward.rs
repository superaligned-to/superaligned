use std::sync::Arc;

use agent_context_lifecycle_protocol::protocol::{Event, EventType, ToolOutcome};
use memory_core::js_json::JsonValue;
use serde_json::Value;
use tokio::sync::mpsc;

use super::upstream::{Upstream, object, text};

pub const QUEUE: usize = 256;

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

#[derive(Debug, PartialEq)]
pub struct Job {
    session: String,
    role: &'static str,
    content: String,
    event: &'static str,
    flush: bool,
}

fn outcome(o: ToolOutcome) -> &'static str {
    match o {
        ToolOutcome::Success => "success",
        ToolOutcome::Failure => "failure",
        ToolOutcome::Cancelled => "cancelled",
    }
}

fn arg<'a>(args: Option<&'a Value>, keys: &[&str]) -> Option<&'a str> {
    let args = args?;
    keys.iter()
        .find_map(|k| args.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

fn summary(name: &str, args: Option<&Value>, status: Option<&str>) -> String {
    let mut lines = vec![format!("tool: {name}")];
    for k in SUMMARY_KEYS {
        if let Some(v) = arg(args, &[k]) {
            lines.push(format!("{k}: {v}"));
        } else if matches!(k, "path" | "file_path" | "filePath")
            && let Some(paths) = args.and_then(|a| a.get(k)).and_then(Value::as_array)
        {
            for path in paths
                .iter()
                .take(32)
                .filter_map(Value::as_str)
                .filter(|p| !p.is_empty())
            {
                lines.push(format!("{k}: {path}"));
            }
        }
    }
    if let Some(s) = status {
        lines.push(format!("status: {s}"));
    }
    lines.join("\n")
}

pub fn jobs(ev: &Event) -> Vec<Job> {
    let session = ev.session_id.as_str().to_owned();
    let input = &ev.data.input;
    match ev.event_type {
        EventType::MessageReceived => match input.message_text.as_deref() {
            Some(t) if !t.is_empty() => vec![Job {
                session,
                role: "user",
                content: t.to_owned(),
                event: "message.received",
                flush: false,
            }],
            _ => Vec::new(),
        },
        EventType::ToolCompleted => {
            let Some(name) = input.tool_name.as_deref().filter(|n| !n.is_empty()) else {
                return Vec::new();
            };
            if !MUTATING.contains(&name) {
                return Vec::new();
            }
            vec![Job {
                session,
                role: "assistant",
                content: summary(
                    name,
                    input.tool_arguments.as_ref(),
                    ev.data.outcome.map(outcome),
                ),
                event: "tool.completed",
                flush: false,
            }]
        }
        EventType::SessionEnded => vec![Job {
            session,
            role: "assistant",
            content: String::new(),
            event: "session.ended",
            flush: true,
        }],
        _ => Vec::new(),
    }
}

async fn observe(up: &Upstream, job: Job) {
    let Job {
        session,
        role,
        content,
        event,
        flush,
    } = job;
    let mut args = vec![
        ("sessionKey", text(&session)),
        ("role", text(role)),
        ("content", JsonValue::String(content)),
        ("harnessEvent", text(event)),
    ];
    if !up.settings.namespace.is_empty() {
        args.push(("namespace", text(&up.settings.namespace)));
    }
    if flush {
        args.push(("flush", JsonValue::Bool(true)));
    }
    if let Err(f) = up
        .call_tool("turn_observe", object(args), None, up.timeout())
        .await
    {
        up.log(format!("aclp: turn_observe: {}", f.message));
    }
}

pub async fn forward(up: Arc<Upstream>, mut rx: mpsc::Receiver<Job>) {
    while let Some(job) = rx.recv().await {
        observe(&up, job).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mutation_summary_keeps_safe_multiple_paths_without_tool_output() {
        let args = json!({"path": ["src/a.rs", "src/b.rs"], "output": "private result"});
        assert_eq!(
            summary("edit", Some(&args), None),
            "tool: edit\npath: src/a.rs\npath: src/b.rs"
        );
    }
}
