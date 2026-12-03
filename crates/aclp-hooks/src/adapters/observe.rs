use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::adapters::command::{Canonical, HookInput, HookSpec, non_empty_str, quiet};
use crate::adapters::hook_spec::{HookAdapter, HookLayout, default_root, no_extra};
use crate::paths::HookEnv;
use crate::types::{HarnessId, HookOutput, Outcome, PlanOptions, Scope, Support};

const CURSOR_HOOKS: &[HookSpec] = &[
    HookSpec::plain("sessionStart", 5),
    HookSpec::plain("beforeSubmitPrompt", 5),
    HookSpec::plain("postToolUse", 5),
    HookSpec::plain("postToolUseFailure", 5),
    HookSpec::plain("preCompact", 5),
    HookSpec::plain("subagentStart", 5),
    HookSpec::plain("subagentStop", 5),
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
    HookSpec::plain("post_write_code", 0),
    HookSpec::plain("post_cascade_response", 0),
];

const WINDSURF_EVENTS: &[&str] = &[
    "pre_user_prompt",
    "pre_run_command",
    "post_run_command",
    "pre_mcp_tool_use",
    "post_mcp_tool_use",
    "post_write_code",
    "post_cascade_response",
];

fn render_quiet(_event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
    quiet()
}

fn render_cursor(event: &str, _outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
    if event == "beforeSubmitPrompt" {
        HookOutput::stdout("{\"continue\":true}\n")
    } else {
        HookOutput::ok()
    }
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

fn cursor_normalize(payload: &Value) -> HookInput {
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
        transcript: None,
        agent_transcript: None,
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
        transcript: None,
        agent_transcript: None,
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
        "pre_run_command" | "pre_mcp_tool_use" => Some(Canonical::PreToolUse),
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
        "post_write_code" => Some("write_code"),
        _ => None,
    }
}

fn windsurf_normalize(payload: &Value) -> HookInput {
    let Some(obj) = payload.as_object() else {
        return HookInput::default();
    };
    let info_val = obj.get("tool_info").filter(|v| v.is_object());
    let info = info_val.and_then(Value::as_object);
    let action = non_empty_str(obj.get("agent_action_name")).unwrap_or_default();
    let tool = info
        .and_then(|i| non_empty_str(i.get("mcp_tool_name")))
        .or_else(|| windsurf_action_tool(&action).map(str::to_owned));
    let call_id = tool
        .as_ref()
        .and_then(|_| non_empty_str(obj.get("execution_id")));
    let input = tool.as_ref().map(|_| {
        info_val
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()))
    });

    HookInput {
        session_id: non_empty_str(obj.get("trajectory_id")),
        prompt: info.and_then(|i| non_empty_str(i.get("user_prompt"))),
        tool,
        call_id,
        input,
        output: None,
        error: None,
        reason: None,
        agent_id: None,
        agent_type: None,
        transcript: None,
        agent_transcript: None,
    }
}

pub static CURSOR: HookAdapter = HookAdapter {
    id: HarnessId::Cursor,
    name: "Cursor",
    support: Support::Observe,
    events: CURSOR_EVENTS,
    home: |env| env.home.join(".cursor"),
    path: |env, opts| match opts.scope {
        Scope::Project => env.cwd.join(".cursor").join("hooks.json"),
        Scope::User => env.home.join(".cursor").join("hooks.json"),
    },
    root: default_root,
    layout: HookLayout::Flat,
    hooks: CURSOR_HOOKS,
    alias: cursor_alias,
    handler: Some(cursor_handler),
    extra: cursor_extra,
    normalize: cursor_normalize,
    usage: None,
    render_fn: render_cursor,
    notes: &[
        "Cursor can add context only at session start and after tools, not before a prompt, so servers observe Cursor prompts. aclp does not hook preToolUse because a Cursor permission hook must answer allow or deny.",
    ],
};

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
    layout: HookLayout::Grouped,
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

pub static WINDSURF: HookAdapter = HookAdapter {
    id: HarnessId::Windsurf,
    name: "Windsurf",
    support: Support::Observe,
    events: WINDSURF_EVENTS,
    home: windsurf_home,
    path: windsurf_path,
    root: default_root,
    layout: HookLayout::Flat,
    hooks: WINDSURF_HOOKS,
    alias: windsurf_alias,
    handler: Some(windsurf_handler),
    extra: no_extra,
    normalize: windsurf_normalize,
    usage: None,
    render_fn: render_quiet,
    notes: &[
        "Cascade hooks can block but cannot add context, so servers observe Windsurf prompts and tools. Windsurf has no session start or end hooks.",
    ],
};
