#![allow(dead_code)]

use aclp_hooks::HarnessId;
use serde_json::{Value, json};

pub enum RenderExpectation {
    HookSpecific(&'static str),
    PluginContext,
    CopilotPrompt(&'static str),
    KiroPlain,
    AntigravitySystem,
    MoltisModify,
}

pub struct HarnessScenario {
    pub harness: HarnessId,
    pub prompt: Option<(&'static str, Value, &'static str)>,
    pub tool_done: (&'static str, Value, &'static str),
    pub assistant_reply: (&'static str, Value, &'static str),
    pub session_end: Option<(&'static str, Value)>,
    pub compaction: Option<(&'static str, Value)>,
    pub expected_render: Option<RenderExpectation>,
}

pub fn scenarios_for_all_24(cwd: &str) -> Vec<HarnessScenario> {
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
