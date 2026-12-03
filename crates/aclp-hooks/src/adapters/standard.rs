use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::adapters::command::{Canonical, HookSpec, claude_input, context_hook};
use crate::adapters::hook_spec::{HookAdapter, HookLayout, default_root, no_extra};
use crate::paths::HookEnv;
use crate::transcript::{claude_turn_usage, codex_turn_usage};
use crate::types::{HarnessId, HookOutput, Outcome, PlanOptions, Scope, Support};

const CLAUDE_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 15),
    HookSpec::matched("PreToolUse", "*", 5),
    HookSpec::matched("PostToolUse", "*", 5),
    HookSpec::matched("PostToolUseFailure", "*", 5),
    HookSpec::matched("PreCompact", "*", 5),
    HookSpec::plain("SubagentStart", 5),
    HookSpec::plain("SubagentStop", 10),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const CLAUDE_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PreCompact",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "SessionEnd",
];

const CODEX_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 15),
    HookSpec::matched("PreToolUse", "*", 5),
    HookSpec::matched("PostToolUse", "*", 5),
    HookSpec::plain("PreCompact", 5),
    HookSpec::plain("SubagentStart", 5),
    HookSpec::plain("SubagentStop", 10),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PreCompact",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "SessionEnd",
];

const GEMINI_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5_000),
    HookSpec::plain("BeforeAgent", 15_000),
    HookSpec::plain("BeforeTool", 5_000),
    HookSpec::plain("AfterTool", 5_000),
    HookSpec::plain("PreCompress", 5_000),
    HookSpec::plain("AfterAgent", 10_000),
    HookSpec::plain("SessionEnd", 5_000),
];

const GEMINI_EVENTS: &[&str] = &[
    "SessionStart",
    "BeforeAgent",
    "BeforeTool",
    "AfterTool",
    "PreCompress",
    "AfterAgent",
    "SessionEnd",
];

const DEVIN_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 15),
    HookSpec::plain("PreToolUse", 5),
    HookSpec::plain("PostToolUse", 5),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const DEVIN_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "SessionEnd",
];

const QWEN_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 15),
    HookSpec::plain("PreToolUse", 5),
    HookSpec::plain("PostToolUse", 5),
    HookSpec::plain("PostToolUseFailure", 5),
    HookSpec::plain("SubagentStart", 5),
    HookSpec::plain("SubagentStop", 10),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const QWEN_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "SessionEnd",
];

const DROID_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 15),
    HookSpec::plain("PreToolUse", 5),
    HookSpec::plain("PostToolUse", 5),
    HookSpec::plain("PreCompact", 5),
    HookSpec::plain("SubagentStop", 10),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const DROID_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PreCompact",
    "SubagentStop",
    "Stop",
    "SessionEnd",
];

const OPENHANDS_HOOKS: &[HookSpec] = &[
    HookSpec::plain("SessionStart", 5),
    HookSpec::plain("UserPromptSubmit", 15),
    HookSpec::matched("PreToolUse", "*", 5),
    HookSpec::matched("PostToolUse", "*", 5),
    HookSpec::plain("PreCompact", 5),
    HookSpec::plain("Stop", 10),
    HookSpec::plain("SessionEnd", 5),
];

const OPENHANDS_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PreCompact",
    "Stop",
    "SessionEnd",
];

fn render_standard(event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
    context_hook(
        event,
        "UserPromptSubmit",
        "UserPromptSubmit",
        Some("PreToolUse"),
        outcome,
    )
}

fn render_gemini(event: &str, outcome: &Outcome, _payload: Option<&Value>) -> HookOutput {
    context_hook(
        event,
        "BeforeAgent",
        "BeforeAgent",
        Some("BeforeTool"),
        outcome,
    )
}

fn gemini_handler(command: &str, timeout: u64) -> Value {
    json!({ "type": "command", "name": "aclp", "command": command, "timeout": timeout })
}

fn gemini_alias(event: &str) -> Option<Canonical> {
    match event {
        "SessionStart" => Some(Canonical::SessionStart),
        "BeforeAgent" => Some(Canonical::UserPromptSubmit),
        "BeforeTool" => Some(Canonical::PreToolUse),
        "AfterTool" => Some(Canonical::PostToolUse),
        "PreCompress" => Some(Canonical::PreCompact),
        "AfterAgent" => Some(Canonical::Stop),
        "SessionEnd" => Some(Canonical::SessionEnd),
        _ => None,
    }
}

fn scope_base<'a>(env: &'a HookEnv, opts: &PlanOptions) -> &'a Path {
    match opts.scope {
        Scope::Project => &env.cwd,
        Scope::User => &env.home,
    }
}

fn claude_home(env: &HookEnv) -> PathBuf {
    env.env_path("CLAUDE_CONFIG_DIR", env.home.join(".claude"))
}

fn codex_home(env: &HookEnv) -> PathBuf {
    env.env_path("CODEX_HOME", env.home.join(".codex"))
}

fn gemini_home(env: &HookEnv) -> PathBuf {
    env.env_path("GEMINI_CLI_HOME", env.home.join(".gemini"))
}

fn devin_home(env: &HookEnv) -> PathBuf {
    env.xdg_config_dir().join("devin")
}

fn claude_path(env: &HookEnv, opts: &PlanOptions) -> PathBuf {
    match opts.scope {
        Scope::Project => env.cwd.join(".claude").join("settings.json"),
        Scope::User => claude_home(env).join("settings.json"),
    }
}

fn codex_path(env: &HookEnv, opts: &PlanOptions) -> PathBuf {
    match opts.scope {
        Scope::Project => env.cwd.join(".codex").join("hooks.json"),
        Scope::User => codex_home(env).join("hooks.json"),
    }
}

fn gemini_path(env: &HookEnv, opts: &PlanOptions) -> PathBuf {
    match opts.scope {
        Scope::Project => env.cwd.join(".gemini").join("settings.json"),
        Scope::User => gemini_home(env).join("settings.json"),
    }
}

fn devin_path(env: &HookEnv, opts: &PlanOptions) -> PathBuf {
    match opts.scope {
        Scope::Project => env.cwd.join(".devin").join("config.json"),
        Scope::User => devin_home(env).join("config.json"),
    }
}

fn droid_path(env: &HookEnv, opts: &PlanOptions) -> PathBuf {
    let dir = scope_base(env, opts).join(".factory");
    let standalone = dir.join("hooks.json");
    if standalone.exists() {
        standalone
    } else {
        dir.join("settings.json")
    }
}

fn droid_root(_env: &HookEnv, path: &Path) -> Option<String> {
    (path.file_name().and_then(|n| n.to_str()) != Some("hooks.json")).then(|| "hooks".to_owned())
}

fn alias_in(event: &str, allowed: &[&str]) -> Option<Canonical> {
    allowed
        .contains(&event)
        .then(|| Canonical::parse(event))
        .flatten()
}

pub static CLAUDE_CODE: HookAdapter = HookAdapter {
    id: HarnessId::ClaudeCode,
    name: "Claude Code",
    support: Support::Lifecycle,
    events: CLAUDE_EVENTS,
    home: claude_home,
    path: claude_path,
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: CLAUDE_HOOKS,
    alias: |e| alias_in(e, CLAUDE_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: Some(claude_turn_usage),
    render_fn: render_standard,
    notes: &["Claude Code loads hooks at session start; restart running sessions."],
};

pub static CODEX: HookAdapter = HookAdapter {
    id: HarnessId::Codex,
    name: "Codex",
    support: Support::Lifecycle,
    events: CODEX_EVENTS,
    home: codex_home,
    path: codex_path,
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: CODEX_HOOKS,
    alias: |e| alias_in(e, CODEX_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: Some(codex_turn_usage),
    render_fn: render_standard,
    notes: &["Codex asks you to review and trust new hooks (/hooks) before they run."],
};

pub static GEMINI_CLI: HookAdapter = HookAdapter {
    id: HarnessId::GeminiCli,
    name: "Gemini CLI",
    support: Support::Lifecycle,
    events: GEMINI_EVENTS,
    home: gemini_home,
    path: gemini_path,
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: GEMINI_HOOKS,
    alias: gemini_alias,
    handler: Some(gemini_handler),
    extra: no_extra,
    normalize: claude_input,
    usage: None,
    render_fn: render_gemini,
    notes: &["Gemini CLI reads hooks at startup; restart it. Hook timeouts are in milliseconds."],
};

pub static DEVIN_CLI: HookAdapter = HookAdapter {
    id: HarnessId::DevinCli,
    name: "Devin CLI",
    support: Support::Lifecycle,
    events: DEVIN_EVENTS,
    home: devin_home,
    path: devin_path,
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: DEVIN_HOOKS,
    alias: |e| alias_in(e, DEVIN_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: None,
    render_fn: render_standard,
    notes: &[
        "Devin CLI also runs hooks from ~/.claude/settings.json unless read_config_from.claude is false; with both installed, servers receive each Devin event twice (once as claude-code).",
    ],
};

pub static QWEN_CODE: HookAdapter = HookAdapter {
    id: HarnessId::QwenCode,
    name: "Qwen Code",
    support: Support::Lifecycle,
    events: QWEN_EVENTS,
    home: |env| env.home.join(".qwen"),
    path: |env, opts| scope_base(env, opts).join(".qwen").join("settings.json"),
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: QWEN_HOOKS,
    alias: |e| alias_in(e, QWEN_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: None,
    render_fn: render_standard,
    notes: &["Qwen Code loads project hooks only in trusted folders; user hooks always load."],
};

pub static DROID: HookAdapter = HookAdapter {
    id: HarnessId::Droid,
    name: "Factory Droid",
    support: Support::Lifecycle,
    events: DROID_EVENTS,
    home: |env| env.home.join(".factory"),
    path: droid_path,
    root: droid_root,
    layout: HookLayout::Grouped,
    hooks: DROID_HOOKS,
    alias: |e| alias_in(e, DROID_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: None,
    render_fn: render_standard,
    notes: &[
        "Droid prefers hooks.json over the hooks key in settings.json; aclp writes to whichever one Droid reads.",
    ],
};

pub static OPENHANDS: HookAdapter = HookAdapter {
    id: HarnessId::Openhands,
    name: "OpenHands",
    support: Support::Lifecycle,
    events: OPENHANDS_EVENTS,
    home: |env| env.home.join(".openhands"),
    path: |env, opts| scope_base(env, opts).join(".openhands").join("hooks.json"),
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: OPENHANDS_HOOKS,
    alias: |e| alias_in(e, OPENHANDS_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: None,
    render_fn: render_standard,
    notes: &[
        "OpenHands loads Claude-Code-compatible hooks from ~/.openhands/hooks.json (user) or .openhands/hooks.json (project).",
    ],
};

pub static CONTINUE: HookAdapter = HookAdapter {
    id: HarnessId::Continue,
    name: "Continue",
    support: Support::Lifecycle,
    events: OPENHANDS_EVENTS,
    home: |env| env.home.join(".continue"),
    path: |env, opts| {
        scope_base(env, opts)
            .join(".continue")
            .join("settings.json")
    },
    root: default_root,
    layout: HookLayout::Grouped,
    hooks: OPENHANDS_HOOKS,
    alias: |e| alias_in(e, OPENHANDS_EVENTS),
    handler: None,
    extra: no_extra,
    normalize: claude_input,
    usage: None,
    render_fn: render_standard,
    notes: &[
        "Continue reads Claude-Code-compatible hooks from ~/.continue/settings.json (user) or .continue/settings.json (project).",
    ],
};
