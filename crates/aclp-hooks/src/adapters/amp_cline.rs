use serde_json::Value;

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, MapOptions, extract_assistant_text, extract_workspace_structured,
    non_empty_str, plugin_render, to_messages,
};
use crate::adapters::plugins::{amp_plugin_file, cline_plugin_file};
use crate::paths::HookEnv;
use crate::transcript::{UsageRecord, non_neg_u64, usage_messages};
use crate::types::{
    Edit, FileEdit, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions, Scope, Support,
};

const AMP_EVENTS: &[&str] = &[
    "session.start",
    "agent.start",
    "tool.call",
    "tool.result",
    "agent.end",
    "session.end",
];

pub struct AmpAdapter;

pub static AMP: AmpAdapter = AmpAdapter;

fn amp_normalize(payload: &Value, env: Option<&HookEnv>) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("threadId")),
        prompt: non_empty_str(obj.get("message")).or_else(|| non_empty_str(obj.get("prompt"))),
        tool: non_empty_str(obj.get("tool")),
        call_id: non_empty_str(obj.get("toolUseID")),
        input: obj.get("input").filter(|v| !v.is_null()).cloned(),
        output: obj.get("output").filter(|v| !v.is_null()).cloned(),
        error: None,
        reason: None,
        agent_id: None,
        agent_type: None,
        parent_session_id: None,
        transcript: None,
        agent_transcript: None,
        assistant_message: extract_assistant_text(payload),
        structured_content: extract_workspace_structured(payload, env),
    }
}

impl Adapter for AmpAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Amp
    }

    fn name(&self) -> &'static str {
        "Amp"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        AMP_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.xdg_config_dir().join("amp").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".amp").join("plugins").join("aclp.ts"),
            Scope::User => env
                .xdg_config_dir()
                .join("amp")
                .join("plugins")
                .join("aclp.ts"),
        };
        Plan {
            harness: HarnessId::Amp,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: amp_plugin_file(&opts.runtime),
                executable: false,
            })],
            notes: vec![
                "Amp loads plugins at startup or on plugin reload. Amp has no session end event; aclp reports session.ended when the plugin is disposed.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let failed = event == "tool.result"
            && payload
                .as_object()
                .and_then(|obj| obj.get("status"))
                .and_then(Value::as_str)
                == Some("error");
        let canonical = if failed {
            Canonical::PostToolUseFailure
        } else {
            match event {
                "session.start" => Canonical::SessionStart,
                "agent.start" => Canonical::UserPromptSubmit,
                "tool.call" => Canonical::PreToolUse,
                "tool.result" => Canonical::PostToolUse,
                "agent.end" => Canonical::Stop,
                "session.end" => Canonical::SessionEnd,
                _ => return Vec::new(),
            }
        };
        to_messages(
            canonical,
            amp_normalize(payload, env),
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "agent.start", "tool.call", outcome)
    }
}

const CLINE_EVENTS: &[&str] = &[
    "session.start",
    "prompt",
    "tool.before",
    "tool.after",
    "context.compact",
    "run.after",
    "session.end",
];

pub struct ClineCliAdapter;

pub static CLINE_CLI: ClineCliAdapter = ClineCliAdapter;

fn cline_normalize(payload: &Value, env: Option<&HookEnv>) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("sessionId")),
        prompt: non_empty_str(obj.get("prompt")),
        tool: non_empty_str(obj.get("toolName")),
        call_id: non_empty_str(obj.get("toolCallId")),
        input: obj.get("input").filter(|v| !v.is_null()).cloned(),
        output: obj.get("output").filter(|v| !v.is_null()).cloned(),
        error: None,
        reason: non_empty_str(obj.get("reason")).or_else(|| non_empty_str(obj.get("trigger"))),
        agent_id: None,
        agent_type: None,
        parent_session_id: None,
        transcript: None,
        agent_transcript: None,
        assistant_message: extract_assistant_text(payload),
        structured_content: extract_workspace_structured(payload, env),
    }
}

fn cline_usage(payload: &Value) -> Vec<HookMessage> {
    let Some(obj) = payload.as_object() else {
        return Vec::new();
    };
    let Some(session_id) = non_empty_str(obj.get("sessionId")) else {
        return Vec::new();
    };
    let Some(u) = obj.get("usage").and_then(Value::as_object) else {
        return Vec::new();
    };
    if !u.contains_key("inputTokens") || u.get("inputTokens").is_some_and(Value::is_null) {
        return Vec::new();
    }
    usage_messages(
        &session_id,
        vec![UsageRecord {
            id: None,
            model: None,
            input_tokens: non_neg_u64(u.get("inputTokens")),
            output_tokens: non_neg_u64(u.get("outputTokens")),
            cached_input_tokens: non_neg_u64(u.get("cacheReadTokens")),
            cache_write_tokens: 0,
        }],
        None,
    )
}

impl Adapter for ClineCliAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::ClineCli
    }

    fn name(&self) -> &'static str {
        "Cline CLI/SDK"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        CLINE_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".cline").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let base = match opts.scope {
            Scope::Project => &env.cwd,
            Scope::User => &env.home,
        };
        let path = base.join(".cline").join("plugins").join("aclp.ts");
        Plan {
            harness: HarnessId::ClineCli,
            scope: opts.scope,
            edits: vec![Edit::File(FileEdit {
                path,
                content: cline_plugin_file(&opts.runtime),
                executable: false,
            })],
            notes: vec![
                "Covers the Cline CLI and SDK, which discover ~/.cline/plugins; the VS Code and JetBrains extensions do not load these plugins.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let failed = event == "tool.after"
            && payload
                .as_object()
                .and_then(|obj| obj.get("isError"))
                .and_then(Value::as_bool)
                == Some(true);
        let canonical = if failed {
            Canonical::PostToolUseFailure
        } else {
            match event {
                "session.start" => Canonical::SessionStart,
                "prompt" => Canonical::UserPromptSubmit,
                "tool.before" => Canonical::PreToolUse,
                "tool.after" => Canonical::PostToolUse,
                "context.compact" => Canonical::PreCompact,
                "run.after" => Canonical::Stop,
                "session.end" => Canonical::SessionEnd,
                _ => return Vec::new(),
            }
        };
        let mut messages = to_messages(
            canonical,
            cline_normalize(payload, env),
            MapOptions {
                guarded: true,
                usage: None,
            },
        );
        if event == "run.after" {
            messages.extend(cline_usage(payload));
        }
        messages
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "prompt", "tool.before", outcome)
    }
}
