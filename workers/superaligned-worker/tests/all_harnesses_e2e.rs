#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp_hooks::{ALL_HARNESSES, HarnessId, Support, adapter_for};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{DEFAULT_LISTEN_ADDRESS, InferenceProvider, WorkerConfig};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

fn record(calls: &Calls, path: String, body: Value) {
    if let Ok(mut guard) = calls.lock() {
        guard.push((path, body));
    }
}

fn seen(calls: &Calls, exact_path: &str) -> Vec<Value> {
    calls
        .lock()
        .map(|guard| {
            guard
                .iter()
                .filter(|(p, _)| p == exact_path)
                .map(|(_, b)| b.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn writes_for_graph(calls: &Calls, graph: &str) -> Vec<Value> {
    let path = format!("/v1/graphs/{graph}/apply");
    seen(calls, &path)
        .iter()
        .flat_map(|b| b["operations"].as_array().cloned().unwrap_or_default())
        .filter(|op| op["op"] == "write")
        .collect()
}

async fn mock_engine() -> (String, Calls) {
    let calls: Calls = Arc::default();
    let router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/recalls"), b);
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": [{
                            "id": format!("mem-{g}"),
                            "content": format!("Graph {g}: deploy behind copper gateway.")
                        }]
                    }))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/apply",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/apply"), b);
                    Json(json!({"revision": 2, "idempotent_replay": false, "results": []}))
                },
            ),
        )
        .with_state(Arc::clone(&calls));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("engine addr: {e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), calls)
}

fn tmp_dir() -> PathBuf {
    std::env::temp_dir().join(format!(
        "superaligned-worker-all-harnesses-{}",
        uuid::Uuid::new_v4().simple()
    ))
}

async fn until(f: impl Fn() -> bool) -> bool {
    for _ in 0..250 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

fn check_hook_specific_context(body: &Value, expected: &str) -> bool {
    body["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .is_some_and(|s| s.contains(expected))
}

fn check_plain_context(body: &Value, expected: &str) -> bool {
    body["context"]
        .as_str()
        .is_some_and(|s| s.contains(expected))
}

fn check_copilot_context(body: &Value, expected: &str) -> bool {
    body["modifiedTransformedPrompt"]
        .as_str()
        .is_some_and(|s| s.contains(expected))
}

fn check_antigravity_context(body: &Value, expected: &str) -> bool {
    body["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .is_some_and(|s| s.contains(expected))
}

fn check_moltis_context(body: &Value, expected: &str) -> bool {
    body["action"] == "modify"
        && body["data"]["messages"][0]["content"]
            .as_str()
            .is_some_and(|s| s.contains(expected))
}

fn check_cursor_continue(body: &Value, _expected: &str) -> bool {
    body == &json!({"continue": true})
}

struct HarnessCase {
    id: HarnessId,
    graph: &'static str,
    workspace_path: &'static str,
    workspace_name: &'static str,
    session_id: &'static str,
    session_start: Option<(&'static str, Value)>,
    prompt: Option<(&'static str, Value, &'static str)>,
    prompt_check: Option<fn(&Value, &str) -> bool>,
    tools: Vec<(&'static str, Value)>,
    expected_tools: Vec<&'static str>,
    replies: Vec<(&'static str, Value)>,
    expected_reply: &'static str,
    end_event: Option<(&'static str, Value)>,
}

fn harness_cases() -> Vec<HarnessCase> {
    vec![
        HarnessCase {
            id: HarnessId::ClaudeCode,
            graph: "g_claude_code",
            workspace_path: "/work/claude-code",
            workspace_name: "claude-code",
            session_id: "s-claude-code",
            session_start: Some((
                "SessionStart",
                json!({"session_id": "s-claude-code", "cwd": "/work/claude-code"}),
            )),
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-claude-code",
                    "prompt": "Where does claude-code deploy?",
                    "cwd": "/work/claude-code"
                }),
                "Where does claude-code deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![
                (
                    "PostToolUse",
                    json!({
                        "session_id": "s-claude-code",
                        "tool_name": "NotebookEdit",
                        "tool_input": {"file_path": "analysis.ipynb"}
                    }),
                ),
                (
                    "PostToolUse",
                    json!({
                        "session_id": "s-claude-code",
                        "tool_name": "Read",
                        "tool_input": {"file_path": "README.md"}
                    }),
                ),
            ],
            expected_tools: vec!["tool: NotebookEdit\nfile_path: analysis.ipynb\nstatus: success"],
            replies: vec![
                (
                    "Stop",
                    json!({"session_id": "s-claude-code", "last_assistant_message": "Claude reply."}),
                ),
                (
                    "Stop",
                    json!({"session_id": "s-claude-code", "last_assistant_message": "Claude reply."}),
                ),
            ],
            expected_reply: "Claude reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-claude-code"}))),
        },
        HarnessCase {
            id: HarnessId::Codex,
            graph: "g_codex",
            workspace_path: "/work/codex",
            workspace_name: "codex",
            session_id: "s-codex",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-codex",
                    "prompt": "Where does codex deploy?",
                    "cwd": "/work/codex"
                }),
                "Where does codex deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-codex",
                    "tool_name": "shell_command",
                    "tool_input": {"command": "git push origin main"}
                }),
            )],
            expected_tools: vec![
                "tool: shell_command\ncommand: git push origin main\nstatus: success",
            ],
            replies: vec![
                (
                    "Stop",
                    json!({"session_id": "s-codex", "last_assistant_message": "Codex reply."}),
                ),
                (
                    "Stop",
                    json!({"session_id": "s-codex", "last_assistant_message": "Codex reply."}),
                ),
            ],
            expected_reply: "Codex reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-codex"}))),
        },
        HarnessCase {
            id: HarnessId::Opencode,
            graph: "g_opencode",
            workspace_path: "/work/opencode",
            workspace_name: "opencode",
            session_id: "s-opencode",
            session_start: Some((
                "session.started",
                json!({"sessionID": "s-opencode", "directory": "/work/opencode"}),
            )),
            prompt: Some((
                "prompt",
                json!({
                    "sessionID": "s-opencode",
                    "text": "Where does opencode deploy?",
                    "directory": "/work/opencode"
                }),
                "Where does opencode deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "tool.after",
                json!({
                    "sessionID": "s-opencode",
                    "tool": "apply_patch",
                    "input": {"filepath": "src/main.rs"},
                    "status": "completed"
                }),
            )],
            expected_tools: vec!["tool: apply_patch\nfilepath: src/main.rs\nstatus: success"],
            replies: vec![
                (
                    "message_end",
                    json!({
                        "sessionID": "s-opencode",
                        "message": {"role": "assistant", "content": [{"type": "text", "text": "OpenCode reply."}]}
                    }),
                ),
                (
                    "message_end",
                    json!({
                        "sessionID": "s-opencode",
                        "message": {"role": "assistant", "content": [{"type": "text", "text": "OpenCode reply."}]}
                    }),
                ),
            ],
            expected_reply: "OpenCode reply.",
            end_event: Some(("session.deleted", json!({"sessionID": "s-opencode"}))),
        },
        HarnessCase {
            id: HarnessId::Pi,
            graph: "g_pi",
            workspace_path: "/work/pi",
            workspace_name: "pi",
            session_id: "s-pi",
            session_start: Some((
                "session_start",
                json!({"sessionId": "s-pi", "cwd": "/work/pi"}),
            )),
            prompt: Some((
                "input",
                json!({
                    "sessionId": "s-pi",
                    "text": "Where does pi deploy?",
                    "cwd": "/work/pi"
                }),
                "Where does pi deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "tool_result",
                json!({
                    "sessionId": "s-pi",
                    "toolName": "edit_file",
                    "input": {"path": "src/pi.ts"}
                }),
            )],
            expected_tools: vec!["tool: edit_file\npath: src/pi.ts\nstatus: success"],
            replies: vec![
                (
                    "message_end",
                    json!({
                        "sessionId": "s-pi",
                        "message": {"role": "assistant", "content": [{"type": "text", "text": "Pi reply."}]}
                    }),
                ),
                (
                    "agent_end",
                    json!({
                        "sessionId": "s-pi",
                        "messages": [{"role": "assistant", "content": [{"type": "text", "text": "Pi reply."}]}]
                    }),
                ),
            ],
            expected_reply: "Pi reply.",
            end_event: Some(("session_shutdown", json!({"sessionId": "s-pi"}))),
        },
        HarnessCase {
            id: HarnessId::Omp,
            graph: "g_omp",
            workspace_path: "/work/omp",
            workspace_name: "omp",
            session_id: "s-omp",
            session_start: None,
            prompt: Some((
                "input",
                json!({
                    "sessionId": "s-omp",
                    "text": "Where does omp deploy?",
                    "workingDirectory": "/work/omp"
                }),
                "Where does omp deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "tool_result",
                json!({
                    "sessionId": "s-omp",
                    "toolName": "bash",
                    "input": {"cmd": "just build"}
                }),
            )],
            expected_tools: vec!["tool: bash\ncmd: just build\nstatus: success"],
            replies: vec![
                (
                    "message_end",
                    json!({
                        "sessionId": "s-omp",
                        "message": {"role": "assistant", "content": "Omp reply."}
                    }),
                ),
                (
                    "agent_end",
                    json!({
                        "sessionId": "s-omp",
                        "messages": [{"role": "assistant", "content": "Omp reply."}]
                    }),
                ),
            ],
            expected_reply: "Omp reply.",
            end_event: Some(("session_shutdown", json!({"sessionId": "s-omp"}))),
        },
        HarnessCase {
            id: HarnessId::Openclaw,
            graph: "g_openclaw",
            workspace_path: "/work/openclaw",
            workspace_name: "openclaw",
            session_id: "s-openclaw",
            session_start: Some((
                "session_start",
                json!({"sessionId": "s-openclaw", "workspaceDir": "/work/openclaw"}),
            )),
            prompt: Some((
                "before_prompt_build",
                json!({
                    "sessionId": "s-openclaw",
                    "prompt": "Where does openclaw deploy?",
                    "workspaceDir": "/work/openclaw"
                }),
                "Where does openclaw deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![
                (
                    "after_tool_call",
                    json!({
                        "sessionId": "s-openclaw",
                        "toolName": "exec",
                        "params": {"command": "systemctl reload"}
                    }),
                ),
                (
                    "after_tool_call",
                    json!({
                        "sessionId": "s-openclaw",
                        "toolName": "memory_search",
                        "params": {"pattern": "deploy"}
                    }),
                ),
            ],
            expected_tools: vec!["tool: exec\ncommand: systemctl reload\nstatus: success"],
            replies: vec![
                (
                    "llm_output",
                    json!({
                        "sessionId": "s-openclaw",
                        "assistantTexts": ["OpenClaw reply."]
                    }),
                ),
                (
                    "agent_end",
                    json!({
                        "sessionId": "s-openclaw",
                        "assistantTexts": ["OpenClaw reply."]
                    }),
                ),
            ],
            expected_reply: "OpenClaw reply.",
            end_event: Some(("session_end", json!({"sessionId": "s-openclaw"}))),
        },
        HarnessCase {
            id: HarnessId::Hermes,
            graph: "g_hermes",
            workspace_path: "/work/hermes",
            workspace_name: "hermes",
            session_id: "s-hermes",
            session_start: Some((
                "on_session_start",
                json!({"session_id": "s-hermes", "working_directory": "/work/hermes"}),
            )),
            prompt: Some((
                "pre_llm_call",
                json!({
                    "session_id": "s-hermes",
                    "prompt": "Where does hermes deploy?",
                    "working_directory": "/work/hermes"
                }),
                "Where does hermes deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "post_tool_call",
                json!({
                    "session_id": "s-hermes",
                    "tool_name": "terminal",
                    "tool_input": {"command": "docker compose up -d"}
                }),
            )],
            expected_tools: vec!["tool: terminal\ncommand: docker compose up -d\nstatus: success"],
            replies: vec![
                (
                    "post_llm_call",
                    json!({"session_id": "s-hermes", "assistant_response": "Hermes reply."}),
                ),
                (
                    "post_llm_call",
                    json!({"session_id": "s-hermes", "assistant_response": "Hermes reply."}),
                ),
            ],
            expected_reply: "Hermes reply.",
            end_event: Some(("on_session_end", json!({"session_id": "s-hermes"}))),
        },
        HarnessCase {
            id: HarnessId::Cursor,
            graph: "g_cursor",
            workspace_path: "/work/cursor",
            workspace_name: "cursor",
            session_id: "s-cursor",
            session_start: None,
            prompt: Some((
                "beforeSubmitPrompt",
                json!({
                    "conversation_id": "s-cursor",
                    "prompt": "Where does cursor deploy?",
                    "workspace_roots": ["/work/cursor"]
                }),
                "Where does cursor deploy?",
            )),
            prompt_check: Some(check_cursor_continue),
            tools: vec![(
                "postToolUse",
                json!({
                    "conversation_id": "s-cursor",
                    "tool_name": "StrReplace",
                    "tool_input": {"path": "src/cursor.ts"}
                }),
            )],
            expected_tools: vec!["tool: StrReplace\npath: src/cursor.ts\nstatus: success"],
            replies: vec![
                (
                    "afterAgentResponse",
                    json!({"conversation_id": "s-cursor", "text": "Cursor reply."}),
                ),
                (
                    "stop",
                    json!({"conversation_id": "s-cursor", "text": "Cursor reply."}),
                ),
            ],
            expected_reply: "Cursor reply.",
            end_event: Some(("sessionEnd", json!({"conversation_id": "s-cursor"}))),
        },
        HarnessCase {
            id: HarnessId::GeminiCli,
            graph: "g_gemini_cli",
            workspace_path: "/work/gemini-cli",
            workspace_name: "gemini-cli",
            session_id: "s-gemini-cli",
            session_start: None,
            prompt: Some((
                "BeforeAgent",
                json!({
                    "session_id": "s-gemini-cli",
                    "prompt": "Where does gemini-cli deploy?",
                    "cwd": "/work/gemini-cli"
                }),
                "Where does gemini-cli deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "AfterTool",
                json!({
                    "session_id": "s-gemini-cli",
                    "tool_name": "run_shell_command",
                    "tool_input": {"command": "kubectl apply -f deploy.yaml"}
                }),
            )],
            expected_tools: vec![
                "tool: run_shell_command\ncommand: kubectl apply -f deploy.yaml\nstatus: success",
            ],
            replies: vec![
                (
                    "AfterAgent",
                    json!({"session_id": "s-gemini-cli", "prompt_response": "Gemini reply."}),
                ),
                (
                    "AfterAgent",
                    json!({"session_id": "s-gemini-cli", "prompt_response": "Gemini reply."}),
                ),
            ],
            expected_reply: "Gemini reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-gemini-cli"}))),
        },
        HarnessCase {
            id: HarnessId::CopilotCli,
            graph: "g_copilot_cli",
            workspace_path: "/work/copilot-cli",
            workspace_name: "copilot-cli",
            session_id: "s-copilot-cli",
            session_start: None,
            prompt: Some((
                "userPromptTransformed",
                json!({
                    "sessionId": "s-copilot-cli",
                    "prompt": "Where does copilot-cli deploy?",
                    "transformedPrompt": "Where does copilot-cli deploy?",
                    "cwd": "/work/copilot-cli"
                }),
                "Where does copilot-cli deploy?",
            )),
            prompt_check: Some(check_copilot_context),
            tools: vec![(
                "postToolUse",
                json!({
                    "sessionId": "s-copilot-cli",
                    "toolName": "replace_string_in_file",
                    "toolArgs": "{\"filePath\":\"src/copilot.ts\"}"
                }),
            )],
            expected_tools: vec![
                "tool: replace_string_in_file\nfilePath: src/copilot.ts\nstatus: success",
            ],
            replies: vec![
                (
                    "agentStop",
                    json!({"sessionId": "s-copilot-cli", "final_response": "Copilot reply."}),
                ),
                (
                    "agentStop",
                    json!({"sessionId": "s-copilot-cli", "final_response": "Copilot reply."}),
                ),
            ],
            expected_reply: "Copilot reply.",
            end_event: Some(("sessionEnd", json!({"sessionId": "s-copilot-cli"}))),
        },
        HarnessCase {
            id: HarnessId::KiroCli,
            graph: "g_kiro_cli",
            workspace_path: "/work/kiro-cli",
            workspace_name: "kiro-cli",
            session_id: "s-kiro-cli",
            session_start: None,
            prompt: Some((
                "PromptSubmit",
                json!({
                    "session_id": "s-kiro-cli",
                    "prompt": "Where does kiro-cli deploy?",
                    "cwd": "/work/kiro-cli"
                }),
                "Where does kiro-cli deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-kiro-cli",
                    "tool_name": "fs_write",
                    "tool_input": {"path": "src/kiro.rs"}
                }),
            )],
            expected_tools: vec!["tool: fs_write\npath: src/kiro.rs\nstatus: success"],
            replies: vec![
                (
                    "AgentStop",
                    json!({"session_id": "s-kiro-cli", "assistant_message": "Kiro reply."}),
                ),
                (
                    "AgentStop",
                    json!({"session_id": "s-kiro-cli", "assistant_message": "Kiro reply."}),
                ),
            ],
            expected_reply: "Kiro reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-kiro-cli"}))),
        },
        HarnessCase {
            id: HarnessId::Amp,
            graph: "g_amp",
            workspace_path: "/work/amp",
            workspace_name: "amp",
            session_id: "s-amp",
            session_start: Some((
                "session.start",
                json!({"threadId": "s-amp", "cwd": "/work/amp"}),
            )),
            prompt: Some((
                "agent.start",
                json!({
                    "threadId": "s-amp",
                    "message": "Where does amp deploy?",
                    "cwd": "/work/amp"
                }),
                "Where does amp deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "tool.result",
                json!({
                    "threadId": "s-amp",
                    "tool": "create_file",
                    "input": {"path": "src/amp.ts"}
                }),
            )],
            expected_tools: vec!["tool: create_file\npath: src/amp.ts\nstatus: success"],
            replies: vec![
                (
                    "agent.end",
                    json!({"threadId": "s-amp", "output": {"text": "Amp reply."}}),
                ),
                (
                    "agent.end",
                    json!({"threadId": "s-amp", "output": {"text": "Amp reply."}}),
                ),
            ],
            expected_reply: "Amp reply.",
            end_event: Some(("session.end", json!({"threadId": "s-amp"}))),
        },
        HarnessCase {
            id: HarnessId::ClineCli,
            graph: "g_cline_cli",
            workspace_path: "/work/cline-cli",
            workspace_name: "cline-cli",
            session_id: "s-cline-cli",
            session_start: None,
            prompt: Some((
                "prompt",
                json!({
                    "sessionId": "s-cline-cli",
                    "prompt": "Where does cline-cli deploy?",
                    "cwd": "/work/cline-cli"
                }),
                "Where does cline-cli deploy?",
            )),
            prompt_check: Some(check_plain_context),
            tools: vec![(
                "tool.after",
                json!({
                    "sessionId": "s-cline-cli",
                    "toolName": "execute_command",
                    "input": {"command": "npm publish"}
                }),
            )],
            expected_tools: vec!["tool: execute_command\ncommand: npm publish\nstatus: success"],
            replies: vec![
                (
                    "run.after",
                    json!({"sessionId": "s-cline-cli", "response": "Cline reply."}),
                ),
                (
                    "run.after",
                    json!({"sessionId": "s-cline-cli", "response": "Cline reply."}),
                ),
            ],
            expected_reply: "Cline reply.",
            end_event: Some(("session.end", json!({"sessionId": "s-cline-cli"}))),
        },
        HarnessCase {
            id: HarnessId::DevinCli,
            graph: "g_devin_cli",
            workspace_path: "/work/devin-cli",
            workspace_name: "devin-cli",
            session_id: "s-devin-cli",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-devin-cli",
                    "prompt": "Where does devin-cli deploy?",
                    "cwd": "/work/devin-cli"
                }),
                "Where does devin-cli deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-devin-cli",
                    "tool_name": "str_replace",
                    "tool_input": {"path": "app.py"}
                }),
            )],
            expected_tools: vec!["tool: str_replace\npath: app.py\nstatus: success"],
            replies: vec![(
                "Stop",
                json!({"session_id": "s-devin-cli", "last_assistant_message": "Devin reply."}),
            )],
            expected_reply: "Devin reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-devin-cli"}))),
        },
        HarnessCase {
            id: HarnessId::QwenCode,
            graph: "g_qwen_code",
            workspace_path: "/work/qwen-code",
            workspace_name: "qwen-code",
            session_id: "s-qwen-code",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-qwen-code",
                    "prompt": "Where does qwen-code deploy?",
                    "cwd": "/work/qwen-code"
                }),
                "Where does qwen-code deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-qwen-code",
                    "tool_name": "run_shell_command",
                    "tool_input": {"command": "make build"}
                }),
            )],
            expected_tools: vec!["tool: run_shell_command\ncommand: make build\nstatus: success"],
            replies: vec![(
                "Stop",
                json!({"session_id": "s-qwen-code", "last_assistant_message": "Qwen reply."}),
            )],
            expected_reply: "Qwen reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-qwen-code"}))),
        },
        HarnessCase {
            id: HarnessId::Droid,
            graph: "g_droid",
            workspace_path: "/work/droid",
            workspace_name: "droid",
            session_id: "s-droid",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-droid",
                    "prompt": "Where does droid deploy?",
                    "project_dir": "/work/droid"
                }),
                "Where does droid deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-droid",
                    "tool_name": "Execute",
                    "tool_input": {"command": "fly deploy"}
                }),
            )],
            expected_tools: vec!["tool: Execute\ncommand: fly deploy\nstatus: success"],
            replies: vec![(
                "Stop",
                json!({"session_id": "s-droid", "last_assistant_message": "Droid reply."}),
            )],
            expected_reply: "Droid reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-droid"}))),
        },
        HarnessCase {
            id: HarnessId::Antigravity,
            graph: "g_antigravity",
            workspace_path: "/work/antigravity",
            workspace_name: "antigravity",
            session_id: "s-antigravity",
            session_start: Some((
                "SessionStart",
                json!({"conversationId": "s-antigravity", "cwd": "/work/antigravity"}),
            )),
            prompt: Some((
                "PreInvocation",
                json!({
                    "conversationId": "s-antigravity",
                    "lastUserInput": "Where does antigravity deploy?",
                    "cwd": "/work/antigravity"
                }),
                "Where does antigravity deploy?",
            )),
            prompt_check: Some(check_antigravity_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "conversationId": "s-antigravity",
                    "toolCall": {
                        "name": "write_to_file",
                        "args": {"TargetFile": "src/antigravity.rs"}
                    }
                }),
            )],
            expected_tools: vec![
                "tool: write_to_file\nTargetFile: src/antigravity.rs\nstatus: success",
            ],
            replies: vec![
                (
                    "Stop",
                    json!({"conversationId": "s-antigravity", "response": "Antigravity reply."}),
                ),
                (
                    "Stop",
                    json!({"conversationId": "s-antigravity", "response": "Antigravity reply."}),
                ),
            ],
            expected_reply: "Antigravity reply.",
            end_event: None,
        },
        HarnessCase {
            id: HarnessId::Openhands,
            graph: "g_openhands",
            workspace_path: "/work/openhands",
            workspace_name: "openhands",
            session_id: "s-openhands",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-openhands",
                    "prompt": "Where does openhands deploy?",
                    "cwd": "/work/openhands"
                }),
                "Where does openhands deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-openhands",
                    "tool_name": "str_replace_editor",
                    "tool_input": {"path": "main.py"}
                }),
            )],
            expected_tools: vec!["tool: str_replace_editor\npath: main.py\nstatus: success"],
            replies: vec![(
                "Stop",
                json!({"session_id": "s-openhands", "last_assistant_message": "OpenHands reply."}),
            )],
            expected_reply: "OpenHands reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-openhands"}))),
        },
        HarnessCase {
            id: HarnessId::Moltis,
            graph: "g_moltis",
            workspace_path: "/work/moltis",
            workspace_name: "moltis",
            session_id: "s-moltis",
            session_start: Some((
                "SessionStart",
                json!({"session_key": "s-moltis", "working_directory": "/work/moltis"}),
            )),
            prompt: Some((
                "BeforeLLMCall",
                json!({
                    "session_key": "s-moltis",
                    "messages": [{"role": "user", "content": "Where does moltis deploy?"}],
                    "working_directory": "/work/moltis"
                }),
                "Where does moltis deploy?",
            )),
            prompt_check: Some(check_moltis_context),
            tools: vec![(
                "AfterToolCall",
                json!({
                    "session_key": "s-moltis",
                    "tool_name": "exec_command",
                    "arguments": {"cmd": "uname -a"}
                }),
            )],
            expected_tools: vec!["tool: exec_command\ncmd: uname -a\nstatus: success"],
            replies: vec![
                (
                    "AfterAgentEnd",
                    json!({
                        "session_key": "s-moltis",
                        "messages": [{"role": "assistant", "content": [{"type": "output_text", "text": "Moltis reply."}]}]
                    }),
                ),
                (
                    "AfterAgentEnd",
                    json!({
                        "session_key": "s-moltis",
                        "messages": [{"role": "assistant", "content": [{"type": "output_text", "text": "Moltis reply."}]}]
                    }),
                ),
            ],
            expected_reply: "Moltis reply.",
            end_event: Some(("BeforeCompaction", json!({"session_key": "s-moltis"}))),
        },
        HarnessCase {
            id: HarnessId::Continue,
            graph: "g_continue",
            workspace_path: "/work/continue",
            workspace_name: "continue",
            session_id: "s-continue",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-continue",
                    "prompt": "Where does continue deploy?",
                    "cwd": "/work/continue"
                }),
                "Where does continue deploy?",
            )),
            prompt_check: Some(check_hook_specific_context),
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-continue",
                    "tool_name": "create_new_file",
                    "tool_input": {"filepath": "src/new.ts"}
                }),
            )],
            expected_tools: vec!["tool: create_new_file\nfilepath: src/new.ts\nstatus: success"],
            replies: vec![(
                "Stop",
                json!({"session_id": "s-continue", "last_assistant_message": "Continue reply."}),
            )],
            expected_reply: "Continue reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-continue"}))),
        },
        HarnessCase {
            id: HarnessId::Auggie,
            graph: "g_auggie",
            workspace_path: "/work/auggie",
            workspace_name: "auggie",
            session_id: "s-auggie",
            session_start: None,
            prompt: Some((
                "PromptSubmit",
                json!({
                    "conversation_id": "s-auggie",
                    "user_prompt": "Where does auggie deploy?",
                    "cwd": "/work/auggie"
                }),
                "Where does auggie deploy?",
            )),
            prompt_check: None,
            tools: vec![(
                "PostToolUse",
                json!({
                    "conversation_id": "s-auggie",
                    "tool_name": "str-replace-editor",
                    "tool_input": {"path": "src/auggie.rs"}
                }),
            )],
            expected_tools: vec!["tool: str-replace-editor\npath: src/auggie.rs\nstatus: success"],
            replies: vec![(
                "Stop",
                json!({"conversation_id": "s-auggie", "last_assistant_message": "Auggie reply."}),
            )],
            expected_reply: "Auggie reply.",
            end_event: Some(("SessionEnd", json!({"conversation_id": "s-auggie"}))),
        },
        HarnessCase {
            id: HarnessId::Goose,
            graph: "g_goose",
            workspace_path: "/work/goose",
            workspace_name: "goose",
            session_id: "s-goose",
            session_start: None,
            prompt: Some((
                "UserPromptSubmit",
                json!({
                    "session_id": "s-goose",
                    "prompt": "Where does goose deploy?",
                    "cwd": "/work/goose"
                }),
                "Where does goose deploy?",
            )),
            prompt_check: None,
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-goose",
                    "tool_name": "developer__text_editor",
                    "tool_input": {"path": "src/goose.py"}
                }),
            )],
            expected_tools: vec![
                "tool: developer__text_editor\npath: src/goose.py\nstatus: success",
            ],
            replies: vec![(
                "Stop",
                json!({"session_id": "s-goose", "assistant_message": "Goose reply."}),
            )],
            expected_reply: "Goose reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-goose"}))),
        },
        HarnessCase {
            id: HarnessId::Windsurf,
            graph: "g_windsurf",
            workspace_path: "/work/windsurf",
            workspace_name: "windsurf",
            session_id: "s-windsurf",
            session_start: None,
            prompt: Some((
                "pre_user_prompt",
                json!({
                    "trajectory_id": "s-windsurf",
                    "agent_action_name": "pre_user_prompt",
                    "tool_info": {
                        "user_prompt": "Where does windsurf deploy?",
                        "cwd": "/work/windsurf"
                    }
                }),
                "Where does windsurf deploy?",
            )),
            prompt_check: None,
            tools: vec![
                (
                    "post_run_command",
                    json!({
                        "trajectory_id": "s-windsurf",
                        "agent_action_name": "post_run_command",
                        "tool_info": {
                            "command_line": "docker build -t windsurf .",
                            "cwd": "/work/windsurf"
                        }
                    }),
                ),
                (
                    "post_write_code",
                    json!({
                        "trajectory_id": "s-windsurf",
                        "agent_action_name": "post_write_code",
                        "tool_info": {"file_path": "src/windsurf.rs"}
                    }),
                ),
            ],
            expected_tools: vec![
                "tool: run_command\ncommand_line: docker build -t windsurf .\nstatus: success",
                "tool: write_code\nfile_path: src/windsurf.rs\nstatus: success",
            ],
            replies: vec![
                (
                    "post_cascade_response",
                    json!({
                        "trajectory_id": "s-windsurf",
                        "agent_action_name": "post_cascade_response",
                        "tool_info": {"response": "Windsurf reply."}
                    }),
                ),
                (
                    "post_cascade_response",
                    json!({
                        "trajectory_id": "s-windsurf",
                        "agent_action_name": "post_cascade_response",
                        "tool_info": {"response": "Windsurf reply."}
                    }),
                ),
            ],
            expected_reply: "Windsurf reply.",
            end_event: None,
        },
        HarnessCase {
            id: HarnessId::Crush,
            graph: "g_crush",
            workspace_path: "/work/crush",
            workspace_name: "crush",
            session_id: "s-crush",
            session_start: Some((
                "SessionStart",
                json!({"session_id": "s-crush", "cwd": "/work/crush"}),
            )),
            prompt: None,
            prompt_check: None,
            tools: vec![(
                "PostToolUse",
                json!({
                    "session_id": "s-crush",
                    "tool_name": "write",
                    "tool_input": {"file_path": "src/crush.go"}
                }),
            )],
            expected_tools: vec!["tool: write\nfile_path: src/crush.go\nstatus: success"],
            replies: vec![
                (
                    "TurnEnd",
                    json!({"session_id": "s-crush", "last_assistant_message": "Crush reply."}),
                ),
                (
                    "TurnEnd",
                    json!({"session_id": "s-crush", "last_assistant_message": "Crush reply."}),
                ),
            ],
            expected_reply: "Crush reply.",
            end_event: Some(("SessionEnd", json!({"session_id": "s-crush"}))),
        },
    ]
}

async fn post_hook(
    http: &reqwest::Client,
    base_url: &str,
    harness: HarnessId,
    event: &str,
    payload: &Value,
) -> Value {
    let url = format!("{base_url}/aclp/hooks/{}?event={event}", harness.as_str());
    let resp = http
        .post(&url)
        .json(payload)
        .send()
        .await
        .unwrap_or_else(|e| panic!("POST {url}: {e}"));
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "unexpected status for {url}"
    );
    resp.json::<Value>()
        .await
        .unwrap_or_else(|e| panic!("JSON body for {url}: {e}"))
}

#[tokio::test]
async fn all_24_non_mcp_harnesses_work_end_to_end_over_live_http_hooks() {
    let cases = harness_cases();
    let expected_non_mcp: BTreeSet<HarnessId> = ALL_HARNESSES
        .into_iter()
        .filter(|id| adapter_for(*id).support() != Support::Mcp)
        .collect();
    let tested: BTreeSet<HarnessId> = cases.iter().map(|c| c.id).collect();
    assert_eq!(tested.len(), 24);
    assert_eq!(tested, expected_non_mcp);

    let (engine_url, calls) = mock_engine().await;
    let dir = tmp_dir();
    let workspace_graphs: BTreeMap<String, String> = cases
        .iter()
        .map(|c| (c.workspace_path.to_owned(), c.graph.to_owned()))
        .collect();
    let config = WorkerConfig {
        server_url: engine_url,
        token: None,
        provider: InferenceProvider::Passthrough,
        default_graph: "fallback".to_owned(),
        workspace_graphs,
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_tools: Vec::new(),
        state_dir: dir.clone(),
        idle_flush: Duration::from_millis(250),
        max_concurrency: None,
        inject_max_items: superaligned_worker::config::DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: superaligned_worker::config::DEFAULT_INJECT_MAX_TOKENS,
        mid_turn_injection: true,
        session_instructions: true,
        session_dedup: true,
        strict_workspace: true,
        min_relevance: None,
        curator: superaligned_worker::config::CuratorConfig::default(),
        learning: superaligned_worker::config::LearningConfig::default(),
    };

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind worker: {e}"));
    let worker_addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("worker addr: {e}"));
    let base_url = format!("http://{worker_addr}");
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(superaligned_worker::serve(config, listener, async {
        let _ = stop_rx.await;
    }));
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("build test http client: {e}"));

    for mcp_id in ALL_HARNESSES
        .into_iter()
        .filter(|id| adapter_for(*id).support() == Support::Mcp)
    {
        let resp = http
            .post(format!(
                "{base_url}/aclp/hooks/{}?event=Stop",
                mcp_id.as_str()
            ))
            .json(&json!({"session_id": "mcp-1"}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("mcp hook {}: {e}", mcp_id.as_str()));
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::NOT_FOUND,
            "MCP-only harness {} should return 404",
            mcp_id.as_str()
        );
    }

    for case in &cases {
        if let Some((ev, payload)) = &case.session_start {
            let _ = post_hook(&http, &base_url, case.id, ev, payload).await;
        }
        if let Some((ev, payload, _expected_prompt)) = &case.prompt {
            let body = post_hook(&http, &base_url, case.id, ev, payload).await;
            let expected_ctx = format!("Graph {}:", case.graph);
            if adapter_for(case.id).support() == Support::Lifecycle {
                let checker = case.prompt_check.unwrap_or_else(|| {
                    panic!(
                        "Lifecycle harness {} missing prompt_check",
                        case.id.as_str()
                    )
                });
                assert!(
                    checker(&body, &expected_ctx)
                        && checker(&body, "<superaligned-memory>")
                        && checker(&body, "recall")
                        && checker(&body, "remember")
                        && checker(&body, "</superaligned-memory>"),
                    "Lifecycle harness {} did not return framed recall context {expected_ctx:?} in {body}",
                    case.id.as_str()
                );
            } else if let Some(checker) = case.prompt_check {
                assert!(
                    checker(&body, &expected_ctx),
                    "Observe harness {} returned unexpected prompt body {body}",
                    case.id.as_str()
                );
            }
            let recall_path = format!("/v1/graphs/{}/recalls", case.graph);
            let recalls = seen(&calls, &recall_path);
            assert_eq!(
                recalls.len(),
                1,
                "expected recall on {recall_path} for {}",
                case.id.as_str()
            );
            assert_eq!(
                recalls[0]["includeSource"],
                false,
                "expected includeSource=false on {recall_path} for {}",
                case.id.as_str()
            );
        }
        for (ev, payload) in &case.tools {
            let _ = post_hook(&http, &base_url, case.id, ev, payload).await;
        }
        for (ev, payload) in &case.replies {
            let _ = post_hook(&http, &base_url, case.id, ev, payload).await;
        }
        if let Some((ev, payload)) = &case.end_event {
            let _ = post_hook(&http, &base_url, case.id, ev, payload).await;
        }
    }

    for case in &cases {
        let expected_count = usize::from(case.prompt.is_some()) + case.expected_tools.len() + 1;
        assert!(
            until(|| writes_for_graph(&calls, case.graph).len() >= expected_count).await,
            "timed out waiting for {expected_count} writes on {} for harness {} (got {:?})",
            case.graph,
            case.id.as_str(),
            writes_for_graph(&calls, case.graph)
        );
    }

    for case in &cases {
        let ws = writes_for_graph(&calls, case.graph);
        let texts: Vec<&str> = ws.iter().filter_map(|op| op["content"].as_str()).collect();
        let expected_count = usize::from(case.prompt.is_some()) + case.expected_tools.len() + 1;
        assert_eq!(
            ws.len(),
            expected_count,
            "harness {} expected exactly {expected_count} deduplicated turns on {}, got {texts:?}",
            case.id.as_str(),
            case.graph
        );
        if let Some((_, _, expected_prompt)) = &case.prompt {
            assert!(
                texts.contains(expected_prompt),
                "harness {} missing prompt {expected_prompt:?} in {texts:?}",
                case.id.as_str()
            );
        }
        for expected_tool in &case.expected_tools {
            assert!(
                texts.contains(expected_tool),
                "harness {} missing tool {expected_tool:?} in {texts:?}",
                case.id.as_str()
            );
        }
        let reply_matches = texts.iter().filter(|t| **t == case.expected_reply).count();
        assert_eq!(
            reply_matches,
            1,
            "harness {} expected reply {:?} exactly once in {texts:?}",
            case.id.as_str(),
            case.expected_reply
        );
        assert!(
            ws.iter()
                .all(|op| op["workspace"].as_str() == Some(case.workspace_name)),
            "harness {} expected workspace {:?} on all writes, got {ws:?}",
            case.id.as_str(),
            case.workspace_name
        );
        assert!(
            ws.iter()
                .all(|op| op["session_key"].as_str() == Some(case.session_id)),
            "harness {} expected session_key {:?} on all writes, got {ws:?}",
            case.id.as_str(),
            case.session_id
        );
    }

    assert!(
        seen(&calls, "/v1/graphs/fallback/apply").is_empty(),
        "no harness should fall back to default graph when workspace is routed"
    );

    let _ = stop_tx.send(());
    let _ = task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
