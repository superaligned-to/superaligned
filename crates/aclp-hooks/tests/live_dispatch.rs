use std::convert::Infallible;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aclp::events::{
    ContentBlock, ContextCompactionRequestedParams, InputSubmittedParams, ModelCompletion,
    ModelFinishedParams, RunFinishedParams, SessionEndedParams, ToolFinishedParams,
    ToolRequestedParams,
};
use aclp::{CallContext, Callbacks, Server, ServerOptions};
use aclp_hooks::adapters::command::LIVE_LOOP_GUIDANCE;
use aclp_hooks::{
    ChangeAction, ContextItem, ContextReply, Credential, DispatchOptions, HarnessId, HarnessScope,
    HookEnv, OnError, PlanOptions, RunOptions, ServerAuth, ServerEntry, ToolDecision,
    ToolGuardReply, VERSION, add_server, context_result_schema, install, load_health, plan,
    run_hook, save_file_credential, tool_guard_result_schema,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempEnv {
    root: PathBuf,
    env: HookEnv,
}

impl TempEnv {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "aclp-hooks-live-{prefix}-{}-{id}",
            std::process::id()
        ));
        let home = root.join("home");
        let cwd = home.join("work");
        if let Err(err) = fs::create_dir_all(&cwd) {
            panic!("failed creating temp dirs: {err}");
        }
        let env = HookEnv::with_paths(home, cwd);
        Self { root, env }
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct RunningServer {
    endpoint: String,
    stop: Option<oneshot::Sender<()>>,
    handle: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    async fn start(callbacks: Callbacks, opts: ServerOptions) -> Self {
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(l) => l,
            Err(err) => panic!("bind failed: {err}"),
        };
        let addr = match listener.local_addr() {
            Ok(a) => a,
            Err(err) => panic!("local_addr failed: {err}"),
        };
        let server = match Server::new(callbacks, opts) {
            Ok(s) => s,
            Err(err) => panic!("server init failed: {err}"),
        };
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(server.serve(listener, async {
            let _ = stop_rx.await;
        }));
        Self {
            endpoint: format!("http://{addr}/aclp"),
            stop: Some(stop_tx),
            handle,
        }
    }

    async fn shutdown(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        let _ = self.handle.await;
    }
}

#[tokio::test]
async fn live_input_submitted_merges_multiple_servers_and_records_health() {
    let temp = TempEnv::new("merge");
    let schema = match context_result_schema() {
        Ok(s) => s,
        Err(err) => panic!("schema failed: {err}"),
    };
    let seen_clients = Arc::new(Mutex::new(Vec::<Option<String>>::new()));

    let c1 = Arc::clone(&seen_clients);
    let srv1 = RunningServer::start(
        Callbacks::new().request_with(&schema, move |_: InputSubmittedParams, ctx: CallContext| {
            if let Ok(mut list) = c1.lock() {
                list.push(ctx.client);
            }
            async {
                Ok::<_, Infallible>(ContextReply {
                    context: vec![ContextItem {
                        content: "Server one memory.".to_owned(),
                    }],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            }
        }),
        ServerOptions::new(),
    )
    .await;

    let c2 = Arc::clone(&seen_clients);
    let srv2 = RunningServer::start(
        Callbacks::new().request_with(&schema, move |_: InputSubmittedParams, ctx: CallContext| {
            if let Ok(mut list) = c2.lock() {
                list.push(ctx.client);
            }
            async {
                Ok::<_, Infallible>(ContextReply {
                    context: vec![ContextItem {
                        content: "Server two memory.".to_owned(),
                    }],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            }
        }),
        ServerOptions::new(),
    )
    .await;

    for (name, endpoint) in [("mem-a", &srv1.endpoint), ("mem-b", &srv2.endpoint)] {
        if let Err(err) = add_server(
            &temp.env,
            ServerEntry {
                name: name.to_owned(),
                endpoint: endpoint.clone(),
                harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
                events: vec!["input.submitted".to_owned()],
                requests: vec!["input.submitted".to_owned()],
                auth: ServerAuth::None,
                on_error: None,
            },
        ) {
            panic!("add_server failed: {err}");
        }
    }

    let out = run_hook(
        "claude-code",
        "UserPromptSubmit",
        r#"{"session_id":"s-1","prompt":"Explain retries"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;

    assert_eq!(out.exit_code, 0);
    assert!(out.stderr.is_none());
    let parsed: Value = match serde_json::from_str(out.stdout.as_deref().unwrap_or_default()) {
        Ok(v) => v,
        Err(err) => panic!("invalid stdout JSON: {err}"),
    };
    assert_eq!(
        parsed,
        json!({
            "hookSpecificOutput": {
                "hookEventName": "UserPromptSubmit",
                "additionalContext": format!(
                    "<superaligned-memory>\n- Server one memory.\n- Server two memory.\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
                )
            }
        })
    );

    let clients = seen_clients.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(clients.len(), 2);
    let expected_header = format!("aclp/{VERSION} claude-code");
    assert!(
        clients
            .iter()
            .all(|c| c.as_deref() == Some(expected_header.as_str()))
    );

    let health = match load_health(&temp.env) {
        Ok(h) => h,
        Err(err) => panic!("load_health failed: {err}"),
    };
    assert_eq!(health.get("mem-a").map(|e| e.ok), Some(true));
    assert_eq!(health.get("mem-b").map(|e| e.ok), Some(true));

    srv1.shutdown().await;
    srv2.shutdown().await;
}

#[tokio::test]
async fn live_tool_requested_allow_deny_and_fail_open_on_error() {
    let temp = TempEnv::new("tool-guard");
    let guard_schema = match tool_guard_result_schema() {
        Ok(s) => s,
        Err(err) => panic!("tool schema failed: {err}"),
    };

    let guard = RunningServer::start(
        Callbacks::new().request(&guard_schema, |params: ToolRequestedParams| async move {
            let cmd = params
                .call
                .arguments
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let reply = if cmd.contains("rm -rf") {
                ToolGuardReply {
                    decision: Some(ToolDecision::Deny),
                    reason: Some("destructive command forbidden".to_owned()),
                    context: Vec::new(),
                }
            } else {
                ToolGuardReply {
                    decision: Some(ToolDecision::Allow),
                    reason: None,
                    context: Vec::new(),
                }
            };
            Ok::<_, Infallible>(reply)
        }),
        ServerOptions::new(),
    )
    .await;

    if let Err(err) = add_server(
        &temp.env,
        ServerEntry {
            name: "guard".to_owned(),
            endpoint: guard.endpoint.clone(),
            harnesses: HarnessScope::All,
            events: vec!["tool.requested".to_owned()],
            requests: vec!["tool.requested".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    ) {
        panic!("add guard failed: {err}");
    }

    let allowed = run_hook(
        "claude-code",
        "PreToolUse",
        r#"{"session_id":"s-1","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(allowed.exit_code, 0);
    assert!(allowed.stderr.is_none());

    let denied = run_hook(
        "claude-code",
        "PreToolUse",
        r#"{"session_id":"s-1","tool_name":"Bash","tool_input":{"command":"rm -rf /tmp/x"}}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(denied.exit_code, 2);
    assert_eq!(
        denied.stderr.as_deref(),
        Some("ACLP blocked this tool: guard: destructive command forbidden\n")
    );

    let health_after_policy = match load_health(&temp.env) {
        Ok(h) => h,
        Err(err) => panic!("load_health failed: {err}"),
    };
    assert_eq!(health_after_policy.get("guard").map(|e| e.ok), Some(true));
    guard.shutdown().await;

    let fail_closed_env = TempEnv::new("tool-fail-open");
    if let Err(err) = add_server(
        &fail_closed_env.env,
        ServerEntry {
            name: "down-guard".to_owned(),
            endpoint: "http://127.0.0.1:9/aclp".to_owned(),
            harnesses: HarnessScope::All,
            events: vec!["tool.requested".to_owned(), "input.submitted".to_owned()],
            requests: vec!["tool.requested".to_owned(), "input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    ) {
        panic!("add down-guard failed: {err}");
    }

    let closed_tool = run_hook(
        "claude-code",
        "PreToolUse",
        r#"{"session_id":"s-1","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
        RunOptions {
            env: Some(fail_closed_env.env.clone()),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(1_000),
                ..DispatchOptions::default()
            },
        },
    )
    .await;
    assert_eq!(closed_tool.exit_code, 0);
    assert!(
        closed_tool
            .stderr
            .as_deref()
            .unwrap_or_default()
            .starts_with("ACLP warning, continuing without it: down-guard: ")
    );
    assert!(closed_tool.stdout.is_none());

    let open_prompt = run_hook(
        "claude-code",
        "UserPromptSubmit",
        r#"{"session_id":"s-1","prompt":"hello"}"#,
        RunOptions {
            env: Some(fail_closed_env.env.clone()),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(1_000),
                ..DispatchOptions::default()
            },
        },
    )
    .await;
    assert_eq!(open_prompt.exit_code, 0);

    let health_down = match load_health(&fail_closed_env.env) {
        Ok(h) => h,
        Err(err) => panic!("load_health failed: {err}"),
    };
    assert_eq!(health_down.get("down-guard").map(|e| e.ok), Some(false));
    assert!(health_down["down-guard"].error.is_some());

    if let Err(err) = add_server(
        &fail_closed_env.env,
        ServerEntry {
            name: "down-guard".to_owned(),
            endpoint: "http://127.0.0.1:9/aclp".to_owned(),
            harnesses: HarnessScope::All,
            events: vec!["tool.requested".to_owned(), "input.submitted".to_owned()],
            requests: vec!["tool.requested".to_owned(), "input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: Some(OnError::Allow),
        },
    ) {
        panic!("update down-guard failed: {err}");
    }

    let open_tool = run_hook(
        "claude-code",
        "PreToolUse",
        r#"{"session_id":"s-1","tool_name":"Bash","tool_input":{"command":"ls"}}"#,
        RunOptions {
            env: Some(fail_closed_env.env.clone()),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(1_000),
                ..DispatchOptions::default()
            },
        },
    )
    .await;
    assert_eq!(open_tool.exit_code, 0);

    if let Err(err) = add_server(
        &fail_closed_env.env,
        ServerEntry {
            name: "down-guard".to_owned(),
            endpoint: "http://127.0.0.1:9/aclp".to_owned(),
            harnesses: HarnessScope::All,
            events: vec!["input.submitted".to_owned()],
            requests: vec!["input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: Some(OnError::Deny),
        },
    ) {
        panic!("update strict prompt failed: {err}");
    }

    let strict_prompt = run_hook(
        "claude-code",
        "UserPromptSubmit",
        r#"{"session_id":"s-1","prompt":"hello"}"#,
        RunOptions {
            env: Some(fail_closed_env.env.clone()),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(1_000),
                ..DispatchOptions::default()
            },
        },
    )
    .await;
    assert_eq!(strict_prompt.exit_code, 2);
    assert!(
        strict_prompt
            .stderr
            .as_deref()
            .unwrap_or_default()
            .starts_with("ACLP blocked this prompt: down-guard: ")
    );
}

#[tokio::test]
async fn live_compaction_session_end_and_token_auth_work_end_to_end() {
    let temp = TempEnv::new("lifecycle");
    let schema = match context_result_schema() {
        Ok(s) => s,
        Err(err) => panic!("schema failed: {err}"),
    };
    let events = Arc::new(Mutex::new(Vec::<(String, String, Option<String>)>::new()));

    let e1 = Arc::clone(&events);
    let e2 = Arc::clone(&events);
    let srv = RunningServer::start(
        Callbacks::new()
            .request(&schema, |_: InputSubmittedParams| async {
                Ok::<_, Infallible>(ContextReply {
                    context: vec![ContextItem {
                        content: "Authenticated memory.".to_owned(),
                    }],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            })
            .notification(move |p: ContextCompactionRequestedParams| {
                if let Ok(mut list) = e1.lock() {
                    list.push((
                        "context.compaction.requested".to_owned(),
                        p.session_id,
                        p.reason,
                    ));
                }
                async { Ok::<_, Infallible>(()) }
            })
            .notification(move |p: SessionEndedParams| {
                if let Ok(mut list) = e2.lock() {
                    list.push(("session.ended".to_owned(), p.session_id, p.reason));
                }
                async { Ok::<_, Infallible>(()) }
            }),
        ServerOptions::new().authorization("Bearer secret-tok"),
    )
    .await;

    if let Err(err) = add_server(
        &temp.env,
        ServerEntry {
            name: "secure".to_owned(),
            endpoint: srv.endpoint.clone(),
            harnesses: HarnessScope::All,
            events: vec![
                "input.submitted".to_owned(),
                "context.compaction.requested".to_owned(),
                "session.ended".to_owned(),
            ],
            requests: vec!["input.submitted".to_owned()],
            auth: ServerAuth::Token,
            on_error: None,
        },
    ) {
        panic!("add secure failed: {err}");
    }

    let missing_auth = run_hook(
        "claude-code",
        "UserPromptSubmit",
        r#"{"session_id":"s-auth","prompt":"hi"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(missing_auth.exit_code, 0);
    let missing_auth_json: Value =
        serde_json::from_str(missing_auth.stdout.as_deref().unwrap_or_default())
            .unwrap_or_else(|e| panic!("missing_auth stdout JSON: {e}"));
    assert!(
        missing_auth_json["systemMessage"]
            .as_str()
            .is_some_and(|s| s.contains("memory offline") && s.contains("no credential")),
        "{missing_auth_json}"
    );
    assert!(
        !missing_auth
            .stdout
            .as_deref()
            .unwrap_or_default()
            .contains("Authenticated memory.")
    );
    let health_no_cred = match load_health(&temp.env) {
        Ok(h) => h,
        Err(err) => panic!("load_health failed: {err}"),
    };
    assert_eq!(health_no_cred.get("secure").map(|e| e.ok), Some(false));

    if let Err(err) = save_file_credential(&temp.env, "secure", &Credential::token("secret-tok")) {
        panic!("save_file_credential failed: {err}");
    }

    let authed = run_hook(
        "qwen-code",
        "UserPromptSubmit",
        r#"{"session_id":"q-9","prompt":"check auth"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(authed.exit_code, 0);
    assert!(
        authed
            .stdout
            .as_deref()
            .unwrap_or_default()
            .contains("Authenticated memory.")
    );

    let compact = run_hook(
        "claude-code",
        "PreCompact",
        r#"{"session_id":"s-9","trigger":"auto"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(compact.exit_code, 0);

    let ended = run_hook(
        "claude-code",
        "SessionEnd",
        r#"{"session_id":"s-9","reason":"exit"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(ended.exit_code, 0);

    srv.shutdown().await;

    let recorded = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        recorded,
        vec![
            (
                "context.compaction.requested".to_owned(),
                "s-9".to_owned(),
                Some("auto".to_owned())
            ),
            (
                "session.ended".to_owned(),
                "s-9".to_owned(),
                Some("exit".to_owned())
            ),
        ]
    );

    let health_ok = match load_health(&temp.env) {
        Ok(h) => h,
        Err(err) => panic!("load_health failed: {err}"),
    };
    assert_eq!(health_ok.get("secure").map(|e| e.ok), Some(true));
}

#[tokio::test]
async fn run_hook_handles_invalid_inputs_without_breaking_harness() {
    let bad_harness = run_hook("nonexistent", "Stop", "{}", RunOptions::default()).await;
    assert_eq!(bad_harness.exit_code, 0);
    assert!(
        bad_harness
            .stderr
            .as_deref()
            .unwrap_or_default()
            .starts_with("usage: aclp-hook <")
    );

    let bad_json = run_hook("claude-code", "Stop", "{not json", RunOptions::default()).await;
    assert_eq!(bad_json.exit_code, 0);
    assert_eq!(
        bad_json.stderr.as_deref(),
        Some("aclp-hook: the hook payload is not JSON\n")
    );
}

#[tokio::test]
async fn live_context_cap_and_harness_event_filtering() {
    let temp = TempEnv::new("cap-filter");
    let schema = match context_result_schema() {
        Ok(s) => s,
        Err(err) => panic!("schema failed: {err}"),
    };
    let big_a = "a".repeat(20_000);
    let big_b = "b".repeat(20_000);
    let big_a_clone = big_a.clone();
    let big_b_clone = big_b.clone();

    let cap_srv = RunningServer::start(
        Callbacks::new().request(&schema, move |_: InputSubmittedParams| {
            let a = big_a_clone.clone();
            let b = big_b_clone.clone();
            async move {
                Ok::<_, Infallible>(ContextReply {
                    context: vec![
                        ContextItem { content: a },
                        ContextItem { content: b },
                        ContextItem {
                            content: "   ".to_owned(),
                        },
                        ContextItem {
                            content: "tail".to_owned(),
                        },
                    ],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            }
        }),
        ServerOptions::new(),
    )
    .await;

    let codex_hits = Arc::new(Mutex::new(0usize));
    let hits_ref = Arc::clone(&codex_hits);
    let codex_only = RunningServer::start(
        Callbacks::new().request(&schema, move |_: InputSubmittedParams| {
            if let Ok(mut n) = hits_ref.lock() {
                *n += 1;
            }
            async {
                Ok::<_, Infallible>(ContextReply {
                    context: vec![ContextItem {
                        content: "codex only".to_owned(),
                    }],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            }
        }),
        ServerOptions::new(),
    )
    .await;

    if let Err(err) = add_server(
        &temp.env,
        ServerEntry {
            name: "cap-srv".to_owned(),
            endpoint: cap_srv.endpoint.clone(),
            harnesses: HarnessScope::Only(vec![HarnessId::ClaudeCode]),
            events: vec!["input.submitted".to_owned()],
            requests: vec!["input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    ) {
        panic!("add cap-srv failed: {err}");
    }
    if let Err(err) = add_server(
        &temp.env,
        ServerEntry {
            name: "codex-only".to_owned(),
            endpoint: codex_only.endpoint.clone(),
            harnesses: HarnessScope::Only(vec![HarnessId::Codex]),
            events: vec!["input.submitted".to_owned()],
            requests: vec!["input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    ) {
        panic!("add codex-only failed: {err}");
    }

    let out = run_hook(
        "claude-code",
        "UserPromptSubmit",
        r#"{"session_id":"s-cap","prompt":"big"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(out.exit_code, 0);
    let parsed: Value = match serde_json::from_str(out.stdout.as_deref().unwrap_or_default()) {
        Ok(v) => v,
        Err(err) => panic!("parse stdout failed: {err}"),
    };
    let injected = parsed["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(
        injected,
        format!(
            "<superaligned-memory>\n- {big_a}\n- tail\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
        )
    );
    assert_eq!(codex_hits.lock().map(|g| *g).unwrap_or(99), 0);

    cap_srv.shutdown().await;
    codex_only.shutdown().await;
}

#[tokio::test]
async fn live_antigravity_install_preserves_siblings_and_delivers_session_turns() {
    let temp = TempEnv::new("antigravity-e2e");
    let config_dir = temp.env.home.join(".gemini").join("config");
    let hooks_path = config_dir.join("hooks.json");
    if let Err(err) = fs::create_dir_all(&config_dir) {
        panic!("create config dir failed: {err}");
    }
    let sibling = json!({
        "PostToolUse": [{
            "matcher": "run_command",
            "hooks": [{ "type": "command", "command": "./lint.sh", "timeout": 10 }]
        }]
    });
    if let Err(err) = fs::write(
        &hooks_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&json!({ "lint-checker": sibling })).unwrap_or_default()
        ),
    ) {
        panic!("seed hooks.json failed: {err}");
    }

    let p = plan(HarnessId::Antigravity, &temp.env, &PlanOptions::default());
    let first = match install(&p) {
        Ok(c) => c,
        Err(err) => panic!("first install failed: {err}"),
    };
    assert!(first.iter().any(|c| c.action != ChangeAction::Unchanged));
    let after_first = fs::read_to_string(&hooks_path).unwrap_or_default();

    let second = match install(&p) {
        Ok(c) => c,
        Err(err) => panic!("second install failed: {err}"),
    };
    assert!(second.iter().all(|c| c.action == ChangeAction::Unchanged));
    assert_eq!(
        fs::read_to_string(&hooks_path).unwrap_or_default(),
        after_first
    );
    let parsed_hooks: Value = serde_json::from_str(&after_first).unwrap_or(Value::Null);
    assert_eq!(parsed_hooks["lint-checker"], sibling);
    assert!(parsed_hooks["aclp"]["PreInvocation"].is_array());
    assert!(parsed_hooks["aclp"].get("PreToolUse").is_none());
    let post_matchers: Vec<&str> = parsed_hooks["aclp"]["PostToolUse"]
        .as_array()
        .unwrap_or_else(|| panic!("PostToolUse must be an array"))
        .iter()
        .filter_map(|entry| entry["matcher"].as_str())
        .collect();
    assert!(!post_matchers.contains(&"*"));
    assert!(post_matchers.contains(&"run_command"));
    assert!(parsed_hooks["aclp"]["Stop"].is_array());

    let ctx_schema = match context_result_schema() {
        Ok(s) => s,
        Err(err) => panic!("context schema failed: {err}"),
    };
    let tool_schema = match tool_guard_result_schema() {
        Ok(s) => s,
        Err(err) => panic!("tool schema failed: {err}"),
    };
    let captured_inputs = Arc::new(Mutex::new(Vec::<(String, Option<Value>)>::new()));
    let captured_tools = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_models = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_runs = Arc::new(Mutex::new(Vec::<String>::new()));

    let in_sink = Arc::clone(&captured_inputs);
    let tool_sink = Arc::clone(&captured_tools);
    let model_sink = Arc::clone(&captured_models);
    let run_sink = Arc::clone(&captured_runs);

    let srv = RunningServer::start(
        Callbacks::new()
            .request(&ctx_schema, move |p: InputSubmittedParams| {
                if let Ok(mut list) = in_sink.lock() {
                    list.push((p.session_id, p.structured_content));
                }
                async {
                    Ok::<_, Infallible>(ContextReply {
                        context: vec![ContextItem {
                            content: "Antigravity recalled fact.".to_owned(),
                        }],
                        warnings: Vec::new(),
                        notices: Vec::new(),
                    })
                }
            })
            .request(&tool_schema, |p: ToolRequestedParams| async move {
                let cmd = p
                    .call
                    .arguments
                    .get("CommandLine")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let reply = if cmd.contains("rm -rf") {
                    ToolGuardReply {
                        decision: Some(ToolDecision::Deny),
                        reason: Some("blocked rm".to_owned()),
                        context: Vec::new(),
                    }
                } else {
                    ToolGuardReply {
                        decision: Some(ToolDecision::Allow),
                        reason: None,
                        context: Vec::new(),
                    }
                };
                Ok::<_, Infallible>(reply)
            })
            .notification(move |p: ToolFinishedParams| {
                if let Ok(mut list) = tool_sink.lock() {
                    list.push(p.call.name);
                }
                async { Ok::<_, Infallible>(()) }
            })
            .notification(move |p: ModelFinishedParams| {
                if let ModelCompletion::Succeeded { output: Some(out) } = p.outcome
                    && let Some(ContentBlock::Text { text }) = out.content.first()
                    && let Ok(mut list) = model_sink.lock()
                {
                    list.push(text.clone());
                }
                async { Ok::<_, Infallible>(()) }
            })
            .notification(move |p: RunFinishedParams| {
                if let Ok(mut list) = run_sink.lock() {
                    list.push(p.session_id);
                }
                async { Ok::<_, Infallible>(()) }
            }),
        ServerOptions::new(),
    )
    .await;

    if let Err(err) = add_server(
        &temp.env,
        ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: srv.endpoint.clone(),
            harnesses: HarnessScope::Only(vec![HarnessId::Antigravity]),
            events: vec![
                "input.submitted".to_owned(),
                "tool.requested".to_owned(),
                "tool.finished".to_owned(),
                "model.finished".to_owned(),
                "run.finished".to_owned(),
            ],
            requests: vec!["input.submitted".to_owned(), "tool.requested".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    ) {
        panic!("add_server failed: {err}");
    }

    let hook_env = HookEnv::with_paths(&temp.env.home, &config_dir);

    let pre_inv = run_hook(
        "antigravity",
        "PreInvocation",
        r#"{"conversationId":"ag-live","workspacePaths":["/Users/alice/repos/superaligned"],"lastUserInput":"Check deploy"}"#,
        RunOptions {
            env: Some(hook_env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(pre_inv.exit_code, 0);
    let pre_inv_json: Value =
        serde_json::from_str(pre_inv.stdout.as_deref().unwrap_or_default()).unwrap_or(Value::Null);
    let injected = pre_inv_json["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap_or_default();
    assert!(
        injected.contains("Antigravity recalled fact."),
        "{injected}"
    );

    let allow_tool = run_hook(
        "antigravity",
        "PreToolUse",
        r#"{"conversationId":"ag-live","toolCall":{"id":"tc-1","name":"run_command","args":{"CommandLine":"cargo test"}}}"#,
        RunOptions {
            env: Some(hook_env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(allow_tool.exit_code, 0);
    let allow_json: Value = serde_json::from_str(allow_tool.stdout.as_deref().unwrap_or_default())
        .unwrap_or(Value::Null);
    assert_eq!(allow_json, json!({ "decision": "allow" }));

    let deny_tool = run_hook(
        "antigravity",
        "PreToolUse",
        r#"{"conversationId":"ag-live","toolCall":{"id":"tc-2","name":"run_command","args":{"CommandLine":"rm -rf /tmp/x"}}}"#,
        RunOptions {
            env: Some(hook_env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(deny_tool.exit_code, 0);
    let deny_json: Value = serde_json::from_str(deny_tool.stdout.as_deref().unwrap_or_default())
        .unwrap_or(Value::Null);
    assert_eq!(
        deny_json,
        json!({
            "decision": "deny",
            "reason": "ACLP blocked this tool: superaligned: blocked rm"
        })
    );

    let post_tool = run_hook(
        "antigravity",
        "PostToolUse",
        r#"{"conversationId":"ag-live","toolCall":{"id":"tc-1","name":"run_command","args":{"CommandLine":"cargo test"}},"toolOutput":"ok"}"#,
        RunOptions {
            env: Some(hook_env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(post_tool.exit_code, 0);
    assert_eq!(post_tool.stdout.as_deref(), Some("{}\n"));

    let tx_path = temp.root.join("ag-transcript.jsonl");
    if let Err(err) = fs::write(
        &tx_path,
        concat!(
            "{\"step_index\":0,\"source\":\"USER\",\"type\":\"USER_INPUT\",\"content\":\"Check deploy\"}\n",
            "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"response\":\"All tests pass.\"}\n"
        ),
    ) {
        panic!("write transcript failed: {err}");
    }
    let stop_payload = json!({
        "conversationId": "ag-live",
        "terminationReason": "NO_TOOL_CALL",
        "transcriptPath": tx_path.to_string_lossy()
    })
    .to_string();
    let stop = run_hook(
        "antigravity",
        "Stop",
        &stop_payload,
        RunOptions {
            env: Some(hook_env),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(stop.exit_code, 0);
    assert_eq!(stop.stdout.as_deref(), Some("{}\n"));

    srv.shutdown().await;

    let inputs = captured_inputs
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    assert_eq!(
        inputs,
        vec![(
            "ag-live".to_owned(),
            Some(json!({
                "cwd": "/Users/alice/repos/superaligned",
                "repo": "superaligned"
            }))
        )]
    );
    let tools = captured_tools.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(tools, vec!["run_command".to_owned()]);
    let models = captured_models
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    assert_eq!(models, vec!["All tests pass.".to_owned()]);
    let runs = captured_runs.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(runs, vec!["ag-live".to_owned()]);
}

#[tokio::test]
async fn live_mid_turn_requests_collect_context_for_session_start_pre_and_post_tool_use() {
    let temp = TempEnv::new("mid-turn-context");
    let ctx_schema = context_result_schema().unwrap_or_else(|e| panic!("{e}"));
    let tool_schema = tool_guard_result_schema().unwrap_or_else(|e| panic!("{e}"));

    let srv = RunningServer::start(
        Callbacks::new()
            .request(&ctx_schema, |_: aclp::events::SessionStartedParams| async {
                Ok::<_, Infallible>(ContextReply {
                    context: vec![ContextItem {
                        content: "SessionStart curated note.".to_owned(),
                    }],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            })
            .request(&tool_schema, |_: ToolRequestedParams| async {
                Ok::<_, Infallible>(ToolGuardReply {
                    decision: None,
                    reason: None,
                    context: vec![ContextItem {
                        content: "PreToolUse curated guardrail.".to_owned(),
                    }],
                })
            })
            .request(&ctx_schema, |p: ToolFinishedParams| async move {
                let text = match p.outcome {
                    aclp::events::ToolCompletion::Failed { .. } => {
                        "PostToolUseFailure curated hint."
                    }
                    _ => "PostToolUse curated hint.",
                };
                Ok::<_, Infallible>(ContextReply {
                    context: vec![ContextItem {
                        content: text.to_owned(),
                    }],
                    warnings: Vec::new(),
                    notices: Vec::new(),
                })
            }),
        ServerOptions::new(),
    )
    .await;

    add_server(
        &temp.env,
        ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: srv.endpoint.clone(),
            harnesses: HarnessScope::All,
            events: vec![
                "session.started".to_owned(),
                "input.submitted".to_owned(),
                "tool.requested".to_owned(),
                "tool.finished".to_owned(),
            ],
            requests: vec![
                "session.started".to_owned(),
                "input.submitted".to_owned(),
                "tool.requested".to_owned(),
                "tool.finished".to_owned(),
            ],
            auth: ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("add_server: {e}"));

    let ss = run_hook(
        "claude-code",
        "SessionStart",
        r#"{"session_id":"cc-mid","cwd":"/tmp/app"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(ss.exit_code, 0);
    let ss_json: Value =
        serde_json::from_str(ss.stdout.as_deref().unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!(
        ss_json["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    assert!(
        ss_json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("SessionStart curated note.")),
        "{ss_json}"
    );

    let pre = run_hook(
        "claude-code",
        "PreToolUse",
        r#"{"session_id":"cc-mid","tool_name":"Bash","tool_input":{"command":"cargo test"}}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(pre.exit_code, 0);
    let pre_json: Value =
        serde_json::from_str(pre.stdout.as_deref().unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!(
        pre_json["hookSpecificOutput"]["hookEventName"],
        "PreToolUse"
    );
    assert!(
        pre_json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("PreToolUse curated guardrail.")),
        "{pre_json}"
    );

    let post = run_hook(
        "claude-code",
        "PostToolUse",
        r#"{"session_id":"cc-mid","tool_name":"Write","tool_input":{"file_path":"a.rs"}}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(post.exit_code, 0);
    let post_json: Value =
        serde_json::from_str(post.stdout.as_deref().unwrap_or_default()).unwrap_or(Value::Null);
    assert_eq!(
        post_json["hookSpecificOutput"]["hookEventName"],
        "PostToolUse"
    );
    assert!(
        post_json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("PostToolUse curated hint.")),
        "{post_json}"
    );

    let post_fail = run_hook(
        "claude-code",
        "PostToolUseFailure",
        r#"{"session_id":"cc-mid","tool_name":"Bash","tool_input":{"command":"cargo test"},"error":"exit 1"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(post_fail.exit_code, 0);
    let post_fail_json: Value =
        serde_json::from_str(post_fail.stdout.as_deref().unwrap_or_default())
            .unwrap_or(Value::Null);
    assert_eq!(
        post_fail_json["hookSpecificOutput"]["hookEventName"],
        "PostToolUseFailure"
    );
    assert!(
        post_fail_json["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("PostToolUseFailure curated hint.")),
        "{post_fail_json}"
    );

    let ag_ss = run_hook(
        "antigravity",
        "SessionStart",
        r#"{"conversationId":"ag-mid","cwd":"/tmp/app"}"#,
        RunOptions {
            env: Some(temp.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(ag_ss.exit_code, 0);
    let ag_ss_json: Value =
        serde_json::from_str(ag_ss.stdout.as_deref().unwrap_or_default()).unwrap_or(Value::Null);
    assert!(
        ag_ss_json["injectSteps"][0]["systemMessage"]["systemMessage"]
            .as_str()
            .is_some_and(|s| s.contains("SessionStart curated note.")),
        "{ag_ss_json}"
    );

    srv.shutdown().await;
}

#[tokio::test]
async fn live_offline_prompt_emits_system_message_and_reply_warnings_preserve_health_and_context() {
    let offline_env = TempEnv::new("offline-prompt");
    add_server(
        &offline_env.env,
        ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: "http://127.0.0.1:9/aclp".to_owned(),
            harnesses: HarnessScope::All,
            events: vec!["session.started".to_owned(), "input.submitted".to_owned()],
            requests: vec!["session.started".to_owned(), "input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("add offline server failed: {e}"));

    for (event, payload) in [
        (
            "UserPromptSubmit",
            r#"{"session_id":"s-off","prompt":"Explain our deploy workflow"}"#,
        ),
        ("SessionStart", r#"{"session_id":"s-off"}"#),
    ] {
        let out = run_hook(
            "claude-code",
            event,
            payload,
            RunOptions {
                env: Some(offline_env.env.clone()),
                dispatch: DispatchOptions {
                    request_timeout_ms: Some(1_000),
                    ..DispatchOptions::default()
                },
            },
        )
        .await;
        assert_eq!(out.exit_code, 0, "{event}");
        let parsed: Value = serde_json::from_str(out.stdout.as_deref().unwrap_or_default())
            .unwrap_or_else(|e| panic!("{event} invalid stdout JSON: {e}"));
        let sys = parsed["systemMessage"].as_str().unwrap_or_default();
        assert!(sys.contains("memory offline"), "{event}: {parsed}");
        assert!(sys.contains("superaligned status"), "{event}: {parsed}");
        let ctx = parsed["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default();
        assert_eq!(parsed["hookSpecificOutput"]["hookEventName"], event);
        assert!(ctx.contains("memory offline"), "{event}: {parsed}");
        assert!(!ctx.contains('\n'), "{event}: {ctx}");
    }

    let degraded_env = TempEnv::new("degraded-warning");
    let schema = context_result_schema().unwrap_or_else(|e| panic!("{e}"));
    let warning = "embeddings backend slow or unreachable; recall is keyword-only (BM25); run `superaligned status`";
    let srv = RunningServer::start(
        Callbacks::new().request(&schema, move |_: InputSubmittedParams| async move {
            Ok::<_, Infallible>(ContextReply {
                context: vec![ContextItem {
                    content: "Keyword recalled fact.".to_owned(),
                }],
                warnings: vec![warning.to_owned()],
                notices: vec!["Memory changed: a is now b".to_owned()],
            })
        }),
        ServerOptions::new(),
    )
    .await;

    add_server(
        &degraded_env.env,
        ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: srv.endpoint.clone(),
            harnesses: HarnessScope::All,
            events: vec!["input.submitted".to_owned()],
            requests: vec!["input.submitted".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("add degraded server failed: {e}"));

    let out = run_hook(
        "claude-code",
        "UserPromptSubmit",
        r#"{"session_id":"s-deg","prompt":"Explain our deploy workflow"}"#,
        RunOptions {
            env: Some(degraded_env.env.clone()),
            dispatch: DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(out.exit_code, 0);
    let parsed: Value = serde_json::from_str(out.stdout.as_deref().unwrap_or_default())
        .unwrap_or_else(|e| panic!("invalid stdout JSON: {e}"));
    let sys = parsed["systemMessage"].as_str().unwrap_or_default();
    assert!(sys.starts_with("memory degraded: "), "{parsed}");
    assert!(sys.contains("superaligned:"), "{parsed}");
    assert!(sys.contains("BM25"), "{parsed}");
    assert!(sys.contains("superaligned status"), "{parsed}");
    assert!(sys.ends_with("\nMemory changed: a is now b"), "{parsed}");
    let ctx = parsed["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(ctx.contains("Keyword recalled fact."), "{parsed}");
    assert!(!ctx.contains("Memory changed"), "{parsed}");

    let health = load_health(&degraded_env.env).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(health.get("superaligned").map(|e| e.ok), Some(true));
    assert_eq!(
        health.get("superaligned").and_then(|e| e.error.as_deref()),
        None
    );

    let log_raw = fs::read_to_string(degraded_env.env.hook_log_path())
        .unwrap_or_else(|e| panic!("read hook log failed: {e}"));
    let log_entries: Vec<Value> = log_raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}")))
        .collect();
    assert_eq!(log_entries.len(), 1, "{log_entries:?}");
    assert_eq!(log_entries[0]["outcome"], "ok");
    assert!(log_entries[0]["error"].is_null(), "{log_entries:?}");

    srv.shutdown().await;
}

#[tokio::test]
async fn session_start_flushes_workspace_changed_before_session_started() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind failed: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let order: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let order_srv = Arc::clone(&order);

    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let order_conn = Arc::clone(&order_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16_384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let body_in = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
                let rpc: Value = serde_json::from_str(body_in).unwrap_or(Value::Null);
                let method = rpc["method"].as_str().unwrap_or_default().to_owned();
                if method == "workspace.changed" {
                    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                }
                if let Ok(mut list) = order_conn.lock() {
                    list.push(method.clone());
                }
                let response = match rpc.get("id").cloned() {
                    Some(req_id) => {
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "context": [{ "content": "Workspace aware." }] }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    None => {
                        "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = sock.write_all(response.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let env = TempEnv::new("ws-flush-order");
    add_server(
        &env.env,
        ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: format!("http://{addr}/aclp"),
            harnesses: HarnessScope::All,
            events: vec!["workspace.changed".to_owned(), "session.started".to_owned()],
            requests: vec!["session.started".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("add server failed: {e}"));

    let out = run_hook(
        "claude-code",
        "SessionStart",
        r#"{"session_id":"s-order","cwd":"/work/orbit"}"#,
        RunOptions {
            env: Some(env.env.clone()),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(2_000),
                ..DispatchOptions::default()
            },
        },
    )
    .await;
    assert_eq!(out.exit_code, 0, "{:?}", out.stderr);
    let _ = srv.await;
    let seen = order.lock().map(|l| l.clone()).unwrap_or_default();
    assert_eq!(seen, vec!["workspace.changed", "session.started"]);
    assert!(
        out.stdout
            .as_deref()
            .is_some_and(|s| s.contains("Workspace aware.")),
        "{:?}",
        out.stdout
    );
}

#[tokio::test]
async fn session_start_shares_timeout_budget_with_workspace_flush() {
    use tokio::io::AsyncReadExt as _;

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind failed: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);

    let srv = tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        let mut buf = vec![0u8; 16_384];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let raw = String::from_utf8_lossy(&buf[..n]);
        let body_in = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
        let rpc: Value = serde_json::from_str(body_in).unwrap_or(Value::Null);
        if let Ok(mut list) = seen_srv.lock() {
            list.push(rpc["method"].as_str().unwrap_or_default().to_owned());
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    });

    let env = TempEnv::new("ws-shared-deadline");
    add_server(
        &env.env,
        ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: format!("http://{addr}/aclp"),
            harnesses: HarnessScope::All,
            events: vec!["workspace.changed".to_owned(), "session.started".to_owned()],
            requests: vec!["session.started".to_owned()],
            auth: ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("add server failed: {e}"));

    let started = std::time::Instant::now();
    let out = run_hook(
        "claude-code",
        "SessionStart",
        r#"{"session_id":"s-timeout","cwd":"/work/orbit"}"#,
        RunOptions {
            env: Some(env.env.clone()),
            dispatch: DispatchOptions {
                request_timeout_ms: Some(500),
                ..DispatchOptions::default()
            },
        },
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(out.exit_code, 0, "{:?}", out.stderr);
    assert!(
        elapsed < std::time::Duration::from_millis(900),
        "exceeded single timeout budget: {elapsed:?}"
    );
    srv.abort();
    let methods = seen.lock().map(|l| l.clone()).unwrap_or_default();
    assert_eq!(methods, vec!["workspace.changed"]);
}
