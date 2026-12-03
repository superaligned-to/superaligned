use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aclp::events::{ContentBlock, ModelCompletion};
use aclp_hooks::adapters::command::{LIVE_LOOP_GUIDANCE, format_context};
use aclp_hooks::adapters::openclaw_hermes::openclaw_assistant_text;
use aclp_hooks::adapters::plugins::{
    amp_plugin_file, cline_plugin_file, hermes_python_module, openclaw_plugin_file,
    opencode_plugin_file, pi_extension_file,
};
use aclp_hooks::files::strip_jsonc;
use aclp_hooks::{
    ALL_HARNESSES, AclpEvent, ChangeAction, Edit, HarnessId, HookEnv, HookRuntime, Outcome,
    PlanOptions, Scope, Support, adapter_for, install, plan, status, uninstall,
};
use serde_json::{Map, Value, json};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aclp-all27-{prefix}-{}-{id}", std::process::id()));
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("failed creating temp dir: {err}");
        }
        Self(dir)
    }

    fn env(&self) -> HookEnv {
        let home = self.0.join("home");
        let cwd = home.join("repos").join("orbit");
        if let Err(err) = fs::create_dir_all(&cwd) {
            panic!("failed creating cwd: {err}");
        }
        HookEnv::with_paths(home, cwd)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        panic!("mkdir failed: {err}");
    }
    if let Err(err) = fs::write(path, content) {
        panic!("write failed: {err}");
    }
}

fn read_file(path: &Path) -> String {
    match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => panic!("read {} failed: {err}", path.display()),
    }
}

fn jsonc_wrap(json_obj: &Map<String, Value>) -> String {
    let line_comment = concat!("/", "/");
    let block_open = concat!("/", "*");
    let block_close = concat!("*", "/");
    let mut lines = vec![
        format!("{line_comment} user settings with comments"),
        "{".to_owned(),
    ];
    for (k, v) in json_obj {
        let encoded_k = serde_json::to_string(k).unwrap_or_default();
        let encoded_v = serde_json::to_string(v).unwrap_or_default();
        lines.push(format!("  {encoded_k}: {encoded_v},"));
    }
    lines.push(format!(
        "  {block_open} trailing comma preserved by jsonc stripper {block_close}"
    ));
    lines.push("}".to_owned());
    lines.push(String::new());
    lines.join("\n")
}

fn seed_with_jsonc(edit: &Edit) -> Option<String> {
    match edit {
        Edit::File(_) => None,
        Edit::Block(_) => Some("# user crushrc\nset theme dark\n".to_owned()),
        Edit::Toml(_) => Some(
            "# user codex config\nmodel = \"o3\"\n\n[mcp_servers.user_srv]\ncommand = \"my-mcp\"\n"
                .to_owned(),
        ),
        Edit::YamlList(_) => Some(
            "# user hermes config\nmodel: claude-sonnet-4\nplugins:\n  enabled:\n    - user-plugin\n"
                .to_owned(),
        ),
        Edit::Json(e) => {
            let mut leaf = Map::new();
            leaf.insert("user_entry".to_owned(), json!({ "command": "my-tool" }));
            let mut nested = Value::Object(leaf);
            for seg in e.section.split('.').rev().filter(|s| !s.is_empty()) {
                let mut parent = Map::new();
                parent.insert(seg.to_owned(), nested);
                nested = Value::Object(parent);
            }
            let mut doc = match nested {
                Value::Object(map) => map,
                _ => Map::new(),
            };
            doc.insert("userTheme".to_owned(), json!("solarized"));
            Some(jsonc_wrap(&doc))
        }
        Edit::Hooks(e) => {
            let first_event = e
                .entries
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| "Stop".to_owned());
            let grouped = e
                .entries
                .values()
                .next()
                .is_some_and(|list| list.iter().any(|v| v.get("hooks").is_some()));
            let foreign = if grouped {
                json!({ "hooks": [{ "type": "command", "command": "echo keep-me", "timeout": 1 }] })
            } else {
                json!({ "command": "echo keep-me" })
            };
            let mut hooks = Map::new();
            hooks.insert(first_event, Value::Array(vec![foreign]));
            let doc = match &e.root {
                None => hooks,
                Some(root) => {
                    let mut top = Map::new();
                    top.insert("userTheme".to_owned(), json!("solarized"));
                    for (k, v) in &e.extra {
                        top.insert(k.clone(), v.clone());
                    }
                    top.insert(root.clone(), Value::Object(hooks));
                    top
                }
            };
            Some(jsonc_wrap(&doc))
        }
    }
}

#[test]
fn all_27_harnesses_install_with_jsonc_reinstall_status_uninstall_and_dir_pruning() {
    assert_eq!(ALL_HARNESSES.len(), 27);
    let runtime = HookRuntime::superaligned("/usr/local/bin/superaligned");

    for harness in ALL_HARNESSES {
        for scope in [Scope::User, Scope::Project] {
            let tmp = TempDir::new("lifecycle");
            let env = tmp.env();
            let opts = PlanOptions {
                scope,
                runtime: runtime.clone(),
            };
            let p = plan(harness, &env, &opts);
            assert!(!p.edits.is_empty(), "{harness} ({scope:?}) plan empty");

            let mut seeded_paths = Vec::new();
            for edit in &p.edits {
                if let Some(content) = seed_with_jsonc(edit) {
                    write_file(edit.path(), &content);
                    seeded_paths.push((edit.path().to_path_buf(), edit.clone()));
                }
            }

            let before = match status(&p) {
                Ok(s) => s,
                Err(err) => panic!("{harness} ({scope:?}) status before failed: {err}"),
            };
            assert!(!before.installed, "{harness} ({scope:?}) before install");

            let first = match install(&p) {
                Ok(c) => c,
                Err(err) => panic!("{harness} ({scope:?}) install failed: {err}"),
            };
            assert!(
                first.iter().any(|c| c.action != ChangeAction::Unchanged),
                "{harness} ({scope:?}) install made no changes"
            );

            let second = match install(&p) {
                Ok(c) => c,
                Err(err) => panic!("{harness} ({scope:?}) reinstall failed: {err}"),
            };
            assert!(
                second.iter().all(|c| c.action == ChangeAction::Unchanged),
                "{harness} ({scope:?}) reinstall not idempotent: {second:?}"
            );

            let installed = match status(&p) {
                Ok(s) => s,
                Err(err) => panic!("{harness} ({scope:?}) status after failed: {err}"),
            };
            assert!(installed.installed, "{harness} ({scope:?}) not installed");
            assert!(!installed.partial, "{harness} ({scope:?}) partial");
            assert!(installed.missing.is_empty());

            let removed = match uninstall(&p) {
                Ok(c) => c,
                Err(err) => panic!("{harness} ({scope:?}) uninstall failed: {err}"),
            };
            assert!(
                removed.iter().any(|c| c.action == ChangeAction::Remove),
                "{harness} ({scope:?}) uninstall removed nothing"
            );

            let after = match status(&p) {
                Ok(s) => s,
                Err(err) => panic!("{harness} ({scope:?}) status after uninstall failed: {err}"),
            };
            assert!(!after.installed, "{harness} ({scope:?}) still installed");
            assert!(!after.partial);

            for (path, edit) in &seeded_paths {
                let text = read_file(path);
                match edit {
                    Edit::Hooks(_) => {
                        assert!(text.contains("echo keep-me"), "{harness} lost user hook");
                        assert!(text.contains("solarized"), "{harness} lost sibling key");
                    }
                    Edit::Json(_) => {
                        assert!(text.contains("user_entry"), "{harness} lost sibling json");
                        assert!(text.contains("solarized"), "{harness} lost sibling key");
                    }
                    Edit::Toml(_) => {
                        assert!(text.contains("user_srv"), "{harness} lost sibling toml");
                        assert!(!text.contains("[mcp_servers.aclp]"));
                    }
                    Edit::Block(_) => {
                        assert!(text.contains("set theme dark"), "{harness} lost block text");
                    }
                    Edit::YamlList(_) => {
                        assert!(text.contains("user-plugin"), "{harness} lost yaml sibling");
                        assert!(!text.contains("- aclp"));
                    }
                    Edit::File(_) => {}
                }
            }

            if matches!(
                harness,
                HarnessId::Openclaw | HarnessId::Hermes | HarnessId::Moltis | HarnessId::Goose
            ) {
                for edit in &p.edits {
                    if let Edit::File(f) = edit {
                        assert!(
                            !f.path.exists(),
                            "{harness} file {} still exists",
                            f.path.display()
                        );
                        if let Some(parent) = f.path.parent() {
                            assert!(
                                !parent.exists(),
                                "{harness} empty managed dir {} was not pruned",
                                parent.display()
                            );
                        }
                    }
                }
            }
        }
    }
}

enum RenderExpectation {
    HookSpecific(&'static str),
    PluginContext,
    CopilotPrompt(&'static str),
    KiroPlain,
    AntigravitySystem,
    MoltisModify,
}

struct HarnessScenario {
    harness: HarnessId,
    prompt: Option<(&'static str, Value, &'static str)>,
    tool_done: (&'static str, Value, &'static str),
    assistant_reply: (&'static str, Value, &'static str),
    session_end: Option<(&'static str, Value)>,
    compaction: Option<(&'static str, Value)>,
    expected_render: Option<RenderExpectation>,
}

fn scenarios_for_all_24(cwd: &str) -> Vec<HarnessScenario> {
    let std_prompt = |sid: &str| {
        (
            "UserPromptSubmit",
            json!({ "session_id": sid, "cwd": cwd, "prompt": "How is Orbit deployed?" }),
            "How is Orbit deployed?",
        )
    };
    let std_tool = |sid: &str| {
        (
            "PostToolUse",
            json!({
                "session_id": sid,
                "cwd": cwd,
                "tool_name": "Bash",
                "tool_use_id": "t-1",
                "tool_input": { "command": "cargo test" },
                "tool_response": "ok"
            }),
            "Bash",
        )
    };
    let std_stop = |sid: &str| {
        (
            "Stop",
            json!({
                "session_id": sid,
                "cwd": cwd,
                "last_assistant_message": "Orbit deploys via Coolify."
            }),
            "Orbit deploys via Coolify.",
        )
    };
    let std_end = |sid: &str| ("SessionEnd", json!({ "session_id": sid, "reason": "exit" }));
    let std_compact = |sid: &str| {
        (
            "PreCompact",
            json!({ "session_id": sid, "trigger": "auto" }),
        )
    };

    vec![
        HarnessScenario {
            harness: HarnessId::ClaudeCode,
            prompt: Some(std_prompt("cc-1")),
            tool_done: std_tool("cc-1"),
            assistant_reply: std_stop("cc-1"),
            session_end: Some(std_end("cc-1")),
            compaction: Some(std_compact("cc-1")),
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::Codex,
            prompt: Some(std_prompt("cx-1")),
            tool_done: std_tool("cx-1"),
            assistant_reply: std_stop("cx-1"),
            session_end: Some(std_end("cx-1")),
            compaction: Some(std_compact("cx-1")),
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::Opencode,
            prompt: Some((
                "prompt",
                json!({ "sessionID": "oc-1", "directory": cwd, "text": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "tool.after",
                json!({
                    "sessionID": "oc-1",
                    "id": "call-1",
                    "tool": "bash",
                    "input": { "cmd": "ls" },
                    "status": "completed",
                    "output": "README.md"
                }),
                "bash",
            ),
            assistant_reply: (
                "message.updated",
                json!({
                    "sessionID": "oc-1",
                    "role": "assistant",
                    "parts": [{ "type": "text", "text": "Orbit deploys via Coolify." }]
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(("session.deleted", json!({ "sessionID": "oc-1" }))),
            compaction: Some((
                "session.compacting",
                json!({ "sessionID": "oc-1", "reason": "threshold" }),
            )),
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::Pi,
            prompt: Some((
                "input",
                json!({ "sessionId": "pi-1", "cwd": cwd, "text": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "tool_result",
                json!({
                    "sessionId": "pi-1",
                    "toolName": "read",
                    "toolCallId": "tc-1",
                    "content": [{ "type": "text", "text": "ok" }]
                }),
                "read",
            ),
            assistant_reply: (
                "message_end",
                json!({
                    "sessionId": "pi-1",
                    "message": {
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "Orbit deploys via Coolify." }]
                    }
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(("session_shutdown", json!({ "sessionId": "pi-1" }))),
            compaction: Some((
                "session_before_compact",
                json!({ "sessionId": "pi-1", "reason": "threshold" }),
            )),
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::Omp,
            prompt: Some((
                "input",
                json!({ "sessionId": "omp-1", "cwd": cwd, "text": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "tool_result",
                json!({
                    "sessionId": "omp-1",
                    "toolName": "bash",
                    "toolCallId": "tc-2",
                    "content": [{ "type": "text", "text": "ok" }]
                }),
                "bash",
            ),
            assistant_reply: (
                "agent_end",
                json!({
                    "sessionId": "omp-1",
                    "messages": [
                        { "role": "user", "content": "How is Orbit deployed?" },
                        { "role": "assistant", "content": "Orbit deploys via Coolify." }
                    ]
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(("session_shutdown", json!({ "sessionId": "omp-1" }))),
            compaction: Some((
                "session_before_compact",
                json!({ "sessionId": "omp-1", "reason": "threshold" }),
            )),
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::Openclaw,
            prompt: Some((
                "before_prompt_build",
                json!({
                    "sessionId": "claw-1",
                    "workspaceDir": cwd,
                    "prompt": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "after_tool_call",
                json!({
                    "sessionId": "claw-1",
                    "toolName": "shell",
                    "toolCallId": "tc-3",
                    "params": { "cmd": "ls" },
                    "result": "ok"
                }),
                "shell",
            ),
            assistant_reply: (
                "llm_output",
                json!({
                    "sessionId": "claw-1",
                    "messages": [{
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": "Orbit deploys via Coolify." }]
                    }]
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some((
                "session_end",
                json!({ "sessionId": "claw-1", "reason": "completed" }),
            )),
            compaction: Some((
                "before_compaction",
                json!({ "sessionId": "claw-1", "reason": "threshold" }),
            )),
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::Hermes,
            prompt: Some((
                "pre_llm_call",
                json!({ "session_id": "hm-1", "cwd": cwd, "prompt": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "post_tool_call",
                json!({
                    "session_id": "hm-1",
                    "tool_name": "terminal",
                    "tool_input": { "cmd": "ls" },
                    "tool_response": "ok"
                }),
                "terminal",
            ),
            assistant_reply: (
                "post_llm_call",
                json!({
                    "session_id": "hm-1",
                    "response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some((
                "on_session_end",
                json!({ "session_id": "hm-1", "reason": "completed" }),
            )),
            compaction: None,
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::Cursor,
            prompt: Some((
                "beforeSubmitPrompt",
                json!({
                    "conversation_id": "cur-1",
                    "workspace_roots": [cwd],
                    "prompt": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "postToolUse",
                json!({
                    "conversation_id": "cur-1",
                    "tool_name": "Shell",
                    "tool_use_id": "u-1",
                    "tool_input": { "cmd": "ls" },
                    "tool_output": "ok"
                }),
                "Shell",
            ),
            assistant_reply: (
                "afterAgentResponse",
                json!({
                    "conversation_id": "cur-1",
                    "text": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some((
                "sessionEnd",
                json!({ "conversation_id": "cur-1", "reason": "closed" }),
            )),
            compaction: Some((
                "preCompact",
                json!({ "conversation_id": "cur-1", "trigger": "auto" }),
            )),
            expected_render: None,
        },
        HarnessScenario {
            harness: HarnessId::GeminiCli,
            prompt: Some((
                "BeforeAgent",
                json!({ "session_id": "gem-1", "cwd": cwd, "prompt": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "AfterTool",
                json!({
                    "session_id": "gem-1",
                    "tool_name": "read_file",
                    "tool_input": { "path": "a.rs" },
                    "tool_response": "fn main() {}"
                }),
                "read_file",
            ),
            assistant_reply: (
                "AfterAgent",
                json!({
                    "session_id": "gem-1",
                    "prompt_response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(std_end("gem-1")),
            compaction: Some((
                "PreCompress",
                json!({ "session_id": "gem-1", "trigger": "auto" }),
            )),
            expected_render: Some(RenderExpectation::HookSpecific("BeforeAgent")),
        },
        HarnessScenario {
            harness: HarnessId::CopilotCli,
            prompt: Some((
                "userPromptTransformed",
                json!({
                    "sessionId": "cop-1",
                    "cwd": cwd,
                    "prompt": "How is Orbit deployed?",
                    "transformedPrompt": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "postToolUse",
                json!({
                    "sessionId": "cop-1",
                    "toolName": "bash",
                    "toolArgs": "{\"command\":\"ls\"}",
                    "toolResult": { "resultType": "success", "textResultForLlm": "ok" }
                }),
                "bash",
            ),
            assistant_reply: (
                "agentStop",
                json!({
                    "sessionId": "cop-1",
                    "stopReason": "end_turn",
                    "assistant_response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some((
                "sessionEnd",
                json!({ "sessionId": "cop-1", "reason": "exit" }),
            )),
            compaction: None,
            expected_render: Some(RenderExpectation::CopilotPrompt("How is Orbit deployed?")),
        },
        HarnessScenario {
            harness: HarnessId::KiroCli,
            prompt: Some((
                "PromptSubmit",
                json!({ "session_id": "kr-1", "cwd": cwd, "prompt": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "PostToolUse",
                json!({
                    "session_id": "kr-1",
                    "tool_name": "fs_write",
                    "tool_input": { "path": "a.md" },
                    "tool_response": { "ok": true }
                }),
                "fs_write",
            ),
            assistant_reply: (
                "AgentStop",
                json!({
                    "session_id": "kr-1",
                    "assistant_message": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(std_end("kr-1")),
            compaction: None,
            expected_render: Some(RenderExpectation::KiroPlain),
        },
        HarnessScenario {
            harness: HarnessId::Amp,
            prompt: Some((
                "agent.start",
                json!({ "threadId": "amp-1", "cwd": cwd, "message": "How is Orbit deployed?" }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "tool.result",
                json!({
                    "threadId": "amp-1",
                    "tool": "Bash",
                    "toolUseID": "tu-1",
                    "status": "ok",
                    "output": "done"
                }),
                "Bash",
            ),
            assistant_reply: (
                "agent.end",
                json!({
                    "threadId": "amp-1",
                    "output": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(("session.end", json!({ "threadId": "amp-1" }))),
            compaction: None,
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::ClineCli,
            prompt: Some((
                "prompt",
                json!({
                    "sessionId": "cl-1",
                    "workingDirectory": cwd,
                    "prompt": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "tool.after",
                json!({
                    "sessionId": "cl-1",
                    "toolName": "read_file",
                    "toolCallId": "tc-1",
                    "output": "ok"
                }),
                "read_file",
            ),
            assistant_reply: (
                "run.after",
                json!({
                    "sessionId": "cl-1",
                    "response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(("session.end", json!({ "sessionId": "cl-1" }))),
            compaction: Some((
                "context.compact",
                json!({ "sessionId": "cl-1", "reason": "threshold" }),
            )),
            expected_render: Some(RenderExpectation::PluginContext),
        },
        HarnessScenario {
            harness: HarnessId::DevinCli,
            prompt: Some(std_prompt("dv-1")),
            tool_done: std_tool("dv-1"),
            assistant_reply: std_stop("dv-1"),
            session_end: Some(std_end("dv-1")),
            compaction: None,
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::QwenCode,
            prompt: Some(std_prompt("qw-1")),
            tool_done: std_tool("qw-1"),
            assistant_reply: std_stop("qw-1"),
            session_end: Some(std_end("qw-1")),
            compaction: None,
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::Droid,
            prompt: Some(std_prompt("dr-1")),
            tool_done: std_tool("dr-1"),
            assistant_reply: std_stop("dr-1"),
            session_end: Some(std_end("dr-1")),
            compaction: Some(std_compact("dr-1")),
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::Antigravity,
            prompt: Some((
                "PreInvocation",
                json!({
                    "conversationId": "ag-1",
                    "workingDirectory": cwd,
                    "lastUserInput": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "PostToolUse",
                json!({
                    "conversationId": "ag-1",
                    "toolCall": { "id": "tc-1", "name": "run_command", "args": { "cmd": "ls" } },
                    "toolOutput": "ok"
                }),
                "run_command",
            ),
            assistant_reply: (
                "Stop",
                json!({
                    "conversationId": "ag-1",
                    "terminationReason": "NO_TOOL_CALL",
                    "final_response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: None,
            compaction: None,
            expected_render: Some(RenderExpectation::AntigravitySystem),
        },
        HarnessScenario {
            harness: HarnessId::Openhands,
            prompt: Some(std_prompt("oh-1")),
            tool_done: std_tool("oh-1"),
            assistant_reply: std_stop("oh-1"),
            session_end: Some(std_end("oh-1")),
            compaction: Some(std_compact("oh-1")),
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::Moltis,
            prompt: Some((
                "BeforeLLMCall",
                json!({
                    "event": "BeforeLLMCall",
                    "session_key": "ml-1",
                    "working_directory": cwd,
                    "messages": [{ "role": "user", "content": "How is Orbit deployed?" }]
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "AfterToolCall",
                json!({
                    "event": "AfterToolCall",
                    "session_key": "ml-1",
                    "tool_name": "exec",
                    "tool_call_id": "tc-1",
                    "success": true,
                    "result": "ok"
                }),
                "exec",
            ),
            assistant_reply: (
                "AfterAgentEnd",
                json!({
                    "event": "AfterAgentEnd",
                    "session_key": "ml-1",
                    "assistant_response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: None,
            compaction: Some((
                "BeforeCompaction",
                json!({ "event": "BeforeCompaction", "session_key": "ml-1", "trigger": "auto" }),
            )),
            expected_render: Some(RenderExpectation::MoltisModify),
        },
        HarnessScenario {
            harness: HarnessId::Continue,
            prompt: Some(std_prompt("cn-1")),
            tool_done: std_tool("cn-1"),
            assistant_reply: std_stop("cn-1"),
            session_end: Some(std_end("cn-1")),
            compaction: Some(std_compact("cn-1")),
            expected_render: Some(RenderExpectation::HookSpecific("UserPromptSubmit")),
        },
        HarnessScenario {
            harness: HarnessId::Auggie,
            prompt: Some((
                "PromptSubmit",
                json!({
                    "conversation_id": "au-1",
                    "workspace_roots": [cwd],
                    "user_prompt": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "PostToolUse",
                json!({
                    "conversation_id": "au-1",
                    "tool_name": "view",
                    "tool_input": { "path": "a.rs" },
                    "tool_output": "ok"
                }),
                "view",
            ),
            assistant_reply: (
                "Stop",
                json!({
                    "conversation_id": "au-1",
                    "assistant_response": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some((
                "SessionEnd",
                json!({ "conversation_id": "au-1", "reason": "exit" }),
            )),
            compaction: None,
            expected_render: None,
        },
        HarnessScenario {
            harness: HarnessId::Goose,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "go-1",
                    "working_dir": cwd,
                    "prompt": "How is Orbit deployed?"
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "PostToolUse",
                json!({
                    "session_id": "go-1",
                    "tool_name": "developer__shell",
                    "tool_input": { "command": "ls" },
                    "tool_response": "ok"
                }),
                "developer__shell",
            ),
            assistant_reply: (
                "Stop",
                json!({
                    "session_id": "go-1",
                    "last_assistant_message": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(std_end("go-1")),
            compaction: None,
            expected_render: None,
        },
        HarnessScenario {
            harness: HarnessId::Windsurf,
            prompt: Some((
                "pre_user_prompt",
                json!({
                    "trajectory_id": "ws-1",
                    "tool_info": { "user_prompt": "How is Orbit deployed?", "cwd": cwd }
                }),
                "How is Orbit deployed?",
            )),
            tool_done: (
                "post_run_command",
                json!({
                    "trajectory_id": "ws-1",
                    "execution_id": "ex-1",
                    "tool_info": { "command_line": "cargo test", "cwd": cwd, "output": "ok" }
                }),
                "run_command",
            ),
            assistant_reply: (
                "post_cascade_response",
                json!({
                    "trajectory_id": "ws-1",
                    "execution_id": "ex-2",
                    "tool_info": { "response": "Orbit deploys via Coolify." }
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: None,
            compaction: None,
            expected_render: None,
        },
        HarnessScenario {
            harness: HarnessId::Crush,
            prompt: None,
            tool_done: (
                "PostToolUse",
                json!({
                    "session_id": "cr-1",
                    "cwd": cwd,
                    "tool_name": "bash",
                    "tool_input": { "command": "ls" },
                    "tool_response": "ok"
                }),
                "bash",
            ),
            assistant_reply: (
                "TurnEnd",
                json!({
                    "session_id": "cr-1",
                    "cwd": cwd,
                    "last_assistant_message": "Orbit deploys via Coolify."
                }),
                "Orbit deploys via Coolify.",
            ),
            session_end: Some(std_end("cr-1")),
            compaction: None,
            expected_render: None,
        },
    ]
}

#[test]
fn all_24_lifecycle_and_observe_harnesses_and_3_mcp_hosts_map_and_render() {
    let cwd = "/Users/alice/repos/orbit";
    let env = HookEnv::with_paths("/Users/alice", cwd);
    let scenarios = scenarios_for_all_24(cwd);
    assert_eq!(scenarios.len(), 24);

    let outcome = Outcome {
        context: vec!["Recalled: use Postgres 18.".to_owned()],
        blocked: None,
    };
    let expected_framed = format_context(&outcome);
    assert_eq!(
        expected_framed,
        format!(
            "<superaligned-memory>\n- Recalled: use Postgres 18.\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
        )
    );

    let mut covered_non_mcp = 0usize;
    let mut covered_mcp = 0usize;

    for harness in ALL_HARNESSES {
        let adapter = adapter_for(harness);
        if adapter.support() == Support::Mcp {
            covered_mcp += 1;
            let init_msgs =
                adapter.map_event("initialize", &json!({ "session_id": "mcp-1" }), Some(&env));
            assert_eq!(init_msgs.len(), 1, "{harness} initialize");
            assert_eq!(init_msgs[0].method(), "session.started");

            let ctx_msgs = adapter.map_event(
                "context",
                &json!({ "session_id": "mcp-1", "prompt": "Check deploy" }),
                Some(&env),
            );
            assert_eq!(ctx_msgs.len(), 1, "{harness} context");
            match &ctx_msgs[0].event {
                AclpEvent::InputSubmitted(p) => {
                    assert_eq!(
                        p.structured_content,
                        Some(json!({ "cwd": cwd, "repo": "orbit" })),
                        "{harness} structured_content"
                    );
                }
                other => panic!("{harness} expected InputSubmitted, got {other:?}"),
            }

            let end_msgs =
                adapter.map_event("shutdown", &json!({ "session_id": "mcp-1" }), Some(&env));
            assert_eq!(end_msgs.len(), 1, "{harness} shutdown");
            assert_eq!(end_msgs[0].method(), "session.ended");
            continue;
        }

        covered_non_mcp += 1;
        let Some(sc) = scenarios.iter().find(|s| s.harness == harness) else {
            panic!("missing scenario for {harness}");
        };

        if let Some((event, payload, expected_prompt)) = &sc.prompt {
            let msgs = adapter.map_event(event, payload, Some(&env));
            let input_msg = msgs
                .iter()
                .find(|m| matches!(m.event, AclpEvent::InputSubmitted(_)));
            let Some(msg) = input_msg else {
                panic!("{harness} {event} did not emit InputSubmitted");
            };
            assert_eq!(
                msg.guarded,
                adapter.support() == Support::Lifecycle,
                "{harness} guarded flag mismatch"
            );
            match &msg.event {
                AclpEvent::InputSubmitted(p) => {
                    assert_eq!(
                        p.content,
                        vec![ContentBlock::Text {
                            text: (*expected_prompt).to_owned()
                        }],
                        "{harness} prompt text mismatch"
                    );
                    let sc_obj = p.structured_content.as_ref().and_then(Value::as_object);
                    assert_eq!(
                        sc_obj.and_then(|o| o.get("cwd")).and_then(Value::as_str),
                        Some(cwd),
                        "{harness} missing cwd in structured_content: {:?}",
                        p.structured_content
                    );
                    assert_eq!(
                        sc_obj.and_then(|o| o.get("repo")).and_then(Value::as_str),
                        Some("orbit"),
                        "{harness} missing repo in structured_content: {:?}",
                        p.structured_content
                    );
                }
                _ => panic!("expected InputSubmitted"),
            }

            let rendered = adapter.render(event, &outcome, Some(payload));
            assert_eq!(rendered.exit_code, 0, "{harness} render exit code");
            if adapter.support() == Support::Lifecycle {
                let stdout = rendered.stdout.unwrap_or_default();
                let Some(expectation) = &sc.expected_render else {
                    panic!("{harness} missing RenderExpectation");
                };
                match expectation {
                    RenderExpectation::HookSpecific(hook_event) => {
                        let parsed: Value = match serde_json::from_str(&stdout) {
                            Ok(v) => v,
                            Err(err) => panic!("{harness} invalid stdout JSON: {err}"),
                        };
                        assert_eq!(
                            parsed,
                            json!({
                                "hookSpecificOutput": {
                                    "hookEventName": hook_event,
                                    "additionalContext": expected_framed,
                                }
                            }),
                            "{harness} HookSpecific render mismatch"
                        );
                    }
                    RenderExpectation::PluginContext => {
                        let parsed: Value = match serde_json::from_str(&stdout) {
                            Ok(v) => v,
                            Err(err) => panic!("{harness} invalid stdout JSON: {err}"),
                        };
                        assert_eq!(
                            parsed,
                            json!({ "context": expected_framed }),
                            "{harness} PluginContext render mismatch"
                        );
                    }
                    RenderExpectation::CopilotPrompt(orig) => {
                        let parsed: Value = match serde_json::from_str(&stdout) {
                            Ok(v) => v,
                            Err(err) => panic!("{harness} invalid stdout JSON: {err}"),
                        };
                        assert_eq!(
                            parsed,
                            json!({
                                "modifiedTransformedPrompt": format!("{expected_framed}\n\n{orig}")
                            }),
                            "{harness} CopilotPrompt render mismatch"
                        );
                    }
                    RenderExpectation::KiroPlain => {
                        assert_eq!(
                            stdout,
                            format!("{expected_framed}\n"),
                            "{harness} KiroPlain render mismatch"
                        );
                    }
                    RenderExpectation::AntigravitySystem => {
                        let parsed: Value = match serde_json::from_str(&stdout) {
                            Ok(v) => v,
                            Err(err) => panic!("{harness} invalid stdout JSON: {err}"),
                        };
                        assert_eq!(
                            parsed,
                            json!({
                                "injectSteps": [{
                                    "systemMessage": {
                                        "systemMessage": expected_framed,
                                    }
                                }]
                            }),
                            "{harness} AntigravitySystem render mismatch"
                        );
                    }
                    RenderExpectation::MoltisModify => {
                        let parsed: Value = match serde_json::from_str(&stdout) {
                            Ok(v) => v,
                            Err(err) => panic!("{harness} invalid stdout JSON: {err}"),
                        };
                        assert_eq!(
                            parsed["action"],
                            json!("modify"),
                            "{harness} MoltisModify action mismatch"
                        );
                        assert_eq!(
                            parsed["data"]["messages"][0],
                            json!({ "role": "system", "content": expected_framed }),
                            "{harness} MoltisModify system message mismatch"
                        );
                    }
                }
            } else {
                assert!(
                    !rendered
                        .stdout
                        .unwrap_or_default()
                        .contains("Recalled: use Postgres 18."),
                    "{harness} observe-only harness must not inject context"
                );
            }
        } else {
            assert_eq!(harness, HarnessId::Crush);
        }

        let (tool_ev, tool_payload, expected_tool) = &sc.tool_done;
        let tool_msgs = adapter.map_event(tool_ev, tool_payload, Some(&env));
        let tool_finished = tool_msgs.iter().find_map(|m| match &m.event {
            AclpEvent::ToolFinished(p) => Some(p),
            _ => None,
        });
        let Some(tf) = tool_finished else {
            panic!("{harness} {tool_ev} did not emit ToolFinished");
        };
        assert_eq!(tf.call.name, *expected_tool, "{harness} tool name");

        let (reply_ev, reply_payload, expected_reply) = &sc.assistant_reply;
        let reply_msgs = adapter.map_event(reply_ev, reply_payload, Some(&env));
        let reply_text = reply_msgs.iter().find_map(|m| match &m.event {
            AclpEvent::ModelFinished(p) => match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => {
                    out.content.iter().find_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                }
                _ => None,
            },
            _ => None,
        });
        assert_eq!(
            reply_text,
            Some(*expected_reply),
            "{harness} {reply_ev} did not emit ModelFinished with assistant text"
        );

        if let Some((end_ev, end_payload)) = &sc.session_end {
            let end_msgs = adapter.map_event(end_ev, end_payload, Some(&env));
            assert!(
                end_msgs
                    .iter()
                    .any(|m| matches!(m.event, AclpEvent::SessionEnded(_))),
                "{harness} {end_ev} did not emit SessionEnded"
            );
        } else {
            assert!(
                matches!(
                    harness,
                    HarnessId::Antigravity | HarnessId::Moltis | HarnessId::Windsurf
                ),
                "{harness} unexpectedly omitted session_end"
            );
        }

        if let Some((cmp_ev, cmp_payload)) = &sc.compaction {
            let cmp_msgs = adapter.map_event(cmp_ev, cmp_payload, Some(&env));
            assert!(
                cmp_msgs
                    .iter()
                    .any(|m| matches!(m.event, AclpEvent::ContextCompactionRequested(_))),
                "{harness} {cmp_ev} did not emit ContextCompactionRequested"
            );
        }
    }

    assert_eq!(covered_non_mcp, 24);
    assert_eq!(covered_mcp, 3);
}

#[test]
fn claude_and_codex_extract_assistant_text_from_jsonl_transcripts_on_stop() {
    let tmp = TempDir::new("transcripts");

    let claude_path = tmp.0.join("claude.jsonl");
    write_file(
        &claude_path,
        concat!(
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Old question\"}}\n",
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m0\",\"role\":\"assistant\",\"content\":\"Old answer\"}}\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"New question\"}]}}\n",
            "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"model\":\"claude-opus-4\",\"content\":[{\"type\":\"text\",\"text\":\"Final Claude reply.\"}],\"usage\":{\"input_tokens\":10,\"output_tokens\":20}}}\n"
        ),
    );
    let claude_msgs = adapter_for(HarnessId::ClaudeCode).map_event(
        "Stop",
        &json!({
            "session_id": "cc-tx",
            "transcript_path": claude_path.to_string_lossy()
        }),
        None,
    );
    let claude_reply = claude_msgs.iter().find_map(|m| match &m.event {
        AclpEvent::ModelFinished(p) => match &p.outcome {
            ModelCompletion::Succeeded { output: Some(out) } => out.content.first(),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(
        claude_reply,
        Some(&ContentBlock::Text {
            text: "Final Claude reply.".to_owned()
        })
    );

    let codex_path = tmp.0.join("codex.jsonl");
    write_file(
        &codex_path,
        concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5\"}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Old\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Stale\"}]}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"Current\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Final Codex reply.\"}]}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"last_token_usage\":{\"input_tokens\":50,\"cached_input_tokens\":10,\"output_tokens\":25}}}}\n"
        ),
    );
    let codex_msgs = adapter_for(HarnessId::Codex).map_event(
        "Stop",
        &json!({
            "session_id": "cx-tx",
            "transcript_path": codex_path.to_string_lossy()
        }),
        None,
    );
    let codex_reply = codex_msgs.iter().find_map(|m| match &m.event {
        AclpEvent::ModelFinished(p) => match &p.outcome {
            ModelCompletion::Succeeded { output: Some(out) } => out.content.first(),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(
        codex_reply,
        Some(&ContentBlock::Text {
            text: "Final Codex reply.".to_owned()
        })
    );
}

#[test]
fn harness_specific_fixes_jsonc_and_hermes_yaml_edge_cases_work() {
    let line_comment = concat!("/", "/");
    let block_open = concat!("/", "*");
    let block_close = concat!("*", "/");
    let sample_jsonc = format!(
        "{line_comment} top comment\n{{\n  \"url\": \"https:{line_comment}example.com/{block_open}keep{block_close}\",\n  {block_open} block\n     comment {block_close}\n  \"items\": [1, 2,],\n}}\n"
    );
    let stripped = strip_jsonc(&sample_jsonc);
    let parsed: Value = match serde_json::from_str(&stripped) {
        Ok(v) => v,
        Err(err) => panic!("strip_jsonc produced invalid JSON: {err}\n{stripped}"),
    };
    assert_eq!(
        parsed["url"],
        json!(format!(
            "https:{line_comment}example.com/{block_open}keep{block_close}"
        ))
    );
    assert_eq!(parsed["items"], json!([1, 2]));

    let tmp = TempDir::new("specifics");
    let env = tmp.env();

    let gemini_plan = plan(HarnessId::GeminiCli, &env, &PlanOptions::default());
    match &gemini_plan.edits[0] {
        Edit::Hooks(h) => {
            assert_eq!(h.entries["BeforeTool"][0]["matcher"], json!("*"));
            assert_eq!(h.entries["AfterTool"][0]["matcher"], json!("*"));
        }
        other => panic!("expected Gemini HooksEdit, got {other:?}"),
    }

    let copilot = adapter_for(HarnessId::CopilotCli);
    let cop_submitted = copilot.map_event(
        "userPromptSubmitted",
        &json!({ "sessionId": "cp-2", "transformedPrompt": "Deploy now" }),
        Some(&env),
    );
    assert_eq!(cop_submitted.len(), 1);
    assert_eq!(cop_submitted[0].method(), "input.submitted");
    let cop_outcome = Outcome {
        context: vec!["Memory note".to_owned()],
        blocked: None,
    };
    let cop_rendered = copilot.render(
        "userPromptTransformed",
        &cop_outcome,
        Some(&json!({ "prompt": "Keep original prompt" })),
    );
    let cop_parsed: Value = match serde_json::from_str(&cop_rendered.stdout.unwrap_or_default()) {
        Ok(v) => v,
        Err(err) => panic!("invalid copilot stdout JSON: {err}"),
    };
    assert_eq!(
        cop_parsed,
        json!({
            "modifiedTransformedPrompt": format!(
                "{}\n\nKeep original prompt",
                format_context(&cop_outcome)
            )
        })
    );

    let kiro = adapter_for(HarnessId::KiroCli);
    let kiro_env = env.clone().with_var("USER_PROMPT", "Env prompt only");
    let kiro_msgs = kiro.map_event("UserPromptSubmit", &json!({}), Some(&kiro_env));
    assert_eq!(kiro_msgs.len(), 1);
    match &kiro_msgs[0].event {
        AclpEvent::InputSubmitted(p) => {
            assert_eq!(p.session_id, "kiro-session");
            assert_eq!(
                p.content,
                vec![ContentBlock::Text {
                    text: "Env prompt only".to_owned()
                }]
            );
        }
        other => panic!("expected Kiro InputSubmitted, got {other:?}"),
    }
    let kiro_stop = kiro.map_event(
        "Stop",
        &json!({ "session_id": "kr-2", "response": "Kiro done." }),
        Some(&env),
    );
    assert_eq!(kiro_stop.len(), 2);
    assert_eq!(kiro_stop[1].method(), "model.finished");

    let windsurf = adapter_for(HarnessId::Windsurf);
    for (ev, expected_tool) in [
        ("pre_run_command", "run_command"),
        ("post_run_command", "run_command"),
        ("pre_write_code", "write_code"),
        ("post_write_code", "write_code"),
    ] {
        let msgs = windsurf.map_event(
            ev,
            &json!({ "trajectory_id": "w-9", "tool_info": { "file": "a.rs" } }),
            Some(&env),
        );
        assert_eq!(msgs.len(), 1, "windsurf {ev}");
        match &msgs[0].event {
            AclpEvent::ToolRequested(p) => assert_eq!(p.call.name, expected_tool),
            AclpEvent::ToolFinished(p) => assert_eq!(p.call.name, expected_tool),
            other => panic!("unexpected windsurf event {other:?}"),
        }
    }

    let ag = adapter_for(HarnessId::Antigravity);
    let ag_tool = ag.map_event(
        "PostToolUse",
        &json!({
            "conversationId": "ag-9",
            "toolName": "run_command",
            "toolOutput": "build succeeded"
        }),
        Some(&env),
    );
    let ag_val = match ag_tool[0].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    assert_eq!(
        ag_val["outcome"]["output"]["content"][0]["text"],
        json!("build succeeded")
    );

    assert_eq!(
        openclaw_assistant_text(&json!({
            "messages": [{ "role": "assistant", "text": "Direct msg.text reply" }]
        }))
        .as_deref(),
        Some("Direct msg.text reply")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({
            "messages": [{ "role": "assistant", "content": [{ "type": "output_text", "text": "Output block reply" }] }]
        }))
        .as_deref(),
        Some("Output block reply")
    );

    let rt = HookRuntime::superaligned("/usr/local/bin/superaligned");
    let pi_js = pi_extension_file(&rt, HarnessId::Pi);
    assert!(pi_js.contains("ctx?.cwd"));
    assert!(pi_js.contains("reply?.blocked"));

    let oc_js = opencode_plugin_file(&rt);
    assert!(oc_js.contains("message.updated"));
    assert!(oc_js.contains("session.deleted"));
    assert!(oc_js.contains("ctx?.directory ?? process.cwd()"));

    let amp_js = amp_plugin_file(&rt);
    assert!(amp_js.contains("process.cwd()"));
    assert!(amp_js.contains("ACLP blocked this prompt"));
    assert!(amp_js.contains("ACLP blocked this tool"));

    let cline_js = cline_plugin_file(&rt);
    assert!(cline_js.contains("ctx?.workingDirectory"));
    assert!(cline_js.contains("Array.isArray(content)"));
    assert!(cline_js.contains("ctx?.result?.messages"));
    assert!(cline_js.contains("ACLP blocked this prompt"));
    assert!(cline_js.contains("ACLP blocked this tool"));

    let claw_js = openclaw_plugin_file(&rt);
    assert!(claw_js.contains("if (name === \"before_prompt_build\")"));
    assert!(claw_js.contains("blockReason: reply.blocked"));

    let hermes_py = hermes_python_module(&rt);
    assert!(hermes_py.contains("os.getcwd()"));
    assert!(hermes_py.contains("_extract_prompt"));
    assert!(hermes_py.contains("assistant_message"));

    let hermes_cfg = env.home.join(".hermes").join("config.yaml");
    write_file(
        &hermes_cfg,
        "# hermes flow list\nmodel: claude-sonnet-4\nplugins:\n  enabled: [alpha]\n",
    );
    let hermes_plan = plan(HarnessId::Hermes, &env, &PlanOptions::default());
    if let Err(err) = install(&hermes_plan) {
        panic!("hermes flow install failed: {err}");
    }
    let after_flow = read_file(&hermes_cfg);
    assert!(after_flow.contains("enabled: [alpha, aclp]"));
    if let Err(err) = uninstall(&hermes_plan) {
        panic!("hermes flow uninstall failed: {err}");
    }
    assert_eq!(
        read_file(&hermes_cfg),
        "# hermes flow list\nmodel: claude-sonnet-4\nplugins:\n  enabled: [alpha]\n"
    );

    let claw_plan = plan(HarnessId::Openclaw, &env, &PlanOptions::default());
    if let Err(err) = install(&claw_plan) {
        panic!("openclaw install failed: {err}");
    }
    let extra_file = env
        .home
        .join(".openclaw")
        .join("extensions")
        .join("aclp")
        .join("user-note.txt");
    write_file(&extra_file, "keep me\n");
    if let Err(err) = uninstall(&claw_plan) {
        panic!("openclaw uninstall failed: {err}");
    }
    assert!(
        extra_file.exists(),
        "non-empty managed dir must not be deleted"
    );
}
