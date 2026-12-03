use serde_json::{Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, MapOptions, hook_line, joined, non_empty_str, to_messages,
};
use crate::edits::MANAGED;
use crate::paths::HookEnv;
use crate::types::{
    Edit, FileEdit, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions, Scope, Support,
};

const MOLTIS_EVENTS: &[&str] = &[
    "SessionStart",
    "BeforeLLMCall",
    "BeforeToolCall",
    "AfterToolCall",
    "BeforeCompaction",
    "AfterAgentEnd",
];

pub struct MoltisAdapter;

pub static MOLTIS: MoltisAdapter = MoltisAdapter;

fn text_of(content: Option<&Value>) -> Option<String> {
    if let Some(direct) = non_empty_str(content) {
        return Some(direct);
    }
    let items = content?.as_array()?;
    let parts: Vec<&str> = items
        .iter()
        .filter_map(Value::as_object)
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect();
    let combined = parts.join("\n");
    (!combined.is_empty()).then_some(combined)
}

fn last_user_prompt(messages: &[Value]) -> Option<String> {
    for item in messages.iter().rev() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("role").and_then(Value::as_str) == Some("user")
            && let Some(prompt) = text_of(obj.get("content"))
        {
            return Some(prompt);
        }
    }
    None
}

fn resolve_event<'a>(event: &'a str, payload: Option<&'a Value>) -> &'a str {
    if event == "dispatch"
        && let Some(resolved) = payload
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("event"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    {
        return resolved;
    }
    event
}

fn normalize(payload: &Value) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    let prompt = non_empty_str(obj.get("prompt"))
        .or_else(|| non_empty_str(obj.get("content")))
        .or_else(|| non_empty_str(obj.get("message")))
        .or_else(|| {
            obj.get("messages")
                .and_then(Value::as_array)
                .and_then(|msgs| last_user_prompt(msgs))
        });
    HookInput {
        session_id: non_empty_str(obj.get("session_key"))
            .or_else(|| non_empty_str(obj.get("session_id")))
            .or_else(|| non_empty_str(obj.get("sessionKey")))
            .or_else(|| non_empty_str(obj.get("sessionId"))),
        prompt,
        tool: non_empty_str(obj.get("tool_name")).or_else(|| non_empty_str(obj.get("toolName"))),
        call_id: non_empty_str(obj.get("tool_call_id"))
            .or_else(|| non_empty_str(obj.get("tool_use_id")))
            .or_else(|| non_empty_str(obj.get("call_id"))),
        input: obj
            .get("arguments")
            .or_else(|| obj.get("tool_input"))
            .or_else(|| obj.get("args"))
            .filter(|v| !v.is_null())
            .cloned(),
        output: obj
            .get("result")
            .or_else(|| obj.get("output"))
            .or_else(|| obj.get("tool_response"))
            .filter(|v| !v.is_null())
            .cloned(),
        error: non_empty_str(obj.get("error")),
        reason: non_empty_str(obj.get("reason"))
            .or_else(|| non_empty_str(obj.get("trigger")))
            .or_else(|| non_empty_str(obj.get("source"))),
        agent_id: None,
        agent_type: None,
        transcript: None,
        agent_transcript: None,
    }
}

impl Adapter for MoltisAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Moltis
    }

    fn name(&self) -> &'static str {
        "Moltis"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        MOLTIS_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".moltis").exists() || env.xdg_config_dir().join("moltis").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let base = match opts.scope {
            Scope::Project => &env.cwd,
            Scope::User => &env.home,
        };
        let path = base
            .join(".moltis")
            .join("hooks")
            .join("aclp")
            .join("HOOK.md");
        let events = MOLTIS_EVENTS
            .iter()
            .map(|e| serde_json::to_string(e).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(", ");
        let cmd = hook_line(&opts.runtime, HarnessId::Moltis, "dispatch", env.platform);
        let cmd_toml = serde_json::to_string(&cmd).unwrap_or_else(|_| "\"\"".to_owned());
        let content = [
            "+++".to_owned(),
            "name = \"aclp\"".to_owned(),
            format!(
                "description = \"Reports Moltis lifecycle events to ACLP servers and adds recalled context before model calls. {MANAGED}.\""
            ),
            format!("events = [{events}]"),
            format!("command = {cmd_toml}"),
            "timeout = 15".to_owned(),
            "+++".to_owned(),
            String::new(),
            "# ACLP".to_owned(),
            String::new(),
            "Reports Moltis lifecycle events to configured ACLP servers and injects context before LLM calls.".to_owned(),
            String::new(),
            format!("{MANAGED}. Reinstall with `superaligned connect moltis`."),
            String::new(),
        ]
        .join("\n");
        Plan {
            harness: HarnessId::Moltis,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content,
                executable: false,
            })],
            notes: vec![
                "Moltis discovers HOOK.md packages from ~/.moltis/hooks/aclp/HOOK.md (user) or .moltis/hooks/aclp/HOOK.md (project); restart Moltis after installing.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, _env: Option<&HookEnv>) -> Vec<HookMessage> {
        let resolved = resolve_event(event, Some(payload));
        let failed = resolved == "AfterToolCall"
            && payload.as_object().is_some_and(|obj| {
                obj.get("success").and_then(Value::as_bool) == Some(false)
                    || non_empty_str(obj.get("error")).is_some()
            });
        let canonical = if failed {
            Canonical::PostToolUseFailure
        } else {
            match resolved {
                "SessionStart" => Canonical::SessionStart,
                "BeforeLLMCall" => Canonical::UserPromptSubmit,
                "BeforeToolCall" => Canonical::PreToolUse,
                "AfterToolCall" => Canonical::PostToolUse,
                "BeforeCompaction" => Canonical::PreCompact,
                "AfterAgentEnd" => Canonical::Stop,
                _ => return Vec::new(),
            }
        };
        to_messages(
            canonical,
            normalize(payload),
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, payload: Option<&Value>) -> HookOutput {
        let resolved = resolve_event(event, payload);
        if resolved == "BeforeToolCall" {
            if let Some(reason) = &outcome.blocked {
                return HookOutput::stderr(format!("ACLP blocked this tool: {reason}\n"), 1);
            }
            return HookOutput::ok();
        }
        if resolved != "BeforeLLMCall" {
            return HookOutput::ok();
        }
        if let Some(reason) = &outcome.blocked {
            return HookOutput::stderr(format!("ACLP blocked this prompt: {reason}\n"), 1);
        }
        if outcome.context.is_empty() {
            return HookOutput::ok();
        }
        let injected = joined(outcome);
        let data = match payload
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("messages"))
            .and_then(Value::as_array)
        {
            Some(existing) => {
                let mut messages = Vec::with_capacity(existing.len() + 1);
                messages.push(json!({ "role": "system", "content": injected }));
                messages.extend(existing.iter().cloned());
                json!({ "messages": messages })
            }
            None => json!({ "content": injected }),
        };
        let body = json!({ "action": "modify", "data": data });
        HookOutput::stdout(format!("{body}\n"))
    }
}
