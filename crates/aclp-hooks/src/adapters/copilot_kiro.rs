use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, HookSpec, MapOptions, claude_input, fail_open, flat, hook_line, joined,
    non_empty_str, to_messages,
};
use crate::paths::HookEnv;
use crate::types::{
    Edit, FileEdit, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions, Scope, Support,
};

const COPILOT_HOOKS: &[HookSpec] = &[
    HookSpec::plain("sessionStart", 5),
    HookSpec::plain("userPromptTransformed", 15),
    HookSpec::plain("preToolUse", 5),
    HookSpec::plain("postToolUse", 5),
    HookSpec::plain("postToolUseFailure", 5),
    HookSpec::plain("subagentStart", 5),
    HookSpec::plain("subagentStop", 5),
    HookSpec::plain("agentStop", 5),
    HookSpec::plain("sessionEnd", 5),
];

const COPILOT_EVENTS: &[&str] = &[
    "sessionStart",
    "userPromptTransformed",
    "preToolUse",
    "postToolUse",
    "postToolUseFailure",
    "subagentStart",
    "subagentStop",
    "agentStop",
    "sessionEnd",
];

pub struct CopilotCliAdapter;

pub static COPILOT_CLI: CopilotCliAdapter = CopilotCliAdapter;

fn copilot_home(env: &HookEnv) -> PathBuf {
    env.env_path("COPILOT_HOME", env.home.join(".copilot"))
}

fn copilot_handler(command: &str, timeout: u64) -> Value {
    json!({ "type": "command", "command": command, "timeoutSec": timeout })
}

fn copilot_args(value: &Value) -> Value {
    match value.as_str() {
        Some(raw) => serde_json::from_str(raw).unwrap_or_else(|_| value.clone()),
        None => value.clone(),
    }
}

fn copilot_error_text(value: Option<&Value>) -> Option<String> {
    non_empty_str(value).or_else(|| {
        value
            .and_then(Value::as_object)
            .and_then(|obj| non_empty_str(obj.get("message")))
    })
}

fn copilot_normalize(obj: &Map<String, Value>) -> HookInput {
    let result = obj.get("toolResult").and_then(Value::as_object);
    HookInput {
        session_id: non_empty_str(obj.get("sessionId")),
        prompt: non_empty_str(obj.get("prompt")),
        tool: non_empty_str(obj.get("toolName")),
        call_id: None,
        input: obj
            .get("toolArgs")
            .filter(|v| !v.is_null())
            .map(copilot_args),
        output: result
            .and_then(|r| r.get("textResultForLlm"))
            .filter(|v| !v.is_null())
            .cloned(),
        error: copilot_error_text(obj.get("error")),
        reason: non_empty_str(obj.get("source"))
            .or_else(|| non_empty_str(obj.get("reason")))
            .or_else(|| non_empty_str(obj.get("stopReason"))),
        agent_id: None,
        agent_type: non_empty_str(obj.get("agentName")),
        transcript: None,
        agent_transcript: None,
    }
}

impl Adapter for CopilotCliAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::CopilotCli
    }

    fn name(&self) -> &'static str {
        "GitHub Copilot CLI"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        COPILOT_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        copilot_home(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".github").join("hooks").join("aclp.json"),
            Scope::User => copilot_home(env).join("hooks").join("aclp.json"),
        };
        let hooks = flat(
            &opts.runtime,
            HarnessId::CopilotCli,
            COPILOT_HOOKS,
            env.platform,
            copilot_handler,
        );
        let content = serde_json::to_string_pretty(&json!({ "version": 1, "hooks": hooks }))
            .unwrap_or_default();
        Plan {
            harness: HarnessId::CopilotCli,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: format!("{content}\n"),
                executable: false,
            })],
            notes: vec![
                "Copilot CLI adds context by rewriting the transformed prompt; it cannot block a prompt, so a failed guarded request lets the prompt through without context.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, _env: Option<&HookEnv>) -> Vec<HookMessage> {
        let canonical = match event {
            "sessionStart" => Canonical::SessionStart,
            "userPromptTransformed" => Canonical::UserPromptSubmit,
            "preToolUse" => Canonical::PreToolUse,
            "postToolUse" => Canonical::PostToolUse,
            "postToolUseFailure" => Canonical::PostToolUseFailure,
            "subagentStart" => Canonical::SubagentStart,
            "subagentStop" => Canonical::SubagentStop,
            "agentStop" => Canonical::Stop,
            "sessionEnd" => Canonical::SessionEnd,
            _ => return Vec::new(),
        };
        let Some(obj) = payload.as_object() else {
            return Vec::new();
        };
        let failed = canonical == Canonical::PostToolUse
            && obj
                .get("toolResult")
                .and_then(Value::as_object)
                .and_then(|r| r.get("resultType"))
                .and_then(Value::as_str)
                == Some("failure");
        let resolved = if failed {
            Canonical::PostToolUseFailure
        } else {
            canonical
        };
        to_messages(
            resolved,
            copilot_normalize(obj),
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, payload: Option<&Value>) -> HookOutput {
        if event == "preToolUse" {
            if let Some(reason) = &outcome.blocked {
                let body = json!({
                    "permissionDecision": "deny",
                    "permissionDecisionReason": reason,
                });
                return HookOutput::stdout(format!("{body}\n"));
            }
            return HookOutput::ok();
        }
        if event != "userPromptTransformed" {
            return HookOutput::ok();
        }
        if outcome.blocked.is_some() || outcome.context.is_empty() {
            return fail_open(outcome);
        }
        let original = payload
            .and_then(Value::as_object)
            .and_then(|obj| non_empty_str(obj.get("transformedPrompt")))
            .unwrap_or_default();
        let body = json!({
            "modifiedTransformedPrompt": format!("{}\n\n{original}", joined(outcome)),
        });
        HookOutput::stdout(format!("{body}\n"))
    }
}

const KIRO_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("PromptSubmit", 15),
    HookSpec::plain("PreToolUse", 5),
    HookSpec::plain("PostToolUse", 5),
    HookSpec::plain("AgentStop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const KIRO_EVENTS: &[&str] = &[
    "SessionStart",
    "PromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "AgentStop",
    "SessionEnd",
];

pub struct KiroCliAdapter;

pub static KIRO_CLI: KiroCliAdapter = KiroCliAdapter;

impl Adapter for KiroCliAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::KiroCli
    }

    fn name(&self) -> &'static str {
        "Kiro CLI"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        KIRO_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".kiro").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let base = match opts.scope {
            Scope::Project => &env.cwd,
            Scope::User => &env.home,
        };
        let path = base.join(".kiro").join("hooks").join("aclp.json");
        let hooks: Vec<Value> = KIRO_HOOKS
            .iter()
            .map(|h| {
                let cmd = hook_line(&opts.runtime, HarnessId::KiroCli, h.event, env.platform);
                json!({
                    "name": format!("aclp {}", h.event),
                    "trigger": h.event,
                    "action": { "type": "command", "command": cmd },
                    "timeout": h.timeout,
                })
            })
            .collect();
        let content = serde_json::to_string_pretty(&json!({ "version": "v1", "hooks": hooks }))
            .unwrap_or_default();
        Plan {
            harness: HarnessId::KiroCli,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: format!("{content}\n"),
                executable: false,
            })],
            notes: vec![
                "Kiro CLI V3 adds a command hook's stdout to the agent context; it cannot block a prompt, so a failed guarded request lets the prompt through without context.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let canonical = match event {
            "SessionStart" => Canonical::SessionStart,
            "PromptSubmit" => Canonical::UserPromptSubmit,
            "PreToolUse" => Canonical::PreToolUse,
            "PostToolUse" => Canonical::PostToolUse,
            "AgentStop" => Canonical::Stop,
            "SessionEnd" => Canonical::SessionEnd,
            _ => return Vec::new(),
        };
        let mut input = claude_input(payload);
        if input.prompt.is_none() {
            input.prompt = env.and_then(|e| e.var("USER_PROMPT")).map(str::to_owned);
        }
        to_messages(
            canonical,
            input,
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        if event == "PreToolUse" {
            if let Some(reason) = &outcome.blocked {
                return HookOutput::stderr(format!("ACLP blocked this tool: {reason}\n"), 2);
            }
            return HookOutput::ok();
        }
        if event != "PromptSubmit" {
            return HookOutput::ok();
        }
        if outcome.blocked.is_some() || outcome.context.is_empty() {
            return fail_open(outcome);
        }
        HookOutput::stdout(format!("{}\n", joined(outcome)))
    }
}
