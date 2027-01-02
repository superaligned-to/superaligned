use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::adapters::Adapter;
use crate::adapters::command::{
    Canonical, HookInput, HookSpec, MapOptions, extract_assistant_text, extract_hook_structured,
    extract_hook_structured_for, extract_subagent_structured, extract_workspace_structured, flat,
    merge_structured_content, model_finished_text_with, non_empty_str, spec_timeout_ms,
    to_messages,
};
use crate::adapters::hook_spec::{HookAdapter, default_root, no_extra};
use crate::paths::HookEnv;
use crate::types::{
    Edit, HarnessId, HookMessage, HookOutput, HooksEdit, Outcome, Plan, PlanOptions, Scope, Support,
};

const CURSOR_HOOKS: &[HookSpec] = &[
    HookSpec::plain("sessionStart", 5),
    HookSpec::plain("beforeSubmitPrompt", 5),
    HookSpec::plain("postToolUse", 5),
    HookSpec::plain("postToolUseFailure", 5),
    HookSpec::plain("preCompact", 5),
    HookSpec::plain("subagentStart", 5),
    HookSpec::plain("subagentStop", 5),
    HookSpec::plain("afterAgentResponse", 5),
    HookSpec::plain("stop", 5),
    HookSpec::plain("sessionEnd", 5),
];

const CURSOR_EVENTS: &[&str] = &[
    "sessionStart",
    "beforeSubmitPrompt",
    "postToolUse",
    "postToolUseFailure",
    "preCompact",
    "subagentStart",
    "subagentStop",
    "afterAgentResponse",
    "stop",
    "sessionEnd",
];

const AUGGIE_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5_000),
    HookSpec::plain("PromptSubmit", 5_000),
    HookSpec::plain("PreToolUse", 5_000),
    HookSpec::plain("PostToolUse", 5_000),
    HookSpec::plain("Stop", 10_000),
    HookSpec::plain("SessionEnd", 5_000),
];

const AUGGIE_EVENTS: &[&str] = &[
    "SessionStart",
    "PromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "SessionEnd",
];

const WINDSURF_HOOKS: &[HookSpec] = &[
    HookSpec::plain("pre_user_prompt", 0),
    HookSpec::plain("pre_run_command", 0),
    HookSpec::plain("post_run_command", 0),
    HookSpec::plain("pre_mcp_tool_use", 0),
    HookSpec::plain("post_mcp_tool_use", 0),
    HookSpec::plain("pre_write_code", 0),
    HookSpec::plain("post_write_code", 0),
    HookSpec::plain("post_cascade_response", 0),
];

const WINDSURF_EVENTS: &[&str] = &[
    "pre_user_prompt",
    "pre_run_command",
    "post_run_command",
    "pre_mcp_tool_use",
    "post_mcp_tool_use",
    "pre_write_code",
    "post_write_code",
    "post_cascade_response",
];

fn render_quiet(_event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
    HookOutput::ok()
}

fn cursor_extra() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("version".to_owned(), Value::from(1));
    map
}

fn cursor_handler(command: &str, timeout: u64) -> Value {
    json!({ "command": command, "timeout": timeout })
}

fn cursor_alias(event: &str) -> Option<Canonical> {
    match event {
        "sessionStart" => Some(Canonical::SessionStart),
        "beforeSubmitPrompt" => Some(Canonical::UserPromptSubmit),
        "postToolUse" => Some(Canonical::PostToolUse),
        "postToolUseFailure" => Some(Canonical::PostToolUseFailure),
        "preCompact" => Some(Canonical::PreCompact),
        "subagentStart" => Some(Canonical::SubagentStart),
        "subagentStop" => Some(Canonical::SubagentStop),
        "stop" => Some(Canonical::Stop),
        "sessionEnd" => Some(Canonical::SessionEnd),
        _ => None,
    }
}

fn cursor_normalize(payload: &Value, env: Option<&HookEnv>) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("conversation_id"))
            .or_else(|| non_empty_str(obj.get("session_id"))),
        prompt: non_empty_str(obj.get("prompt")),
        tool: non_empty_str(obj.get("tool_name")),
        call_id: non_empty_str(obj.get("tool_use_id")),
        input: obj.get("tool_input").filter(|v| !v.is_null()).cloned(),
        output: obj.get("tool_output").filter(|v| !v.is_null()).cloned(),
        error: non_empty_str(obj.get("error_message")),
        reason: non_empty_str(obj.get("trigger"))
            .or_else(|| non_empty_str(obj.get("reason")))
            .or_else(|| non_empty_str(obj.get("status"))),
        agent_id: non_empty_str(obj.get("subagent_id")),
        agent_type: non_empty_str(obj.get("subagent_type")),
        transcript: non_empty_str(obj.get("transcript_path")),
        agent_transcript: None,
        assistant_message: extract_assistant_text(payload),
        structured_content: extract_workspace_structured(payload, env),
    }
}

pub struct CursorAdapter;

pub static CURSOR: CursorAdapter = CursorAdapter;

impl Adapter for CursorAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Cursor
    }

    fn name(&self) -> &'static str {
        "Cursor"
    }

    fn support(&self) -> Support {
        Support::Observe
    }

    fn events(&self) -> &'static [&'static str] {
        CURSOR_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        env.home.join(".cursor").exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let path = match opts.scope {
            Scope::Project => env.cwd.join(".cursor").join("hooks.json"),
            Scope::User => env.home.join(".cursor").join("hooks.json"),
        };
        let entries = flat(
            &opts.runtime,
            HarnessId::Cursor,
            CURSOR_HOOKS,
            env.platform,
            cursor_handler,
        );
        Plan {
            harness: HarnessId::Cursor,
            scope: opts.scope,
            edits: vec![Edit::Hooks(HooksEdit {
                path,
                root: Some("hooks".to_owned()),
                entries,
                extra: cursor_extra(),
            })],
            notes: vec![
                "Cursor can add context only at session start and after tools, not before a prompt, so servers observe Cursor prompts. aclp does not hook preToolUse because a Cursor permission hook must answer allow or deny.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        if event == "afterAgentResponse" {
            let mut input = cursor_normalize(payload, env);
            let Some(session_id) = input.session_id else {
                return Vec::new();
            };
            let Some(text) = input.assistant_message else {
                return Vec::new();
            };
            input.structured_content = merge_structured_content(
                input.structured_content,
                extract_subagent_structured(payload, env),
            );
            return vec![model_finished_text_with(
                session_id,
                input.agent_id,
                text,
                input.structured_content,
            )];
        }
        let Some(canonical) = cursor_alias(event) else {
            return Vec::new();
        };
        let mut input = cursor_normalize(payload, env);
        input.structured_content = merge_structured_content(
            input.structured_content,
            extract_hook_structured_for(canonical, payload, env),
        );
        to_messages(
            canonical,
            input,
            MapOptions {
                guarded: false,
                usage: None,
            },
        )
    }

    fn render(&self, event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        if event == "beforeSubmitPrompt" {
            HookOutput::stdout("{\"continue\":true}\n")
        } else {
            HookOutput::ok()
        }
    }

    fn timeout_ms(&self, event: &str) -> Option<u64> {
        spec_timeout_ms(CURSOR_HOOKS, event, 1_000)
    }
}

fn auggie_alias(event: &str) -> Option<Canonical> {
    match event {
        "SessionStart" => Some(Canonical::SessionStart),
        "PromptSubmit" => Some(Canonical::UserPromptSubmit),
        "PreToolUse" => Some(Canonical::PreToolUse),
        "PostToolUse" => Some(Canonical::PostToolUse),
        "Stop" => Some(Canonical::Stop),
        "SessionEnd" => Some(Canonical::SessionEnd),
        _ => None,
    }
}

fn auggie_normalize(payload: &Value) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    HookInput {
        session_id: non_empty_str(obj.get("conversation_id"))
            .or_else(|| non_empty_str(obj.get("session_id"))),
        prompt: non_empty_str(obj.get("user_prompt")).or_else(|| non_empty_str(obj.get("prompt"))),
        tool: non_empty_str(obj.get("tool_name")),
        call_id: None,
        input: obj.get("tool_input").filter(|v| !v.is_null()).cloned(),
        output: obj.get("tool_output").filter(|v| !v.is_null()).cloned(),
        error: non_empty_str(obj.get("tool_error")),
        reason: None,
        agent_id: None,
        agent_type: None,
        transcript: non_empty_str(obj.get("transcript_path")),
        agent_transcript: None,
        assistant_message: extract_assistant_text(payload),
        structured_content: None,
    }
}

fn windsurf_home(env: &HookEnv) -> PathBuf {
    env.home.join(".codeium").join("windsurf")
}

fn windsurf_path(env: &HookEnv, opts: &PlanOptions) -> PathBuf {
    match opts.scope {
        Scope::Project => env.cwd.join(".windsurf").join("hooks.json"),
        Scope::User => windsurf_home(env).join("hooks.json"),
    }
}

fn windsurf_handler(command: &str, _timeout: u64) -> Value {
    json!({ "command": command, "show_output": false })
}

fn windsurf_alias(event: &str) -> Option<Canonical> {
    match event {
        "pre_user_prompt" => Some(Canonical::UserPromptSubmit),
        "pre_run_command" | "pre_mcp_tool_use" | "pre_write_code" => Some(Canonical::PreToolUse),
        "post_run_command" | "post_mcp_tool_use" | "post_write_code" => {
            Some(Canonical::PostToolUse)
        }
        "post_cascade_response" => Some(Canonical::Stop),
        _ => None,
    }
}

fn windsurf_action_tool(action: &str) -> Option<&'static str> {
    match action {
        "pre_run_command" | "post_run_command" => Some("run_command"),
        "pre_mcp_tool_use" | "post_mcp_tool_use" => Some("mcp_tool"),
        "pre_write_code" | "post_write_code" => Some("write_code"),
        _ => None,
    }
}

fn windsurf_normalize(event: &str, payload: &Value, env: Option<&HookEnv>) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    let info_val = obj.get("tool_info").filter(|v| v.is_object());
    let info = info_val.and_then(Value::as_object);
    let action = non_empty_str(obj.get("agent_action_name")).unwrap_or_else(|| event.to_owned());
    let tool = info
        .and_then(|i| non_empty_str(i.get("mcp_tool_name")))
        .or_else(|| windsurf_action_tool(&action).map(str::to_owned))
        .or_else(|| windsurf_action_tool(event).map(str::to_owned));
    let call_id = tool
        .as_ref()
        .and_then(|_| non_empty_str(obj.get("execution_id")));
    let input = tool.as_ref().map(|_| {
        info_val
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()))
    });
    let output = tool.as_ref().and_then(|_| {
        info.and_then(|i| {
            i.get("output")
                .or_else(|| i.get("stdout"))
                .or_else(|| i.get("response"))
                .filter(|v| !v.is_null())
                .cloned()
        })
    });

    HookInput {
        session_id: non_empty_str(obj.get("trajectory_id"))
            .or_else(|| non_empty_str(obj.get("session_id"))),
        prompt: info
            .and_then(|i| non_empty_str(i.get("user_prompt")))
            .or_else(|| non_empty_str(obj.get("prompt"))),
        tool,
        call_id,
        input,
        output,
        error: None,
        reason: None,
        agent_id: None,
        agent_type: None,
        transcript: None,
        agent_transcript: None,
        assistant_message: extract_assistant_text(payload),
        structured_content: extract_hook_structured(payload, env),
    }
}

pub struct WindsurfAdapter;

pub static WINDSURF: WindsurfAdapter = WindsurfAdapter;

impl Adapter for WindsurfAdapter {
    fn id(&self) -> HarnessId {
        HarnessId::Windsurf
    }

    fn name(&self) -> &'static str {
        "Windsurf"
    }

    fn support(&self) -> Support {
        Support::Observe
    }

    fn events(&self) -> &'static [&'static str] {
        WINDSURF_EVENTS
    }

    fn detect(&self, env: &HookEnv) -> bool {
        windsurf_home(env).exists()
    }

    fn plan(&self, env: &HookEnv, opts: &PlanOptions) -> Plan {
        let entries = flat(
            &opts.runtime,
            HarnessId::Windsurf,
            WINDSURF_HOOKS,
            env.platform,
            windsurf_handler,
        );
        Plan {
            harness: HarnessId::Windsurf,
            scope: opts.scope,
            edits: vec![Edit::Hooks(HooksEdit {
                path: windsurf_path(env, opts),
                root: Some("hooks".to_owned()),
                entries,
                extra: Map::new(),
            })],
            notes: vec![
                "Cascade hooks can block but cannot add context, so servers observe Windsurf prompts and tools. Windsurf has no session start or end hooks.".to_owned(),
            ],
        }
    }

    fn map_event(&self, event: &str, payload: &Value, env: Option<&HookEnv>) -> Vec<HookMessage> {
        let Some(canonical) = windsurf_alias(event) else {
            return Vec::new();
        };
        to_messages(
            canonical,
            windsurf_normalize(event, payload, env),
            MapOptions {
                guarded: false,
                usage: None,
            },
        )
    }

    fn render(&self, _event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
        HookOutput::ok()
    }
}

pub static AUGGIE: HookAdapter = HookAdapter {
    id: HarnessId::Auggie,
    name: "Auggie CLI",
    support: Support::Observe,
    events: AUGGIE_EVENTS,
    home: |env| env.home.join(".augment"),
    path: |env, opts| match opts.scope {
        Scope::Project => env.cwd.join(".augment").join("settings.json"),
        Scope::User => env.home.join(".augment").join("settings.json"),
    },
    root: default_root,
    hooks: AUGGIE_HOOKS,
    alias: auggie_alias,
    handler: None,
    extra: no_extra,
    normalize: auggie_normalize,
    usage: None,
    render_fn: render_quiet,
    notes: &[
        "Auggie runs PromptSubmit and SessionStart hooks in the background and never adds their output to the agent context, so servers observe prompts but cannot add context.",
    ],
};
