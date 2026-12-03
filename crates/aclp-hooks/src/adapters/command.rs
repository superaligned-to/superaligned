use std::collections::BTreeMap;
use std::path::Path;

use aclp::events::{
    AgentFinishedParams, AgentRef, AgentStartedParams, ContentBlock,
    ContextCompactionRequestedParams, Failure, InputSubmittedParams, ObservedToolCall, Payload,
    ProposedToolCall, RunCompletion, RunFinishedParams, SessionEndedParams, SessionStartedParams,
    ToolCompletion, ToolFinishedParams, ToolRequestedParams,
};
use serde_json::{Map, Value, json};

use crate::paths::Platform;
use crate::transcript::{UsageRecord, usage_messages};
use crate::types::{AclpEvent, HarnessId, HookMessage, HookRuntime};

pub use crate::adapters::render::{context_hook, fail_open, joined, plugin_render, quiet};

pub const MAX_OUTPUT_BYTES: usize = 8_192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Canonical {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
    PreCompact,
    SubagentStart,
    SubagentStop,
    Stop,
}

impl Canonical {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "SessionStart" => Some(Self::SessionStart),
            "SessionEnd" => Some(Self::SessionEnd),
            "UserPromptSubmit" => Some(Self::UserPromptSubmit),
            "PreToolUse" => Some(Self::PreToolUse),
            "PostToolUse" => Some(Self::PostToolUse),
            "PostToolUseFailure" => Some(Self::PostToolUseFailure),
            "PreCompact" => Some(Self::PreCompact),
            "SubagentStart" => Some(Self::SubagentStart),
            "SubagentStop" => Some(Self::SubagentStop),
            "Stop" => Some(Self::Stop),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookSpec {
    pub event: &'static str,
    pub matcher: Option<&'static str>,
    pub timeout: u64,
}

impl HookSpec {
    #[must_use]
    pub const fn plain(event: &'static str, timeout: u64) -> Self {
        Self {
            event,
            matcher: None,
            timeout,
        }
    }

    #[must_use]
    pub const fn matched(event: &'static str, matcher: &'static str, timeout: u64) -> Self {
        Self {
            event,
            matcher: Some(matcher),
            timeout,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HookInput {
    pub session_id: Option<String>,
    pub prompt: Option<String>,
    pub tool: Option<String>,
    pub call_id: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub reason: Option<String>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
    pub transcript: Option<String>,
    pub agent_transcript: Option<String>,
}

#[derive(Clone, Copy)]
pub struct MapOptions {
    pub guarded: bool,
    pub usage: Option<fn(&Path) -> Vec<UsageRecord>>,
}

#[must_use]
pub fn quote_unix(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn is_bare_word(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[must_use]
pub fn quote_arg(value: &str, platform: Platform, force_quote: bool) -> String {
    if !force_quote && is_bare_word(value) {
        return value.to_owned();
    }
    if platform == Platform::Windows {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        quote_unix(value)
    }
}

#[must_use]
pub fn hook_line(
    runtime: &HookRuntime,
    harness: HarnessId,
    event: &str,
    platform: Platform,
) -> String {
    let mut parts = Vec::with_capacity(runtime.hook_argv.len() + 2);
    for (idx, arg) in runtime.hook_argv.iter().enumerate() {
        parts.push(quote_arg(arg, platform, idx == 0));
    }
    parts.push(harness.as_str().to_owned());
    parts.push(event.to_owned());
    parts.join(" ")
}

#[must_use]
pub fn command_handler(command: &str, timeout: u64) -> Value {
    json!({
        "type": "command",
        "command": command,
        "timeout": timeout,
    })
}

#[must_use]
pub fn grouped(
    runtime: &HookRuntime,
    harness: HarnessId,
    specs: &[HookSpec],
    platform: Platform,
    handler: fn(&str, u64) -> Value,
) -> BTreeMap<String, Vec<Value>> {
    let mut map = BTreeMap::new();
    for spec in specs {
        let cmd = hook_line(runtime, harness, spec.event, platform);
        let mut entry = Map::new();
        if let Some(matcher) = spec.matcher {
            entry.insert("matcher".to_owned(), Value::String(matcher.to_owned()));
        }
        entry.insert(
            "hooks".to_owned(),
            Value::Array(vec![handler(&cmd, spec.timeout)]),
        );
        map.insert(spec.event.to_owned(), vec![Value::Object(entry)]);
    }
    map
}

#[must_use]
pub fn flat(
    runtime: &HookRuntime,
    harness: HarnessId,
    specs: &[HookSpec],
    platform: Platform,
    handler: fn(&str, u64) -> Value,
) -> BTreeMap<String, Vec<Value>> {
    let mut map = BTreeMap::new();
    for spec in specs {
        let cmd = hook_line(runtime, harness, spec.event, platform);
        map.insert(spec.event.to_owned(), vec![handler(&cmd, spec.timeout)]);
    }
    map
}

#[must_use]
pub fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[must_use]
pub fn claude_input(payload: &Value) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("session_id")),
        prompt: non_empty_str(obj.get("prompt")),
        tool: non_empty_str(obj.get("tool_name")),
        call_id: non_empty_str(obj.get("tool_use_id")),
        input: obj.get("tool_input").filter(|v| !v.is_null()).cloned(),
        output: obj.get("tool_response").filter(|v| !v.is_null()).cloned(),
        error: non_empty_str(obj.get("error")),
        reason: non_empty_str(obj.get("trigger"))
            .or_else(|| non_empty_str(obj.get("source")))
            .or_else(|| non_empty_str(obj.get("reason"))),
        agent_id: non_empty_str(obj.get("agent_id")),
        agent_type: non_empty_str(obj.get("agent_type")),
        transcript: non_empty_str(obj.get("transcript_path")),
        agent_transcript: non_empty_str(obj.get("agent_transcript_path")),
    }
}

fn clip_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[must_use]
pub fn output_text(value: Option<&Value>) -> Option<Payload> {
    let val = value.filter(|v| !v.is_null())?;
    let owned;
    let text = match val.as_str() {
        Some(s) => s,
        None => {
            owned = serde_json::to_string(val).unwrap_or_default();
            owned.as_str()
        }
    };
    let clipped = clip_utf8(text, MAX_OUTPUT_BYTES);
    Some(Payload {
        content: vec![ContentBlock::Text {
            text: clipped.to_owned(),
        }],
        structured_content: None,
    })
}

#[must_use]
pub fn to_messages(event: Canonical, h: HookInput, opts: MapOptions) -> Vec<HookMessage> {
    let Some(session_id) = h.session_id else {
        return Vec::new();
    };
    let has_agent = h.agent_id.is_some() || h.agent_type.is_some();
    let agent = AgentRef {
        id: h.agent_id.clone(),
        name: h.agent_type.clone(),
    };

    match event {
        Canonical::SessionStart => vec![HookMessage::new(
            AclpEvent::SessionStarted(SessionStartedParams {
                session_id,
                run_id: None,
                agent_id: None,
                reason: h.reason,
                parent_session_id: None,
            }),
            false,
        )],
        Canonical::SessionEnd => vec![HookMessage::new(
            AclpEvent::SessionEnded(SessionEndedParams {
                session_id,
                run_id: None,
                agent_id: None,
                reason: h.reason,
            }),
            false,
        )],
        Canonical::UserPromptSubmit => {
            let Some(prompt) = h.prompt.filter(|p| !p.trim().is_empty()) else {
                return Vec::new();
            };
            vec![HookMessage::new(
                AclpEvent::InputSubmitted(InputSubmittedParams {
                    session_id,
                    run_id: None,
                    agent_id: None,
                    content: vec![ContentBlock::Text { text: prompt }],
                    structured_content: None,
                }),
                opts.guarded,
            )]
        }
        Canonical::PreToolUse => {
            let Some(name) = h.tool else {
                return Vec::new();
            };
            vec![HookMessage::new(
                AclpEvent::ToolRequested(ToolRequestedParams {
                    session_id,
                    run_id: None,
                    agent_id: h.agent_id,
                    call: ProposedToolCall {
                        id: h.call_id,
                        name,
                        arguments: h.input.unwrap_or_else(|| Value::Object(Map::new())),
                    },
                }),
                opts.guarded,
            )]
        }
        Canonical::PostToolUse | Canonical::PostToolUseFailure => {
            let Some(name) = h.tool else {
                return Vec::new();
            };
            let output = output_text(h.output.as_ref());
            let outcome = if event == Canonical::PostToolUseFailure {
                ToolCompletion::Failed {
                    error: Some(Failure {
                        message: h.error.unwrap_or_else(|| "Tool failed".to_owned()),
                        code: None,
                    }),
                    output,
                }
            } else {
                ToolCompletion::Succeeded { output }
            };
            vec![HookMessage::new(
                AclpEvent::ToolFinished(ToolFinishedParams {
                    session_id,
                    run_id: None,
                    agent_id: h.agent_id,
                    call: ObservedToolCall {
                        id: h.call_id,
                        name,
                        arguments: h.input,
                    },
                    outcome,
                }),
                false,
            )]
        }
        Canonical::PreCompact => vec![HookMessage::new(
            AclpEvent::ContextCompactionRequested(ContextCompactionRequestedParams {
                session_id,
                run_id: None,
                agent_id: None,
                reason: h.reason,
            }),
            false,
        )],
        Canonical::SubagentStart => {
            if !has_agent {
                return Vec::new();
            }
            vec![HookMessage::new(
                AclpEvent::AgentStarted(AgentStartedParams {
                    session_id,
                    run_id: None,
                    agent_id: None,
                    agent,
                    child_run_id: None,
                    input: None,
                }),
                false,
            )]
        }
        Canonical::SubagentStop => {
            let mut out = Vec::new();
            if has_agent {
                out.push(HookMessage::new(
                    AclpEvent::AgentFinished(AgentFinishedParams {
                        session_id: session_id.clone(),
                        run_id: None,
                        agent_id: None,
                        agent,
                        child_run_id: None,
                        outcome: RunCompletion::Succeeded { output: None },
                    }),
                    false,
                ));
            }
            if let (Some(path), Some(usage_fn)) = (h.agent_transcript.as_deref(), opts.usage) {
                let records = usage_fn(Path::new(path));
                out.extend(usage_messages(&session_id, records, h.agent_id.as_deref()));
            }
            out
        }
        Canonical::Stop => {
            let mut out = vec![HookMessage::new(
                AclpEvent::RunFinished(RunFinishedParams {
                    session_id: session_id.clone(),
                    run_id: None,
                    agent_id: None,
                    outcome: RunCompletion::Succeeded { output: None },
                }),
                false,
            )];
            if let (Some(path), Some(usage_fn)) = (h.transcript.as_deref(), opts.usage) {
                let records = usage_fn(Path::new(path));
                out.extend(usage_messages(&session_id, records, None));
            }
            out
        }
    }
}
