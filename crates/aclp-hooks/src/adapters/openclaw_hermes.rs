use std::path::PathBuf;

use serde_json::{Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, MapOptions, claude_input, joined, non_empty_str, plugin_render,
    to_messages,
};
use crate::adapters::plugins::{hermes_python_module, hermes_yaml, openclaw_plugin_file};
use crate::edits::MANAGED;
use crate::paths::HookEnv;
use crate::run::VERSION;
use crate::transcript::{UsageRecord, non_neg_u64, usage_messages};
use crate::types::{
    Edit, FileEdit, HarnessId, HookMessage, HookOutput, Outcome, Plan, PlanOptions, Scope, Support,
};

const OPENCLAW_EVENTS: &[&str] = &[
    "session_start",
    "before_prompt_build",
    "before_tool_call",
    "after_tool_call",
    "before_compaction",
    "llm_output",
    "agent_end",
    "session_end",
];

pub struct OpenclawAdapter;

pub static OPENCLAW: OpenclawAdapter = OpenclawAdapter;

fn openclaw_normalize(payload: &Value) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("sessionId")),
        prompt: non_empty_str(obj.get("prompt")),
        tool: non_empty_str(obj.get("toolName")),
        call_id: non_empty_str(obj.get("toolCallId")),
        input: obj.get("params").filter(|v| !v.is_null()).cloned(),
        output: obj.get("result").filter(|v| !v.is_null()).cloned(),
        error: non_empty_str(obj.get("error")),
        reason: non_empty_str(obj.get("reason")).or_else(|| non_empty_str(obj.get("trigger"))),
        agent_id: None,
        agent_type: None,
        transcript: None,
        agent_transcript: None,
    }
}

fn openclaw_usage(payload: &Value) -> Vec<HookMessage> {
    let Some(obj) = payload.as_object() else {
        return Vec::new();
    };
    let Some(session_id) = non_empty_str(obj.get("sessionId")) else {
        return Vec::new();
    };
    let Some(u) = obj.get("usage").and_then(Value::as_object) else {
        return Vec::new();
    };
    if !u.contains_key("input") || u.get("input").is_some_and(Value::is_null) {
        return Vec::new();
    }
    let cached = non_neg_u64(u.get("cacheRead"));
    usage_messages(
        &session_id,
        vec![UsageRecord {
            id: None,
            model: None,
            input_tokens: non_neg_u64(u.get("input")) + non_neg_u64(u.get("cacheWrite")) + cached,
            output_tokens: non_neg_u64(u.get("output")),
            cached_input_tokens: cached,
        }],
        None,
    )
}

impl Adapter for OpenclawAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Openclaw
    }

    fn name(&self) -> &'static str {
        "OpenClaw"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        OPENCLAW_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".openclaw").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let dir = env.home.join(".openclaw").join("extensions").join("aclp");
        let pkg = serde_json::to_string_pretty(&json!({
            "name": "aclp-openclaw",
            "version": VERSION,
            "private": true,
            "type": "module",
            "description": format!("{MANAGED}."),
            "openclaw": { "extensions": ["./index.js"] },
        }))
        .unwrap_or_default();
        let manifest = serde_json::to_string_pretty(&json!({
            "id": "aclp",
            "name": "ACLP",
            "description": format!("Reports OpenClaw events to ACLP servers and adds their context to prompts. {MANAGED}."),
            "configSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {},
            },
        }))
        .unwrap_or_default();
        Plan {
            harness: HarnessId::Openclaw,
            scope: Scope::User,
            edits: vec![
                Edit::File(FileEdit {
                    path: dir.join("package.json"),
                    content: format!("{pkg}\n"),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("openclaw.plugin.json"),
                    content: format!("{manifest}\n"),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("index.js"),
                    content: openclaw_plugin_file(&opts.runtime),
                    executable: false,
                }),
            ],
            notes: vec![
                "Enable the plugin and its prompt hooks, then restart the gateway: openclaw plugins enable aclp && openclaw config set plugins.entries.aclp.hooks.allowConversationAccess true --strict-json".to_owned(),
                "OpenClaw plugins are installed per user; --project has no effect.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, _env: Option<&HookEnv>) -> Vec<HookMessage> {
        if event == "llm_output" {
            return openclaw_usage(payload);
        }
        let failed = event == "after_tool_call"
            && payload
                .as_object()
                .and_then(|obj| obj.get("error"))
                .is_some_and(|v| !v.is_null());
        let canonical = if failed {
            Canonical::PostToolUseFailure
        } else {
            match event {
                "session_start" => Canonical::SessionStart,
                "before_prompt_build" => Canonical::UserPromptSubmit,
                "before_tool_call" => Canonical::PreToolUse,
                "after_tool_call" => Canonical::PostToolUse,
                "before_compaction" => Canonical::PreCompact,
                "agent_end" => Canonical::Stop,
                "session_end" => Canonical::SessionEnd,
                _ => return Vec::new(),
            }
        };
        to_messages(
            canonical,
            openclaw_normalize(payload),
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        plugin_render(event, "before_prompt_build", "before_tool_call", outcome)
    }
}

const HERMES_EVENTS: &[&str] = &[
    "on_session_start",
    "pre_llm_call",
    "pre_tool_call",
    "post_tool_call",
    "post_llm_call",
    "subagent_start",
    "subagent_stop",
    "on_session_end",
];

pub struct HermesAdapter;

pub static HERMES: HermesAdapter = HermesAdapter;

fn hermes_home(env: &HookEnv) -> PathBuf {
    env.env_path("HERMES_HOME", env.home.join(".hermes"))
}

impl Adapter for HermesAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Hermes
    }

    fn name(&self) -> &'static str {
        "Hermes Agent"
    }

    fn support(&self) -> Support {
        Support::Lifecycle
    }

    fn events(&self) -> &'static [&'static str] {
        HERMES_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        hermes_home(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let dir = match opts.scope {
            Scope::Project => env.cwd.join(".hermes").join("plugins").join("aclp"),
            Scope::User => hermes_home(env).join("plugins").join("aclp"),
        };
        Plan {
            harness: HarnessId::Hermes,
            scope: opts.scope,
            edits: vec![
                Edit::File(FileEdit {
                    path: dir.join("plugin.yaml"),
                    content: hermes_yaml(HERMES_EVENTS),
                    executable: false,
                }),
                Edit::File(FileEdit {
                    path: dir.join("__init__.py"),
                    content: hermes_python_module(&opts.runtime),
                    executable: false,
                }),
            ],
            notes: vec![
                "Hermes loads general plugins only when enabled: hermes plugins enable aclp, then restart Hermes. The gateway does not load project plugins.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, _env: Option<&HookEnv>) -> Vec<HookMessage> {
        let canonical = match event {
            "on_session_start" => Canonical::SessionStart,
            "pre_llm_call" => Canonical::UserPromptSubmit,
            "pre_tool_call" => Canonical::PreToolUse,
            "post_tool_call" => Canonical::PostToolUse,
            "post_llm_call" => Canonical::Stop,
            "subagent_start" => Canonical::SubagentStart,
            "subagent_stop" => Canonical::SubagentStop,
            "on_session_end" => Canonical::SessionEnd,
            _ => return Vec::new(),
        };
        to_messages(
            canonical,
            claude_input(payload),
            MapOptions {
                guarded: true,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        if event == "pre_tool_call" {
            if let Some(reason) = &outcome.blocked {
                let body = json!({ "blocked": reason });
                return HookOutput::stdout(format!("{body}\n"));
            }
            return HookOutput::ok();
        }
        if event != "pre_llm_call" {
            return HookOutput::ok();
        }
        let body = if let Some(reason) = &outcome.blocked {
            json!({ "blocked": reason })
        } else if outcome.context.is_empty() {
            json!({})
        } else {
            json!({ "context": joined(outcome) })
        };
        HookOutput::stdout(format!("{body}\n"))
    }
}
