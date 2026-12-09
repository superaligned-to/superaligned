use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use aclp::events::{
    AgentFinishedParams, AgentStartedParams, ContextCompactionRequestedParams,
    InputSubmittedParams, ModelFinishedParams, RunCompletion, RunFinishedParams,
    SessionEndedParams, SessionStartedParams, ToolFinishedParams, ToolRequestedParams,
};
use aclp::{Callbacks, Client, ClientOptions, Server, ServerOptions};
use aclp_hooks::adapters::command::{LIVE_LOOP_GUIDANCE, MAX_OUTPUT_BYTES, format_context};
use aclp_hooks::{
    ALL_HARNESSES, AclpEvent, HarnessId, HookEnv, HookOutput, Outcome, Support, adapter_for,
    all_adapters,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Debug, Deserialize)]
struct FixtureCase {
    event: String,
    payload: Value,
    methods: Vec<String>,
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn read_fixture(name: &str) -> String {
    match fs::read_to_string(fixture_path(name)) {
        Ok(text) => text,
        Err(err) => panic!("failed reading fixture {name}: {err}"),
    }
}

fn parse_json<T: serde::de::DeserializeOwned>(raw: &str) -> T {
    match serde_json::from_str(raw) {
        Ok(val) => val,
        Err(err) => panic!("invalid fixture JSON: {err}"),
    }
}

async fn send_over_aclp(client: &Client, event: &AclpEvent) {
    let res = match event {
        AclpEvent::SessionStarted(p) => client.notify(p),
        AclpEvent::SessionEnded(p) => client.notify(p),
        AclpEvent::InputSubmitted(p) => client.notify(p),
        AclpEvent::ToolRequested(p) => client.notify(p),
        AclpEvent::ToolFinished(p) => client.notify(p),
        AclpEvent::ContextCompactionRequested(p) => client.notify(p),
        AclpEvent::ModelFinished(p) => client.notify(p),
        AclpEvent::AgentStarted(p) => client.notify(p),
        AclpEvent::AgentFinished(p) => client.notify(p),
        AclpEvent::RunFinished(p) => client.notify(p),
    };
    if let Err(err) = res {
        panic!("ACLP client rejected {}: {err}", event.method());
    }
}

fn all_events_callbacks(seen: Arc<Mutex<Vec<&'static str>>>) -> Callbacks {
    let record = move |method: &'static str| {
        let sink = Arc::clone(&seen);
        move || {
            if let Ok(mut list) = sink.lock() {
                list.push(method);
            }
        }
    };
    let s1 = record("session.started");
    let s2 = record("session.ended");
    let s3 = record("input.submitted");
    let s4 = record("tool.requested");
    let s5 = record("tool.finished");
    let s6 = record("context.compaction.requested");
    let s7 = record("model.finished");
    let s8 = record("agent.started");
    let s9 = record("agent.finished");
    let s10 = record("run.finished");

    Callbacks::new()
        .notification(move |_: SessionStartedParams| {
            s1();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: SessionEndedParams| {
            s2();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: InputSubmittedParams| {
            s3();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: ToolRequestedParams| {
            s4();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: ToolFinishedParams| {
            s5();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: ContextCompactionRequestedParams| {
            s6();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: ModelFinishedParams| {
            s7();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: AgentStartedParams| {
            s8();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: AgentFinishedParams| {
            s9();
            async { Ok::<_, Infallible>(()) }
        })
        .notification(move |_: RunFinishedParams| {
            s10();
            async { Ok::<_, Infallible>(()) }
        })
}

#[test]
fn all_27_harnesses_are_registered_with_metadata() {
    assert_eq!(ALL_HARNESSES.len(), 27);
    let adapters = all_adapters();
    assert_eq!(adapters.len(), 27);
    for (idx, harness) in ALL_HARNESSES.iter().enumerate() {
        let adapter = adapters[idx];
        assert_eq!(adapter.id(), *harness);
        assert_eq!(HarnessId::parse(harness.as_str()), Some(*harness));
        assert!(!adapter.name().is_empty());
        assert!(!adapter.events().is_empty());
    }
}

#[tokio::test]
async fn every_events_json_fixture_maps_and_validates_against_aclp_schema() {
    let raw = read_fixture("events.json");
    let fixtures: BTreeMap<String, Vec<FixtureCase>> = parse_json(&raw);
    assert_eq!(fixtures.len(), 23);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(err) => panic!("bind failed: {err}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(err) => panic!("local_addr failed: {err}"),
    };
    let server = match Server::new(
        all_events_callbacks(Arc::clone(&seen)),
        ServerOptions::new(),
    ) {
        Ok(s) => s,
        Err(err) => panic!("server init failed: {err}"),
    };
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(server.serve(listener, async {
        let _ = stop_rx.await;
    }));

    let client = match Client::new(ClientOptions::new(format!("http://{addr}/aclp"))) {
        Ok(c) => c,
        Err(err) => panic!("client init failed: {err}"),
    };

    let env = HookEnv::with_paths("/tmp/aclp-parity-home", "/tmp/aclp-parity-cwd");
    let mut total_cases = 0usize;
    let mut total_messages = 0usize;

    for (harness_name, cases) in &fixtures {
        let Some(harness) = HarnessId::parse(harness_name) else {
            panic!("unknown harness in fixture: {harness_name}");
        };
        let adapter = adapter_for(harness);
        for case in cases {
            total_cases += 1;
            assert!(
                adapter.events().contains(&case.event.as_str()),
                "{harness_name} missing event {}",
                case.event
            );
            let messages = adapter.map_event(&case.event, &case.payload, Some(&env));
            let actual_methods: Vec<&str> = messages.iter().map(|m| m.method()).collect();
            assert_eq!(
                actual_methods, case.methods,
                "method mismatch for {harness_name} {}",
                case.event
            );
            for msg in &messages {
                total_messages += 1;
                send_over_aclp(&client, &msg.event).await;
            }
        }
        if let Err(err) = client.flush().await {
            panic!("ACLP server rejected fixture messages for {harness_name}: {err}");
        }
    }

    let _ = stop_tx.send(());
    let _ = serve_task.await;

    assert!(total_cases >= 75, "expected >=75 cases, got {total_cases}");
    let received = seen.lock().map(|g| g.len()).unwrap_or(0);
    assert_eq!(received, total_messages);
}

#[test]
fn prompt_hooks_render_context_and_blocks_natively() {
    let context = Outcome {
        context: vec!["Remembered: small PRs.".to_owned()],
        blocked: None,
        ..Outcome::default()
    };
    let expected_context = format_context(&context);
    assert_eq!(
        expected_context,
        format!(
            "<superaligned-memory>\n- Remembered: small PRs.\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
        )
    );
    let expected_context_json = match serde_json::to_string(&expected_context) {
        Ok(s) => s,
        Err(err) => panic!("serialize expected context failed: {err}"),
    };
    let blocked = Outcome {
        context: Vec::new(),
        blocked: Some("memory: timeout".to_owned()),
        ..Outcome::default()
    };
    let payload = json!({ "transformedPrompt": "Fix CI" });

    let cases: &[(HarnessId, &str, String, i32)] = &[
        (
            HarnessId::ClaudeCode,
            "UserPromptSubmit",
            "\"hookEventName\":\"UserPromptSubmit\"".to_owned(),
            2,
        ),
        (
            HarnessId::Codex,
            "UserPromptSubmit",
            format!("\"additionalContext\":{expected_context_json}"),
            2,
        ),
        (
            HarnessId::GeminiCli,
            "BeforeAgent",
            "\"hookEventName\":\"BeforeAgent\"".to_owned(),
            2,
        ),
        (
            HarnessId::QwenCode,
            "UserPromptSubmit",
            "\"additionalContext\"".to_owned(),
            2,
        ),
        (
            HarnessId::Droid,
            "UserPromptSubmit",
            "\"additionalContext\"".to_owned(),
            2,
        ),
        (
            HarnessId::DevinCli,
            "UserPromptSubmit",
            "\"additionalContext\"".to_owned(),
            2,
        ),
        (
            HarnessId::Openhands,
            "UserPromptSubmit",
            "\"additionalContext\"".to_owned(),
            2,
        ),
        (
            HarnessId::Continue,
            "UserPromptSubmit",
            "\"additionalContext\"".to_owned(),
            2,
        ),
        (
            HarnessId::Antigravity,
            "PreInvocation",
            format!(
                "\"injectSteps\":[{{\"systemMessage\":{{\"systemMessage\":{expected_context_json}}}}}]"
            ),
            0,
        ),
        (
            HarnessId::Moltis,
            "BeforeLLMCall",
            "\"action\":\"modify\"".to_owned(),
            1,
        ),
        (
            HarnessId::KiroCli,
            "PromptSubmit",
            format!("{expected_context}\n"),
            0,
        ),
        (
            HarnessId::CopilotCli,
            "userPromptTransformed",
            "\"modifiedTransformedPrompt\"".to_owned(),
            0,
        ),
        (
            HarnessId::Hermes,
            "pre_llm_call",
            format!("{{\"context\":{expected_context_json}}}\n"),
            0,
        ),
    ];

    for (harness, event, needle, blocked_exit) in cases {
        let adapter = adapter_for(*harness);
        let rendered_ctx = adapter.render(event, &context, Some(&payload));
        assert_eq!(rendered_ctx.exit_code, 0, "{harness}");
        let stdout = rendered_ctx.stdout.unwrap_or_default();
        assert!(
            stdout.contains(needle.as_str()),
            "{harness} stdout {stdout:?} missing {needle:?}"
        );
        assert!(
            stdout.contains("<superaligned-memory>")
                && stdout.contains("Remembered: small PRs.")
                && stdout.contains("recall_run")
                && stdout.contains("graph_apply"),
            "{harness} stdout {stdout:?} missing framed live-loop memory block"
        );
        let rendered_block = adapter.render(event, &blocked, Some(&payload));
        assert_eq!(rendered_block.exit_code, *blocked_exit, "{harness}");
        assert_eq!(
            adapter.render("SessionEnd", &context, Some(&payload)),
            HookOutput::ok(),
            "{harness} SessionEnd should be quiet"
        );
    }

    let copilot_out = adapter_for(HarnessId::CopilotCli)
        .render("userPromptTransformed", &context, Some(&payload))
        .stdout
        .unwrap_or_default();
    let copilot_val: Value = parse_json(&copilot_out);
    assert_eq!(
        copilot_val,
        json!({
            "modifiedTransformedPrompt": format!("{expected_context}\n\nFix CI")
        })
    );

    let hermes_block = adapter_for(HarnessId::Hermes).render("pre_llm_call", &blocked, None);
    assert_eq!(
        hermes_block.stdout.as_deref(),
        Some("{\"blocked\":\"memory: timeout\"}\n")
    );

    let ag_block_raw = adapter_for(HarnessId::Antigravity)
        .render("PreInvocation", &blocked, None)
        .stdout
        .unwrap_or_default();
    let ag_block: Value = parse_json(&ag_block_raw);
    assert_eq!(
        ag_block,
        json!({
            "injectSteps": [{
                "errorMessage": {
                    "userMessage": "ACLP blocked this prompt: memory: timeout"
                }
            }],
            "terminationBehavior": "terminate"
        })
    );

    assert_eq!(
        adapter_for(HarnessId::Antigravity)
            .render("PostToolUse", &context, None)
            .stdout
            .as_deref(),
        Some("{}\n")
    );

    let moltis_payload = json!({
        "event": "BeforeLLMCall",
        "messages": [{ "role": "user", "content": "Ship it" }]
    });
    let moltis_raw = adapter_for(HarnessId::Moltis)
        .render("dispatch", &context, Some(&moltis_payload))
        .stdout
        .unwrap_or_default();
    let moltis_val: Value = parse_json(&moltis_raw);
    assert_eq!(
        moltis_val,
        json!({
            "action": "modify",
            "data": {
                "messages": [
                    { "role": "system", "content": expected_context },
                    { "role": "user", "content": "Ship it" }
                ]
            }
        })
    );
}

#[test]
fn observe_only_harnesses_never_inject_context_or_guard_prompts() {
    let raw = read_fixture("events.json");
    let fixtures: BTreeMap<String, Vec<FixtureCase>> = parse_json(&raw);
    let context = Outcome {
        context: vec!["Remembered: small PRs.".to_owned()],
        blocked: None,
        ..Outcome::default()
    };

    for harness in [
        HarnessId::Cursor,
        HarnessId::Windsurf,
        HarnessId::Auggie,
        HarnessId::Goose,
    ] {
        let adapter = adapter_for(harness);
        assert_eq!(adapter.support(), Support::Observe);
        let Some(prompt_case) = fixtures.get(harness.as_str()).and_then(|list| {
            list.iter()
                .find(|c| c.methods.first().map(String::as_str) == Some("input.submitted"))
        }) else {
            panic!("missing input.submitted fixture for {harness}");
        };
        let msgs = adapter.map_event(&prompt_case.event, &prompt_case.payload, None);
        assert_eq!(msgs.len(), 1);
        assert!(!msgs[0].guarded, "{harness} prompt must not be guarded");
        let rendered = adapter.render(&prompt_case.event, &context, None);
        assert!(
            !rendered.stdout.unwrap_or_default().contains("Remembered"),
            "{harness} must not emit context"
        );
    }

    assert_eq!(
        adapter_for(HarnessId::Cursor)
            .render("beforeSubmitPrompt", &context, None)
            .stdout
            .as_deref(),
        Some("{\"continue\":true}\n")
    );
    assert_eq!(adapter_for(HarnessId::Crush).support(), Support::Observe);
}

#[test]
fn kiro_reads_user_prompt_from_env_when_stdin_omits_it() {
    let env =
        HookEnv::with_paths("/tmp/h", "/tmp/c").with_var("USER_PROMPT", "From the environment");
    let msgs = adapter_for(HarnessId::KiroCli).map_event(
        "PromptSubmit",
        &json!({ "session_id": "k-1" }),
        Some(&env),
    );
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].method(), "input.submitted");
    let val = match msgs[0].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    assert_eq!(
        val,
        json!({
            "sessionId": "k-1",
            "content": [{ "type": "text", "text": "From the environment" }],
            "structuredContent": { "cwd": "/tmp/c", "repo": "c" }
        })
    );
}

#[test]
fn claude_code_and_codex_transcript_usage_and_clipping_match_spec() {
    let claude_tx = fixture_path("claude-transcript.jsonl")
        .to_string_lossy()
        .into_owned();
    let raw = read_fixture("claude-code.json")
        .replace("@@TRANSCRIPT@@", &claude_tx)
        .replace("@@AGENT_TRANSCRIPT@@", &claude_tx);
    let payloads: BTreeMap<String, Value> = parse_json(&raw);

    let claude = adapter_for(HarnessId::ClaudeCode);
    let mut mapped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for event in claude.events() {
        let Some(payload) = payloads.get(*event) else {
            panic!("missing claude-code.json event {event}");
        };
        let msgs = claude.map_event(event, payload, None);
        mapped.insert(event, msgs.iter().map(|m| m.method()).collect());
    }
    assert_eq!(mapped["SessionStart"], vec!["session.started"]);
    assert_eq!(mapped["UserPromptSubmit"], vec!["input.submitted"]);
    assert_eq!(mapped["PreToolUse"], vec!["tool.requested"]);
    assert_eq!(mapped["PostToolUse"], vec!["tool.finished"]);
    assert_eq!(mapped["PostToolUseFailure"], vec!["tool.finished"]);
    assert_eq!(mapped["PreCompact"], vec!["context.compaction.requested"]);
    assert_eq!(mapped["SubagentStart"], vec!["agent.started"]);
    assert_eq!(
        mapped["SubagentStop"],
        vec!["agent.finished", "model.finished", "model.finished"]
    );
    assert_eq!(
        mapped["Stop"],
        vec!["run.finished", "model.finished", "model.finished"]
    );
    assert_eq!(mapped["SessionEnd"], vec!["session.ended"]);

    let stop_msgs = claude.map_event("Stop", &payloads["Stop"], None);
    let usage_json: Vec<Value> = stop_msgs
        .iter()
        .filter(|m| m.method() == "model.finished")
        .map(|m| match m.event.to_value() {
            Ok(v) => v,
            Err(err) => panic!("serialize failed: {err}"),
        })
        .collect();
    assert_eq!(
        usage_json,
        vec![
            json!({
                "sessionId": "s-1",
                "model": { "name": "claude-opus-5-5" },
                "modelCallId": "msg_a",
                "outcome": { "status": "succeeded" },
                "usage": { "inputTokens": 2103, "outputTokens": 55, "cachedInputTokens": 2000 }
            }),
            json!({
                "sessionId": "s-1",
                "model": { "name": "claude-opus-5-5" },
                "modelCallId": "msg_b",
                "outcome": { "status": "succeeded" },
                "usage": { "inputTokens": 2105, "outputTokens": 12, "cachedInputTokens": 2100 }
            }),
        ]
    );

    let long_output = "x".repeat(MAX_OUTPUT_BYTES * 2);
    let mut big_payload = payloads["PostToolUse"].clone();
    big_payload["tool_response"] = Value::String(long_output);
    let clipped = claude.map_event("PostToolUse", &big_payload, None);
    let clipped_val = match clipped[0].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    let text = clipped_val["outcome"]["output"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert_eq!(text.len(), MAX_OUTPUT_BYTES);

    let codex_tx = fixture_path("codex-transcript.jsonl")
        .to_string_lossy()
        .into_owned();
    let codex_msgs = adapter_for(HarnessId::Codex).map_event(
        "Stop",
        &json!({ "session_id": "c-1", "transcript_path": codex_tx }),
        None,
    );
    assert_eq!(codex_msgs.len(), 2);
    assert_eq!(codex_msgs[0].method(), "run.finished");
    assert_eq!(codex_msgs[1].method(), "model.finished");
    let codex_usage = match codex_msgs[1].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    assert_eq!(
        codex_usage["usage"],
        json!({ "inputTokens": 1200, "outputTokens": 90, "cachedInputTokens": 800 })
    );
}

#[test]
fn all_compaction_capable_harnesses_emit_context_compaction_requested() {
    let cases: &[(HarnessId, &str, Value)] = &[
        (
            HarnessId::ClaudeCode,
            "PreCompact",
            json!({ "session_id": "s-1", "trigger": "auto" }),
        ),
        (
            HarnessId::Codex,
            "PreCompact",
            json!({ "session_id": "s-2", "trigger": "manual" }),
        ),
        (
            HarnessId::Opencode,
            "session.compacting",
            json!({ "sessionID": "s-3", "reason": "threshold" }),
        ),
        (
            HarnessId::Pi,
            "session_before_compact",
            json!({ "sessionId": "s-4", "reason": "threshold" }),
        ),
        (
            HarnessId::Omp,
            "session_before_compact",
            json!({ "sessionId": "s-5", "reason": "threshold" }),
        ),
        (
            HarnessId::Openclaw,
            "before_compaction",
            json!({ "sessionId": "s-6", "reason": "threshold" }),
        ),
        (
            HarnessId::Cursor,
            "preCompact",
            json!({ "conversation_id": "s-7", "trigger": "auto" }),
        ),
        (
            HarnessId::GeminiCli,
            "PreCompress",
            json!({ "session_id": "s-8", "trigger": "auto" }),
        ),
        (
            HarnessId::ClineCli,
            "context.compact",
            json!({ "sessionId": "s-9", "reason": "threshold" }),
        ),
        (
            HarnessId::Droid,
            "PreCompact",
            json!({ "session_id": "s-10", "trigger": "auto" }),
        ),
        (
            HarnessId::Openhands,
            "PreCompact",
            json!({ "session_id": "s-11", "trigger": "auto" }),
        ),
        (
            HarnessId::Moltis,
            "BeforeCompaction",
            json!({ "event": "BeforeCompaction", "session_key": "s-12", "trigger": "auto" }),
        ),
        (
            HarnessId::Continue,
            "PreCompact",
            json!({ "session_id": "s-13", "trigger": "manual" }),
        ),
    ];

    assert_eq!(cases.len(), 13);
    for (harness, event, payload) in cases {
        let msgs = adapter_for(*harness).map_event(event, payload, None);
        assert_eq!(msgs.len(), 1, "{harness}");
        assert_eq!(
            msgs[0].method(),
            "context.compaction.requested",
            "{harness}"
        );
    }
}

#[test]
fn pi_extension_source_and_antigravity_stop_variants_match_spec() {
    let pi = adapter_for(HarnessId::Pi);
    assert!(
        pi.map_event(
            "input",
            &json!({ "sessionId": "p-1", "text": "x", "source": "extension" }),
            None,
        )
        .is_empty()
    );
    let usage = pi.map_event(
        "message_end",
        &json!({
            "sessionId": "p-1",
            "message": {
                "role": "assistant",
                "model": "gpt-6.1-sol",
                "usage": { "input": 10, "output": 20, "cacheRead": 300, "cacheWrite": 5 }
            }
        }),
        None,
    );
    assert_eq!(usage.len(), 1);
    let usage_val = match usage[0].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    assert_eq!(usage_val["usage"]["inputTokens"], json!(315));
    assert_eq!(usage_val["usage"]["cachedInputTokens"], json!(300));

    let ag = adapter_for(HarnessId::Antigravity);
    let cancelled = ag.map_event(
        "Stop",
        &json!({ "conversationId": "ag-1", "terminationReason": "USER_CANCELED" }),
        None,
    );
    assert!(matches!(
        &cancelled[0].event,
        AclpEvent::RunFinished(p) if matches!(p.outcome, RunCompletion::Cancelled { .. })
    ));

    let failed = ag.map_event(
        "Stop",
        &json!({ "conversationId": "ag-1", "terminationReason": "ERROR", "error": "boom" }),
        None,
    );
    assert!(matches!(
        &failed[0].event,
        AclpEvent::RunFinished(p) if matches!(p.outcome, RunCompletion::Failed { .. })
    ));
}

#[test]
fn antigravity_pre_tool_use_render_workspace_paths_and_transcript_match_spec() {
    let ag = adapter_for(HarnessId::Antigravity);

    let allowed = ag.render("PreToolUse", &Outcome::default(), None);
    assert_eq!(allowed.exit_code, 0);
    assert!(allowed.stderr.is_none());
    let allowed_json: Value = parse_json(&allowed.stdout.unwrap_or_default());
    assert_eq!(allowed_json, json!({ "decision": "allow" }));

    let blocked = ag.render(
        "PreToolUse",
        &Outcome {
            context: Vec::new(),
            blocked: Some("guard: rm forbidden".to_owned()),
            ..Outcome::default()
        },
        None,
    );
    assert_eq!(blocked.exit_code, 0);
    assert!(blocked.stderr.is_none());
    let blocked_json: Value = parse_json(&blocked.stdout.unwrap_or_default());
    assert_eq!(
        blocked_json,
        json!({
            "decision": "deny",
            "reason": "ACLP blocked this tool: guard: rm forbidden"
        })
    );

    let hook_dir_env = HookEnv::with_paths("/Users/alice", "/Users/alice/.gemini/config");
    let ws_msgs = ag.map_event(
        "PreInvocation",
        &json!({
            "conversationId": "ag-ws",
            "workspacePaths": ["", "  ", "/Users/alice/repos/orbit"],
            "lastUserInput": "Check status"
        }),
        Some(&hook_dir_env),
    );
    assert_eq!(ws_msgs.len(), 1);
    let ws_val = match ws_msgs[0].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    assert_eq!(
        ws_val["structuredContent"],
        json!({ "cwd": "/Users/alice/repos/orbit", "repo": "orbit" })
    );

    let tmp_dir = std::env::temp_dir().join(format!(
        "aclp-ag-tx-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = fs::create_dir_all(&tmp_dir);
    let tx_path = tmp_dir.join("transcript.jsonl");
    let tx_content = concat!(
        "{\"step_index\":0,\"source\":\"USER\",\"type\":\"USER_INPUT\",\"content\":\"Old prompt\"}\n",
        "{\"step_index\":1,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"response\":\"Old reply.\"}\n",
        "{\"step_index\":2,\"source\":\"USER\",\"type\":\"USER_INPUT\",\"content\":\"New prompt\"}\n",
        "{\"step_index\":3,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"thinking\":\"Checking files\",\"tool_calls\":[{\"name\":\"read_file\"}]}\n",
        "{\"step_index\":4,\"source\":\"MODEL\",\"type\":\"GENERIC\",\"content\":\"raw tool output should be ignored\"}\n",
        "{\"step_index\":5,\"source\":\"MODEL\",\"type\":\"PLANNER_RESPONSE\",\"response\":\"Deployed via systemd.\"}\n"
    );
    if let Err(err) = fs::write(&tx_path, tx_content) {
        panic!("write transcript failed: {err}");
    }
    let stop_msgs = ag.map_event(
        "Stop",
        &json!({
            "conversationId": "ag-tx",
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": tx_path.to_string_lossy()
        }),
        Some(&hook_dir_env),
    );
    let methods: Vec<&str> = stop_msgs.iter().map(|m| m.method()).collect();
    assert_eq!(methods, vec!["run.finished", "model.finished"]);
    let model_val = match stop_msgs[1].event.to_value() {
        Ok(v) => v,
        Err(err) => panic!("serialize failed: {err}"),
    };
    assert_eq!(
        model_val["outcome"]["output"]["content"][0]["text"],
        json!("Deployed via systemd.")
    );

    let unknown_tx = tmp_dir.join("unknown.jsonl");
    if let Err(err) = fs::write(&unknown_tx, "{\"foo\":\"bar\"}\nnot-json\n") {
        panic!("write unknown transcript failed: {err}");
    }
    let stop_unknown = ag.map_event(
        "Stop",
        &json!({
            "conversationId": "ag-tx-unknown",
            "terminationReason": "NO_TOOL_CALL",
            "transcriptPath": unknown_tx.to_string_lossy()
        }),
        Some(&hook_dir_env),
    );
    let unknown_methods: Vec<&str> = stop_unknown.iter().map(|m| m.method()).collect();
    assert_eq!(unknown_methods, vec!["run.finished"]);

    let _ = fs::remove_dir_all(&tmp_dir);
}

#[test]
fn antigravity_session_start_and_invocation_num_render_strict_schema() {
    let ag = adapter_for(HarnessId::Antigravity);
    let context = Outcome {
        context: vec!["Session boot hint.".to_owned()],
        blocked: None,
        ..Outcome::default()
    };
    let expected = format_context(&context);

    let ss_out = ag.render("SessionStart", &context, None);
    assert_eq!(ss_out.exit_code, 0);
    let ss_json: Value = parse_json(&ss_out.stdout.unwrap_or_default());
    assert_eq!(
        ss_json,
        json!({
            "injectSteps": [{
                "systemMessage": { "systemMessage": expected }
            }]
        })
    );
    assert!(ss_json.get("additionalContext").is_none());

    let ss_empty = ag.render("SessionStart", &Outcome::default(), None);
    assert_eq!(ss_empty.stdout.as_deref(), Some("{}\n"));

    let post_out = ag.render("PostToolUse", &context, None);
    assert_eq!(post_out.stdout.as_deref(), Some("{}\n"));

    let with_ws = ag.map_event(
        "PreInvocation",
        &json!({
            "conversationId": "ag-inv",
            "invocationNum": 2,
            "workspacePaths": ["/Users/alice/repos/orbit"],
            "lastUserInput": "Fix tests"
        }),
        None,
    );
    assert_eq!(with_ws.len(), 1);
    let val_ws = with_ws[0]
        .event
        .to_value()
        .unwrap_or_else(|err| panic!("serialize failed: {err}"));
    assert_eq!(
        val_ws["structuredContent"],
        json!({
            "cwd": "/Users/alice/repos/orbit",
            "repo": "orbit",
            "invocationNum": 2
        })
    );

    let without_ws = ag.map_event(
        "PreInvocation",
        &json!({
            "conversationId": "ag-inv-2",
            "invocationNum": 0,
            "lastUserInput": "Hello"
        }),
        None,
    );
    assert_eq!(without_ws.len(), 1);
    let val_no_ws = without_ws[0]
        .event
        .to_value()
        .unwrap_or_else(|err| panic!("serialize failed: {err}"));
    assert_eq!(
        val_no_ws["structuredContent"],
        json!({ "invocationNum": 0 })
    );

    let post_msgs = ag.map_event(
        "PostToolUse",
        &json!({
            "conversationId": "ag-inv",
            "toolName": "run_command",
            "toolOutput": "done"
        }),
        None,
    );
    assert_eq!(post_msgs.len(), 1);
    assert!(!post_msgs[0].guarded);

    let ss_msgs = ag.map_event(
        "SessionStart",
        &json!({
            "conversationId": "ag-inv",
            "cwd": "/Users/alice/repos/orbit"
        }),
        None,
    );
    assert_eq!(ss_msgs.len(), 1);
    assert!(ss_msgs[0].guarded);

    let no_prompt_inv1 = ag.map_event(
        "PreInvocation",
        &json!({
            "conversationId": "ag-inv",
            "invocationNum": 1,
            "workspacePaths": ["/Users/alice/repos/orbit"]
        }),
        None,
    );
    assert_eq!(no_prompt_inv1.len(), 1);
    assert!(no_prompt_inv1[0].guarded);
    let inv1_val = no_prompt_inv1[0]
        .event
        .to_value()
        .unwrap_or_else(|err| panic!("serialize failed: {err}"));
    assert_eq!(inv1_val["content"], json!([]));
    assert_eq!(inv1_val["structuredContent"]["invocationNum"], json!(1));

    let no_prompt_inv0 = ag.map_event(
        "PreInvocation",
        &json!({
            "conversationId": "ag-inv",
            "invocationNum": 0
        }),
        None,
    );
    assert!(no_prompt_inv0.is_empty());

    for (harness, ss_event, post_event, payload) in [
        (
            HarnessId::CopilotCli,
            "sessionStart",
            "postToolUse",
            json!({"sessionId": "s1", "toolName": "bash"}),
        ),
        (
            HarnessId::KiroCli,
            "SessionStart",
            "PostToolUse",
            json!({"session_id": "s1", "tool_name": "bash"}),
        ),
        (
            HarnessId::Amp,
            "session.start",
            "tool.result",
            json!({"threadId": "s1", "tool": "bash"}),
        ),
        (
            HarnessId::ClineCli,
            "session.start",
            "tool.after",
            json!({"sessionId": "s1", "toolName": "bash"}),
        ),
        (
            HarnessId::Openclaw,
            "session_start",
            "after_tool_call",
            json!({"sessionId": "s1", "toolName": "exec"}),
        ),
        (
            HarnessId::Hermes,
            "on_session_start",
            "post_tool_call",
            json!({"session_id": "s1", "tool_name": "bash"}),
        ),
        (
            HarnessId::Moltis,
            "SessionStart",
            "AfterToolCall",
            json!({"session_id": "s1", "tool_name": "bash"}),
        ),
    ] {
        let adapter = adapter_for(harness);
        let ss = adapter.map_event(ss_event, &payload, None);
        assert!(!ss.is_empty(), "{harness} {ss_event} must emit an event");
        assert!(
            ss.iter().all(|m| !m.guarded),
            "{harness} {ss_event} must not be guarded"
        );
        let post = adapter.map_event(post_event, &payload, None);
        assert!(
            !post.is_empty(),
            "{harness} {post_event} must emit an event"
        );
        assert!(
            post.iter().all(|m| !m.guarded),
            "{harness} {post_event} must not be guarded"
        );
    }

    for harness in [
        HarnessId::ClaudeCode,
        HarnessId::Codex,
        HarnessId::DevinCli,
        HarnessId::QwenCode,
        HarnessId::Droid,
        HarnessId::Openhands,
        HarnessId::Continue,
    ] {
        let adapter = adapter_for(harness);
        let ss = adapter.map_event("SessionStart", &json!({"session_id": "s1"}), None);
        assert!(!ss.is_empty(), "{harness} SessionStart must emit an event");
        assert!(
            ss.iter().all(|m| m.guarded),
            "{harness} SessionStart must be guarded"
        );
        let post = adapter.map_event(
            "PostToolUse",
            &json!({"session_id": "s1", "tool_name": "Write"}),
            None,
        );
        assert!(!post.is_empty(), "{harness} PostToolUse must emit an event");
        assert!(
            post.iter().all(|m| m.guarded),
            "{harness} PostToolUse must be guarded"
        );
    }
}
