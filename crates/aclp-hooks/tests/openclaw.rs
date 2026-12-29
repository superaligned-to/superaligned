use std::convert::Infallible;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aclp::events::{
    ContentBlock, InputSubmittedParams, ModelCompletion, ModelFinishedParams, RunFinishedParams,
    ToolCompletion,
};
use aclp::{Callbacks, Client, ClientOptions, Server, ServerOptions};
use aclp_hooks::adapters::command::extract_assistant_text;
use aclp_hooks::adapters::plugins::openclaw_plugin_file;
use aclp_hooks::{
    AclpEvent, ChangeAction, HarnessId, HookEnv, HookRuntime, OpenclawPluginConfig, PlanOptions,
    adapter_for, describe, install, plan, status, uninstall,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "aclp-hooks-openclaw-{prefix}-{}-{id}",
            std::process::id()
        ));
        if let Err(err) = fs::create_dir_all(&dir) {
            panic!("failed creating temp dir: {err}");
        }
        Self(dir)
    }

    fn env(&self) -> HookEnv {
        let home = self.0.join("home");
        let cwd = home.join("work");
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

#[test]
fn openclaw_assistant_text_extracts_all_supported_shapes() {
    assert_eq!(
        extract_assistant_text(&json!({ "response": "  Direct reply  " })).as_deref(),
        Some("Direct reply")
    );
    assert_eq!(
        extract_assistant_text(&json!({ "assistantMessage": "From camelCase" })).as_deref(),
        Some("From camelCase")
    );
    assert_eq!(
        extract_assistant_text(&json!({ "assistant_message": "From snake_case" })).as_deref(),
        Some("From snake_case")
    );
    assert_eq!(
        extract_assistant_text(&json!({ "text": "Plain text" })).as_deref(),
        Some("Plain text")
    );
    assert_eq!(
        extract_assistant_text(&json!({
            "assistantTexts": ["First line", "   ", "Second line"]
        }))
        .as_deref(),
        Some("First line\nSecond line")
    );
    assert_eq!(
        extract_assistant_text(&json!({ "output": "String output" })).as_deref(),
        Some("String output")
    );
    assert_eq!(
        extract_assistant_text(&json!({ "output": { "text": "Output text" } })).as_deref(),
        Some("Output text")
    );
    assert_eq!(
        extract_assistant_text(&json!({
            "output": { "content": [{ "type": "text", "text": "Block A" }, { "type": "tool_use" }, { "type": "text", "text": "Block B" }] }
        }))
        .as_deref(),
        Some("Block A\nBlock B")
    );
    assert_eq!(
        extract_assistant_text(&json!({
            "messages": [
                { "role": "user", "content": "Question" },
                { "role": "assistant", "content": "Earlier reply" },
                { "role": "assistant", "content": [{ "type": "text", "text": "Final block" }] }
            ]
        }))
        .as_deref(),
        Some("Final block")
    );
    assert_eq!(
        extract_assistant_text(&json!({
            "messages": [
                { "role": "user", "content": "Only user" }
            ]
        })),
        None
    );
}

#[test]
fn openclaw_llm_output_emits_both_usage_and_assistant_reply() {
    let adapter = adapter_for(HarnessId::Openclaw);
    let msgs = adapter.map_event(
        "llm_output",
        &json!({
            "sessionId": "oc-1",
            "agentId": "main",
            "model": "claude-sonnet-4",
            "provider": "anthropic",
            "usage": { "input": 100, "output": 40, "cacheRead": 25, "cacheWrite": 5 },
            "assistantTexts": ["Orbit deploys via Coolify.", "Postgres 18 is required."]
        }),
        None,
    );
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].method(), "model.finished");
    assert_eq!(msgs[1].method(), "model.finished");

    match &msgs[0].event {
        AclpEvent::ModelFinished(p) => {
            assert_eq!(p.session_id, "oc-1");
            assert_eq!(p.agent_id.as_deref(), Some("main"));
            assert_eq!(
                p.model.as_ref().map(|m| m.name.as_str()),
                Some("claude-sonnet-4")
            );
            assert!(p.usage.is_some());
            match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => {
                    assert!(out.content.is_empty());
                    assert_eq!(
                        out.structured_content,
                        Some(json!({ "cacheWriteInputTokens": 5 }))
                    );
                }
                other => panic!("expected cache write structured output, got {other:?}"),
            }
        }
        other => panic!("expected usage ModelFinished, got {other:?}"),
    }

    match &msgs[1].event {
        AclpEvent::ModelFinished(p) => {
            assert_eq!(p.session_id, "oc-1");
            assert_eq!(p.agent_id.as_deref(), Some("main"));
            assert_eq!(
                p.model.as_ref().map(|m| m.name.as_str()),
                Some("claude-sonnet-4")
            );
            assert_eq!(
                p.model.as_ref().and_then(|m| m.provider.as_deref()),
                Some("anthropic")
            );
            assert!(p.usage.is_none());
            match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => {
                    assert!(out.calls.is_none());
                    assert_eq!(out.structured_content, Some(json!({ "agentId": "main" })));
                    assert_eq!(
                        out.content,
                        vec![ContentBlock::Text {
                            text: "Orbit deploys via Coolify.\nPostgres 18 is required.".to_owned()
                        }]
                    );
                }
                other => panic!("expected assistant output, got {other:?}"),
            }
        }
        other => panic!("expected output ModelFinished, got {other:?}"),
    }

    let text_only = adapter.map_event(
        "llm_output",
        &json!({
            "sessionId": "oc-2",
            "response": "Only text without usage"
        }),
        None,
    );
    assert_eq!(text_only.len(), 1);
    assert_eq!(text_only[0].method(), "model.finished");
}

#[test]
fn openclaw_agent_end_emits_run_finished_and_optional_assistant_reply() {
    let adapter = adapter_for(HarnessId::Openclaw);

    let with_reply = adapter.map_event(
        "agent_end",
        &json!({
            "sessionId": "oc-3",
            "agentId": "ops",
            "messages": [
                { "role": "user", "content": "What database?" },
                { "role": "assistant", "content": "PostgreSQL 18." }
            ]
        }),
        None,
    );
    assert_eq!(with_reply.len(), 2);
    assert_eq!(with_reply[0].method(), "run.finished");
    assert_eq!(with_reply[1].method(), "model.finished");
    match &with_reply[1].event {
        AclpEvent::ModelFinished(p) => {
            assert_eq!(p.agent_id.as_deref(), Some("ops"));
            match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => {
                    assert_eq!(
                        out.content,
                        vec![ContentBlock::Text {
                            text: "PostgreSQL 18.".to_owned()
                        }]
                    );
                }
                other => panic!("expected assistant output, got {other:?}"),
            }
        }
        other => panic!("expected ModelFinished, got {other:?}"),
    }

    let without_reply = adapter.map_event("agent_end", &json!({ "sessionId": "oc-4" }), None);
    assert_eq!(without_reply.len(), 1);
    assert_eq!(without_reply[0].method(), "run.finished");
}

#[test]
fn openclaw_llm_output_and_agent_end_preserve_group_isolation_scope_in_structured_content() {
    let adapter = adapter_for(HarnessId::Openclaw);
    let payload = json!({
        "sessionId": "oc-group-plain",
        "sessionKey": "agent:ops:whatsapp:group:120363@g.us",
        "agentId": "ops",
        "channel": "whatsapp",
        "chatType": "group",
        "isGroup": true,
        "peerId": "120363@g.us",
        "workspaceDir": "/Users/alice/private-repo",
        "response": "Group summary."
    });
    let expected_sc = json!({
        "agentId": "ops",
        "channel": "whatsapp",
        "chatType": "group",
        "isGroup": true,
        "peer": "120363@g.us",
        "sessionKey": "agent:ops:whatsapp:group:120363@g.us",
        "cwd": "/Users/alice/private-repo",
        "repo": "private-repo"
    });

    for event in ["llm_output", "agent_end"] {
        let msgs = adapter.map_event(event, &payload, None);
        let model_out = msgs.iter().find_map(|m| match &m.event {
            AclpEvent::ModelFinished(p) => match &p.outcome {
                ModelCompletion::Succeeded { output: Some(out) } => Some(out),
                _ => None,
            },
            _ => None,
        });
        let Some(out) = model_out else {
            panic!("expected ModelFinished output for {event}");
        };
        assert_eq!(
            out.structured_content,
            Some(expected_sc.clone()),
            "{event} must preserve OpenClaw group scope metadata"
        );
    }
}

#[tokio::test]
async fn openclaw_before_prompt_build_forwards_scope_metadata_and_validates_over_aclp() {
    let adapter = adapter_for(HarnessId::Openclaw);
    let msgs = adapter.map_event(
        "before_prompt_build",
        &json!({
            "sessionId": "oc-scope-1",
            "sessionKey": "agent:ops:slack:group:C123",
            "agentId": "ops",
            "channel": "slack",
            "chatType": "group",
            "isGroup": true,
            "peerId": "C123",
            "workspaceDir": "/Users/alice/work/orbit",
            "repo": "orbit",
            "prompt": "How is Orbit deployed?"
        }),
        None,
    );
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].guarded);
    match &msgs[0].event {
        AclpEvent::InputSubmitted(p) => {
            assert_eq!(p.session_id, "oc-scope-1");
            assert_eq!(p.agent_id.as_deref(), Some("ops"));
            assert_eq!(
                p.structured_content,
                Some(json!({
                    "agentId": "ops",
                    "channel": "slack",
                    "chatType": "group",
                    "isGroup": true,
                    "peer": "C123",
                    "sessionKey": "agent:ops:slack:group:C123",
                    "cwd": "/Users/alice/work/orbit",
                    "repo": "orbit"
                }))
            );
        }
        other => panic!("expected InputSubmitted, got {other:?}"),
    }

    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let s_in = Arc::clone(&seen);
    let s_mod = Arc::clone(&seen);
    let s_run = Arc::clone(&seen);
    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(err) => panic!("bind failed: {err}"),
    };
    let addr = match listener.local_addr() {
        Ok(a) => a,
        Err(err) => panic!("local_addr failed: {err}"),
    };
    let server = match Server::new(
        Callbacks::new()
            .notification(move |_: InputSubmittedParams| {
                if let Ok(mut g) = s_in.lock() {
                    g.push("input.submitted".to_owned());
                }
                async { Ok::<_, Infallible>(()) }
            })
            .notification(move |_: ModelFinishedParams| {
                if let Ok(mut g) = s_mod.lock() {
                    g.push("model.finished".to_owned());
                }
                async { Ok::<_, Infallible>(()) }
            })
            .notification(move |_: RunFinishedParams| {
                if let Ok(mut g) = s_run.lock() {
                    g.push("run.finished".to_owned());
                }
                async { Ok::<_, Infallible>(()) }
            }),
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

    let end_msgs = adapter.map_event(
        "agent_end",
        &json!({
            "sessionId": "oc-scope-1",
            "agentId": "ops",
            "response": "Deployed via Coolify."
        }),
        None,
    );
    for msg in msgs.iter().chain(end_msgs.iter()) {
        let res = match &msg.event {
            AclpEvent::InputSubmitted(p) => client.notify(p),
            AclpEvent::ModelFinished(p) => client.notify(p),
            AclpEvent::RunFinished(p) => client.notify(p),
            other => panic!("unexpected event {other:?}"),
        };
        if let Err(err) = res {
            panic!("aclp rejected event: {err}");
        }
    }
    if let Err(err) = client.flush().await {
        panic!("aclp flush failed: {err}");
    }
    let _ = stop_tx.send(());
    let _ = serve_task.await;

    let recorded = seen.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        recorded,
        vec!["input.submitted", "run.finished", "model.finished"]
    );
}

#[test]
fn openclaw_auto_enables_in_openclaw_json_preserves_user_config_and_uninstalls_cleanly() {
    let tmp = TempDir::new("auto-enable");
    let env = tmp.env();
    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    if let Some(parent) = cfg_path.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        panic!("mkdir failed: {err}");
    }
    let initial = json!({
        "gateway": { "port": 18789 },
        "mcp": {
            "servers": {
                "superaligned": { "transport": "streamable-http", "url": "http://127.0.0.1:8787/mcp" }
            }
        },
        "plugins": {
            "slots": { "memory": "memory-core" },
            "entries": {
                "other-plugin": { "enabled": true },
                "aclp": {
                    "enabled": false,
                    "config": { "graph": "work", "url": "http://127.0.0.1:8787" }
                }
            }
        }
    });
    if let Err(err) = fs::write(
        &cfg_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&initial).unwrap_or_default()
        ),
    ) {
        panic!("write initial openclaw.json failed: {err}");
    }

    let p = plan(HarnessId::Openclaw, &env, &PlanOptions::default());
    assert!(p.notes.iter().any(|n| n
        == "Restart the OpenClaw gateway if it is currently running to load the enabled plugin."));
    assert!(
        p.notes
            .iter()
            .all(|n| !n.contains("openclaw plugins enable aclp"))
    );

    let first = match install(&p) {
        Ok(c) => c,
        Err(err) => panic!("openclaw install failed: {err}"),
    };
    assert!(first.iter().any(|c| c.action == ChangeAction::Merge));

    let after_install: Value = match fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(v) => v,
        None => panic!("failed reading openclaw.json after install"),
    };
    assert_eq!(after_install["gateway"]["port"], json!(18789));
    assert_eq!(
        after_install["mcp"]["servers"]["superaligned"]["url"],
        json!("http://127.0.0.1:8787/mcp")
    );
    assert_eq!(
        after_install["plugins"]["slots"]["memory"],
        json!("memory-core")
    );
    assert_eq!(
        after_install["plugins"]["entries"]["other-plugin"]["enabled"],
        json!(true)
    );
    assert_eq!(
        after_install["plugins"]["entries"]["aclp"],
        json!({
            "enabled": true,
            "config": { "graph": "work", "url": "http://127.0.0.1:8787" },
            "hooks": {
                "allowConversationAccess": true,
                "allowPromptModification": true
            }
        })
    );

    let second = match install(&p) {
        Ok(c) => c,
        Err(err) => panic!("openclaw reinstall failed: {err}"),
    };
    assert!(second.iter().all(|c| c.action == ChangeAction::Unchanged));

    let st = match status(&p) {
        Ok(s) => s,
        Err(err) => panic!("status failed: {err}"),
    };
    assert!(st.installed);

    let removed = match uninstall(&p) {
        Ok(c) => c,
        Err(err) => panic!("openclaw uninstall failed: {err}"),
    };
    assert!(removed.iter().all(|c| c.action == ChangeAction::Remove));

    let after_uninstall: Value = match fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(v) => v,
        None => panic!("failed reading openclaw.json after uninstall"),
    };
    assert_eq!(after_uninstall["gateway"]["port"], json!(18789));
    assert_eq!(
        after_uninstall["mcp"]["servers"]["superaligned"]["url"],
        json!("http://127.0.0.1:8787/mcp")
    );
    assert_eq!(
        after_uninstall["plugins"]["slots"]["memory"],
        json!("memory-core")
    );
    assert_eq!(
        after_uninstall["plugins"]["entries"]["other-plugin"]["enabled"],
        json!(true)
    );
    assert!(after_uninstall["plugins"]["entries"].get("aclp").is_none());

    let manifest_raw = match fs::read_to_string(
        env.home
            .join(".openclaw")
            .join("extensions")
            .join("aclp")
            .join("openclaw.plugin.json"),
    ) {
        Ok(_) => panic!("openclaw.plugin.json should be removed on uninstall"),
        Err(_) => "removed",
    };
    assert_eq!(manifest_raw, "removed");
}

#[test]
fn openclaw_generated_extension_and_manifest_expose_unified_hooks_direct_http_and_tools() {
    let tmp = TempDir::new("generated");
    let env = tmp.env();
    let p = plan(HarnessId::Openclaw, &env, &PlanOptions::default());
    if let Err(err) = install(&p) {
        panic!("install failed: {err}");
    }

    let manifest_path = env
        .home
        .join(".openclaw")
        .join("extensions")
        .join("aclp")
        .join("openclaw.plugin.json");
    let manifest: Value = match fs::read_to_string(&manifest_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
    {
        Some(v) => v,
        None => panic!("manifest invalid JSON"),
    };
    for prop in ["url", "aclpUrl", "token", "aclpToken", "graph"] {
        assert_eq!(
            manifest["configSchema"]["properties"][prop]["type"],
            json!("string"),
            "missing configSchema property {prop}"
        );
    }

    let js = openclaw_plugin_file(&HookRuntime::superaligned("/usr/local/bin/superaligned"));
    for needle in [
        "session_start",
        "before_prompt_build",
        "before_tool_call",
        "after_tool_call",
        "before_compaction",
        "llm_output",
        "agent_end",
        "session_end",
        "sessionKey",
        "agentId",
        "channel",
        "chatType",
        "isGroup",
        "peer",
        "workspaceDir",
        "cwd",
        "SUPERALIGNED_ACLP_URL",
        "/hooks/openclaw",
        "?event=",
        "invokeHook(name, payload)",
        "api.registerTool((toolCtx) => buildTools(toolCtx), { names: TOOL_NAMES })",
        "superaligned_recall",
        "superaligned_search",
        "superaligned_traverse",
        "superaligned_apply",
        "parameters:",
        "label:",
        "principal",
        "minRelevance",
        "strictWorkspace",
        "/v1/graphs/",
    ] {
        assert!(js.contains(needle), "generated index.js missing {needle:?}");
    }
    assert!(
        !js.contains("inputSchema"),
        "generated index.js must not use inputSchema"
    );
    assert!(
        !js.contains("promptGuidance"),
        "generated index.js must not use promptGuidance"
    );
}

#[test]
fn openclaw_nested_ctx_workspace_and_error_classification_work() {
    let adapter = adapter_for(HarnessId::Openclaw);
    let env = HookEnv::with_paths("/Users/alice", "/Users/alice/gateway");

    let prompt_msgs = adapter.map_event(
        "before_prompt_build",
        &json!({
            "sessionId": "oc-ctx",
            "ctx": {
                "prompt": "Deploy?",
                "workspaceDir": "/Users/alice/repos/orbit"
            }
        }),
        Some(&env),
    );
    assert_eq!(prompt_msgs.len(), 1);
    match &prompt_msgs[0].event {
        AclpEvent::InputSubmitted(p) => {
            assert_eq!(
                p.content,
                vec![ContentBlock::Text {
                    text: "Deploy?".to_owned()
                }]
            );
            assert_eq!(
                p.structured_content,
                Some(json!({
                    "cwd": "/Users/alice/repos/orbit",
                    "repo": "orbit"
                }))
            );
        }
        other => panic!("expected InputSubmitted, got {other:?}"),
    }

    for err_val in [
        json!(""),
        json!("   "),
        json!(false),
        json!(null),
        json!({}),
    ] {
        let msgs = adapter.map_event(
            "after_tool_call",
            &json!({
                "sessionId": "oc-ok",
                "toolName": "read",
                "error": err_val
            }),
            None,
        );
        assert_eq!(msgs.len(), 1);
        match &msgs[0].event {
            AclpEvent::ToolFinished(p) => {
                assert!(
                    matches!(p.outcome, ToolCompletion::Succeeded { .. }),
                    "expected Succeeded for error={err_val}, got {:?}",
                    p.outcome
                );
            }
            other => panic!("expected ToolFinished, got {other:?}"),
        }
    }

    let obj_err = adapter.map_event(
        "after_tool_call",
        &json!({
            "sessionId": "oc-err",
            "toolName": "write",
            "error": { "message": "permission denied" }
        }),
        None,
    );
    assert_eq!(obj_err.len(), 1);
    match &obj_err[0].event {
        AclpEvent::ToolFinished(p) => match &p.outcome {
            ToolCompletion::Failed {
                error: Some(err), ..
            } => {
                assert_eq!(err.message, "permission denied");
            }
            other => panic!("expected Failed, got {other:?}"),
        },
        other => panic!("expected ToolFinished, got {other:?}"),
    }

    let bool_err = adapter.map_event(
        "after_tool_call",
        &json!({
            "sessionId": "oc-bool-err",
            "toolName": "exec",
            "error": true
        }),
        None,
    );
    assert_eq!(bool_err.len(), 1);
    assert!(matches!(
        &bool_err[0].event,
        AclpEvent::ToolFinished(p) if matches!(p.outcome, ToolCompletion::Failed { .. })
    ));
}

#[test]
fn openclaw_persists_config_with_0600_mode_and_respects_native_superaligned_plugin() {
    let tmp = TempDir::new("config-0600");
    let env = tmp.env();
    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    let runtime = HookRuntime::stable("/bin/aclp-hook", "/bin/superaligned").with_openclaw_config(
        OpenclawPluginConfig {
            url: Some("https://remote.example:8787".to_owned()),
            aclp_url: Some("http://127.0.0.1:9788/aclp".to_owned()),
            token: Some("secret-api-tok".to_owned()),
            aclp_token: Some("secret-aclp-tok".to_owned()),
            cloud: false,
        },
    );
    let opts = PlanOptions {
        runtime,
        ..PlanOptions::default()
    };
    let p = plan(HarnessId::Openclaw, &env, &opts);
    let described = describe(&p).join("\n");
    assert!(!described.contains("secret-api-tok"));
    assert!(!described.contains("secret-aclp-tok"));

    if let Err(err) = install(&p) {
        panic!("install failed: {err}");
    }
    let after: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("invalid openclaw.json"));
    assert_eq!(
        after["plugins"]["entries"]["aclp"]["config"],
        json!({
            "url": "https://remote.example:8787",
            "aclpUrl": "http://127.0.0.1:9788/aclp",
            "token": "secret-api-tok",
            "aclpToken": "secret-aclp-tok"
        })
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&cfg_path)
            .unwrap_or_else(|e| panic!("{e}"))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let tmp_native = TempDir::new("native-plugin");
    let native_env = tmp_native.env();
    let native_cfg = native_env.home.join(".openclaw").join("openclaw.json");
    fs::create_dir_all(
        native_cfg
            .parent()
            .unwrap_or_else(|| panic!("missing parent")),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        &native_cfg,
        r#"{
  "plugins": {
    "slots": { "memory": "superaligned" },
    "entries": {
      "superaligned": {
        "enabled": true,
        "config": { "mode": "exclusive", "graph": "work" }
      }
    }
  }
}
"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let native_plan = plan(HarnessId::Openclaw, &native_env, &opts);
    assert_eq!(native_plan.edits.len(), 1);
    if let Err(err) = install(&native_plan) {
        panic!("native install failed: {err}");
    }
    assert!(
        !native_env
            .home
            .join(".openclaw")
            .join("extensions")
            .join("aclp")
            .exists()
    );
    let native_after: Value = fs::read_to_string(&native_cfg)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("invalid native openclaw.json"));
    assert_eq!(
        native_after["plugins"]["entries"]["superaligned"]["config"]["mode"],
        json!("exclusive")
    );
    assert_eq!(
        native_after["plugins"]["entries"]["superaligned"]["config"]["graph"],
        json!("work")
    );
    assert_eq!(
        native_after["plugins"]["entries"]["superaligned"]["config"]["url"],
        json!("https://remote.example:8787")
    );
    assert_eq!(
        native_after["plugins"]["entries"]["superaligned"]["config"]["aclpUrl"],
        json!("http://127.0.0.1:9788/aclp")
    );
    assert!(native_after["plugins"]["entries"].get("aclp").is_none());
}

#[test]
fn openclaw_reconnect_to_the_cloud_removes_a_stored_token() {
    for id in ["aclp", "superaligned"] {
        let tmp = TempDir::new("cloud-token");
        let env = tmp.env();
        let cfg_path = env.home.join(".openclaw").join("openclaw.json");
        let old = json!({ "plugins": {
            "slots": { "memory": if id == "aclp" { "memory-core" } else { id } },
            "entries": { id: { "enabled": true, "config": {
                "url": "https://cloud.example", "token": "sa_pat_old", "graph": "work"
            } } }
        } });
        fs::create_dir_all(env.home.join(".openclaw")).unwrap_or_else(|e| panic!("{e}"));
        fs::write(&cfg_path, format!("// mine\n{old}")).unwrap_or_else(|e| panic!("{e}"));

        let runtime = HookRuntime::stable("/bin/aclp-hook", "/bin/superaligned")
            .with_openclaw_config(OpenclawPluginConfig {
                url: Some("https://cloud.example".to_owned()),
                cloud: true,
                ..OpenclawPluginConfig::default()
            });
        let opts = PlanOptions {
            runtime,
            ..PlanOptions::default()
        };
        let p = plan(HarnessId::Openclaw, &env, &opts);
        assert!(!status(&p).is_ok_and(|s| s.installed), "{id}");
        install(&p).unwrap_or_else(|e| panic!("{e}"));
        assert!(status(&p).is_ok_and(|s| s.installed), "{id}");

        let after: Value = fs::read_to_string(&cfg_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_else(|| panic!("invalid openclaw.json"));
        let config = &after["plugins"]["entries"][id]["config"];
        assert_eq!(config["url"], "https://cloud.example", "{after}");
        assert_eq!(config["graph"], "work", "{after}");
        assert_eq!(config.get("token"), None, "{after}");

        let bak = cfg_path.with_file_name("openclaw.json.memory-bak");
        let kept = fs::read_to_string(&bak).unwrap_or_default();
        assert!(kept.starts_with("// mine\n"), "{kept}");
        assert!(!kept.contains("sa_pat_old"), "{kept}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&bak).map(|m| m.permissions().mode() & 0o777);
            assert_eq!(mode.ok(), Some(0o600));
        }
        let update = p.notes.iter().any(|n| n.contains("plugins install"));
        assert_eq!(update, id == "superaligned", "{:?}", p.notes);
    }
}

#[cfg(unix)]
#[test]
fn openclaw_generated_plugin_reads_the_cloud_token_and_refreshes_through_the_cli() {
    use std::os::unix::fs::PermissionsExt as _;

    let node = aclp_hooks::process::command("node")
        .arg("--version")
        .output();
    if !node.is_ok_and(|o| o.status.success()) {
        return;
    }
    let tmp = TempDir::new("node-cloud");
    let bin = tmp.0.join("superaligned");
    let script = "#!/bin/sh\necho \"$@\" >> \"$HOME/calls\"\n[ -f \"$HOME/slow\" ] && sleep 0.5\ncp \"$HOME/next.json\" \"$HOME/.superaligned/cloud.json\"\n";
    fs::write(&bin, script).unwrap_or_else(|e| panic!("{e}"));
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap_or_else(|e| panic!("{e}"));
    let js = openclaw_plugin_file(&HookRuntime::superaligned(bin.to_string_lossy()));
    fs::write(tmp.0.join("plugin.mjs"), js).unwrap_or_else(|e| panic!("{e}"));
    let smoke = r#"import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import plugin from "./plugin.mjs";

const home = process.env.HOME;
const now = Math.floor(Date.now() / 1000);
const profile = (token, expires_at) =>
  JSON.stringify({ url: "https://cloud.example", token, refresh_token: "r", expires_at });
mkdirSync(`${home}/.superaligned`);
const store = (token, expires_at) => writeFileSync(`${home}/.superaligned/cloud.json`, profile(token, expires_at));
const next = (token) => writeFileSync(`${home}/next.json`, profile(token, now + 3600));
const refreshes = () => {
  try {
    return readFileSync(`${home}/calls`, "utf8").trim().split("\n");
  } catch {
    return [];
  }
};

let accepted = "one";
const seen = [];
globalThis.fetch = async (_url, init) => {
  const sent = init?.headers?.authorization;
  seen.push(sent);
  if (sent !== `Bearer ${accepted}`) return new Response("{}", { status: 401 });
  return new Response(JSON.stringify({ hits: [] }), { status: 200 });
};

let factory;
plugin.register({
  pluginConfig: { url: "https://cloud.example", aclpUrl: "http://127.0.0.1:9788/aclp" },
  on() {},
  registerTool: (f) => { factory = f; },
  logger: { warn() {}, info() {}, error() {}, debug() {} },
});
const search = factory({ sessionKey: "s" }).find((t) => t.name === "superaligned_search");
const call = () => search.execute("id", { text: "x" });

store("one", now + 3600);
await call();
assert.deepEqual(seen.splice(0), ["Bearer one"]);
assert.deepEqual(refreshes(), []);

next("two");
accepted = "two";
await call();
assert.deepEqual(seen.splice(0), ["Bearer one", "Bearer two"]);
assert.deepEqual(refreshes(), ["status --url https://cloud.example"]);

store("two", now - 1);
next("three");
accepted = "three";
writeFileSync(`${home}/slow`, "");
await search.execute("id", { text: "x" }, AbortSignal.timeout(50)).catch(() => undefined);
assert.deepEqual(seen, []);
await Promise.all([call(), call()]);
assert.deepEqual(seen.splice(0), ["Bearer three", "Bearer three"]);
assert.equal(refreshes().length, 2);

store("three", now + 60);
next("four");
await call();
assert.deepEqual(seen.splice(0), ["Bearer three"]);
while (refreshes().length < 3) await new Promise((resolve) => setTimeout(resolve, 10));

const app = "https://app.superaligned.to";
const platform = "https://platform.superaligned.to";
const sentFor = async (saved, url) => {
  let make;
  plugin.register({
    pluginConfig: { url, aclpUrl: "http://127.0.0.1:9788/aclp" },
    on() {},
    registerTool: (f) => { make = f; },
    logger: { warn() {}, info() {}, error() {}, debug() {} },
  });
  writeFileSync(`${home}/.superaligned/cloud.json`, JSON.stringify({ url: saved, token: "five" }));
  const tool = make({ sessionKey: "s" }).find((t) => t.name === "superaligned_search");
  await tool.execute("id", { text: "x" });
  return seen.splice(0);
};
accepted = "five";
for (const saved of [app, platform]) {
  assert.deepEqual(await sentFor(saved, app), ["Bearer five"]);
  assert.deepEqual(await sentFor(saved, platform), ["Bearer five"]);
  for (const other of [`${app}.evil.example`, `${app}:8443`, "http://app.superaligned.to", "https://staging.superaligned.to"]) {
    assert.deepEqual(await sentFor(saved, other), [undefined], other);
  }
}
"#;
    let smoke_path = tmp.0.join("smoke.mjs");
    fs::write(&smoke_path, smoke).unwrap_or_else(|e| panic!("{e}"));
    let out = aclp_hooks::process::command("node")
        .arg(&smoke_path)
        .env("HOME", &tmp.0)
        .env_remove("SUPERALIGNED_TOKEN")
        .env_remove("SUPERALIGNED_URL")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn openclaw_native_upgrade_removes_stale_aclp_entry_and_extension_dir() {
    let tmp = TempDir::new("native-upgrade");
    let env = tmp.env();
    let legacy_plan = plan(HarnessId::Openclaw, &env, &PlanOptions::default());
    if let Err(err) = install(&legacy_plan) {
        panic!("legacy openclaw install failed: {err}");
    }

    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    let ext_dir = env.home.join(".openclaw").join("extensions").join("aclp");
    assert!(ext_dir.join("package.json").exists());
    assert!(ext_dir.join("openclaw.plugin.json").exists());
    assert!(ext_dir.join("index.js").exists());

    let mut doc: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("invalid openclaw.json"));
    doc["plugins"]["slots"]["memory"] = json!("superaligned");
    doc["plugins"]["entries"]["superaligned"] = json!({
        "enabled": true,
        "config": { "mode": "exclusive", "graph": "work" }
    });
    fs::write(
        &cfg_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&doc).unwrap_or_default()
        ),
    )
    .unwrap_or_else(|e| panic!("write openclaw.json failed: {e}"));

    let opts = PlanOptions {
        runtime: HookRuntime::stable("/bin/aclp-hook", "/bin/superaligned").with_openclaw_config(
            OpenclawPluginConfig {
                url: Some("https://remote.example:8787".to_owned()),
                aclp_url: Some("http://127.0.0.1:9788/aclp".to_owned()),
                token: Some("secret-upgrade-tok".to_owned()),
                aclp_token: None,
                cloud: false,
            },
        ),
        ..PlanOptions::default()
    };

    let upgrade_plan = plan(HarnessId::Openclaw, &env, &opts);
    let described = describe(&upgrade_plan).join("\n");
    assert!(
        described.contains("remove plugins.entries.aclp"),
        "{described}"
    );
    assert!(described.contains("index.js"), "{described}");
    assert!(!described.contains("secret-upgrade-tok"), "{described}");

    let before = status(&upgrade_plan).unwrap_or_else(|e| panic!("status before failed: {e}"));
    assert!(!before.installed);

    let changes = install(&upgrade_plan).unwrap_or_else(|e| panic!("upgrade install failed: {e}"));
    assert!(changes.iter().any(|c| c.action == ChangeAction::Merge));
    assert!(changes.iter().any(|c| c.action == ChangeAction::Remove));

    assert!(
        !ext_dir.exists(),
        "stale extensions/aclp dir should be pruned"
    );
    let after: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("invalid openclaw.json after upgrade"));
    assert!(after["plugins"]["entries"].get("aclp").is_none());
    assert_eq!(
        after["plugins"]["entries"]["superaligned"]["config"]["graph"],
        json!("work")
    );
    assert_eq!(
        after["plugins"]["entries"]["superaligned"]["config"]["token"],
        json!("secret-upgrade-tok")
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&cfg_path)
            .unwrap_or_else(|e| panic!("{e}"))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let after_status = status(&upgrade_plan).unwrap_or_else(|e| panic!("status after failed: {e}"));
    assert!(after_status.installed);

    let second = install(&upgrade_plan).unwrap_or_else(|e| panic!("reinstall failed: {e}"));
    assert!(second.iter().all(|c| c.action == ChangeAction::Unchanged));

    let clean_plan = plan(HarnessId::Openclaw, &env, &opts);
    assert_eq!(clean_plan.edits.len(), 1);

    let tmp_slot = TempDir::new("native-slot-only");
    let slot_env = tmp_slot.env();
    let slot_cfg = slot_env.home.join(".openclaw").join("openclaw.json");
    let slot_ext = slot_env
        .home
        .join(".openclaw")
        .join("extensions")
        .join("aclp");
    fs::create_dir_all(&slot_ext).unwrap_or_else(|e| panic!("{e}"));
    fs::write(slot_ext.join("custom.txt"), "keep user note\n").unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        &slot_cfg,
        r#"{
  "plugins": {
    "slots": { "memory": "superaligned" },
    "entries": {
      "aclp": { "enabled": true }
    }
  }
}
"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let slot_plan = plan(HarnessId::Openclaw, &slot_env, &PlanOptions::default());
    install(&slot_plan).unwrap_or_else(|e| panic!("slot install failed: {e}"));
    let slot_after: Value = fs::read_to_string(&slot_cfg)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("invalid slot openclaw.json"));
    assert!(slot_after["plugins"]["entries"].get("aclp").is_none());
    assert!(
        slot_after["plugins"]["entries"]
            .get("superaligned")
            .is_some()
    );
    assert!(
        slot_ext.join("custom.txt").exists(),
        "unmanaged user file must stay"
    );
}

#[test]
fn openclaw_generated_plugin_executes_tools_and_enforces_group_isolation_in_node() {
    let node_ok = aclp_hooks::process::command("node")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !node_ok {
        return;
    }
    let tmp = TempDir::new("node-smoke");
    let js_path = tmp.0.join("plugin.mjs");
    let test_path = tmp.0.join("smoke.mjs");
    let js = openclaw_plugin_file(&HookRuntime::superaligned("/usr/local/bin/superaligned"));
    fs::write(&js_path, &js).unwrap_or_else(|e| panic!("{e}"));

    let smoke = r#"import assert from "node:assert/strict";
import plugin from "./plugin.mjs";

const groupWs = "openclaw:group:whatsapp:123@g.us";
const calls = [];
let failGraph = null;
const nodeWorkspaces = {
  "m-dm": "personal-dm",
  "m-legacy-grp": groupWs,
  "m-grp": groupWs,
  "node-group": groupWs,
  "node-group-neighbor": groupWs,
  "node-dm-seed": "personal-dm",
  "node-dm-neighbor": "personal-dm",
};

globalThis.fetch = async (url, init) => {
  const urlStr = String(url);
  const method = init?.method ?? "GET";
  const body = init?.body ? JSON.parse(init.body) : undefined;
  calls.push({ method, url: urlStr, body });

  if (init?.signal?.aborted) {
    const err = new Error("Aborted");
    err.name = "AbortError";
    throw err;
  }

  if (failGraph !== null && urlStr.includes(`/graphs/${failGraph}/`)) {
    return new Response(JSON.stringify({ error: { code: "internal", message: "engine down" } }), { status: 500 });
  }

  if (method === "GET" && /\/nodes\/[^/]+$/.test(urlStr)) {
    const id = decodeURIComponent(urlStr.split("/").pop());
    if (id === "m-missing") {
      return new Response(JSON.stringify({ error: { code: "not_found", message: "missing" } }), { status: 404 });
    }
    const ws = nodeWorkspaces[id];
    return new Response(JSON.stringify({
      id,
      type: "fact",
      properties: ws === undefined ? { category: "fact" } : { category: "fact", workspace: ws },
    }), { status: 200 });
  }

  if (urlStr.endsWith("/recalls")) {
    return new Response(JSON.stringify({
      context: "DM secret\nGlobal secret\nDeleted secret\nLegacy group fact\nGroup fact",
      includedMemories: [
        { id: "m-dm" },
        { id: "m-global" },
        { id: "m-missing" },
        { id: "m-legacy-grp" },
        { id: "m-grp" },
        { id: "m-extra-dm" }
      ],
      memories: [
        { id: "m-dm", content: "DM secret", workspace: "personal-dm" },
        { id: "m-global", content: "Global secret" },
        { id: "m-missing", content: "Deleted secret" },
        { id: "m-legacy-grp", content: "Legacy group fact" },
        { id: "m-grp", content: "Group fact", workspace: groupWs }
      ]
    }), { status: 200 });
  }

  if (urlStr.endsWith("/search/lexical")) {
    return new Response(JSON.stringify({
      graph: "main-graph",
      revision: 1,
      hits: [
        { id: "node-group", type: "fact", score: 0.9, node: { id: "node-group", type: "fact", properties: { workspace: groupWs } } },
        { id: "node-dm", type: "fact", score: 0.8, node: { id: "node-dm", type: "fact", properties: { workspace: "personal-dm" } } },
        { id: "node-unscoped", type: "fact", score: 0.7, node: { id: "node-unscoped", type: "fact", properties: { category: "fact" } } }
      ]
    }), { status: 200 });
  }

  if (urlStr.endsWith("/traverse")) {
    return new Response(JSON.stringify({
      graph: "main-graph",
      revision: 1,
      as_of: "2026-12-03T00:00:00Z",
      hits: [
        { id: "node-group-neighbor", score: 0.8, hops: 1, via: "about", from: "node-group" },
        { id: "node-dm-neighbor", score: 0.7, hops: 1, via: "about", from: "node-group" },
        { id: "node-unscoped-neighbor", score: 0.6, hops: 1, via: "about", from: "node-group" }
      ],
      telemetry: {
        deepest_hop: 1,
        exhausted: true,
        nodes_visited: 3,
        edges_walked: 2,
        skipped_by_max_nodes: 0,
        capped_by_max_nodes: 0,
        stopped_by_max_edges: false,
        culled_by_score: [0],
        evicted_by_beam: [0]
      }
    }), { status: 200 });
  }

  return new Response(JSON.stringify({ ok: true, revision: 1, results: [] }), { status: 200 });
};

let registeredFactory;
let registeredOpts;
const hooks = {};
const api = {
  config: {
    plugins: {
      entries: {
        aclp: {
          config: {
            url: "http://127.0.0.1:9999",
            aclpUrl: "http://127.0.0.1:9998/aclp",
            graph: "main-graph",
            allowDmInGroups: false
          }
        }
      }
    }
  },
  on(event, fn) {
    hooks[event] = fn;
  },
  registerTool(factory, opts) {
    registeredFactory = factory;
    registeredOpts = opts;
  }
};

plugin.register(api);
assert.equal(typeof registeredFactory, "function");
assert.deepEqual(registeredOpts?.names, [
  "superaligned_recall",
  "superaligned_search",
  "superaligned_traverse",
  "superaligned_apply"
]);

const groupTools = registeredFactory({
  sessionKey: "agent:main:whatsapp:group:123@g.us",
  sessionId: "sess-g1",
  messageChannel: "whatsapp"
});
assert.equal(groupTools.length, 4);
for (const tool of groupTools) {
  assert.equal(typeof tool.label, "string");
  assert.ok(tool.label.length > 0);
  assert.equal(tool.parameters?.type, "object");
  assert.equal("inputSchema" in tool, false);
  assert.equal("promptGuidance" in tool, false);
}

const recallTool = groupTools.find((t) => t.name === "superaligned_recall");
const recallRes = await recallTool.execute("call-1", {
  prompt: "What happened?",
  graph: "secret-graph",
  workspace: "personal-dm",
  principal: "person:alice",
  minRelevance: 0.2,
  strictWorkspace: false,
  includeContext: false,
  trace: true
});
assert.equal(recallRes.content[0].type, "text");
assert.deepEqual(recallRes.details.memories.map((m) => m.id), ["m-legacy-grp", "m-grp"]);
assert.deepEqual(recallRes.details.includedMemories.map((m) => m.id), ["m-legacy-grp", "m-grp"]);
assert.equal(recallRes.details.context, "Legacy group fact\nGroup fact");
const recallCall = calls.find((c) => c.url.endsWith("/recalls"));
assert.equal(recallCall.url, "http://127.0.0.1:9999/v1/graphs/main-graph/recalls");
assert.equal(recallCall.body.workspace, groupWs);
assert.equal(recallCall.body.strictWorkspace, true);
assert.equal(recallCall.body.principal, "person:alice");
assert.equal(recallCall.body.minRelevance, 0.2);
assert.equal(recallCall.body.includeContext, false);
assert.equal(recallCall.body.trace, true);
assert.equal(recallCall.body.fullTrace, true);

const searchTool = groupTools.find((t) => t.name === "superaligned_search");
const searchRes = await searchTool.execute("call-search", { text: "fact", graph: "secret-graph" });
assert.deepEqual(searchRes.details.hits.map((h) => h.id), ["node-group"]);

const travTool = groupTools.find((t) => t.name === "superaligned_traverse");
const travRes = await travTool.execute("call-trav", {
  seeds: ["node-group", "node-dm-seed", "node-unscoped-seed"],
  graph: "secret-graph"
});
const travCall = calls.filter((c) => c.url.endsWith("/traverse")).at(-1);
assert.deepEqual(travCall.body.seeds, ["node-group"]);
assert.deepEqual(travRes.details.hits.map((h) => h.id), ["node-group-neighbor"]);

const travCountBefore = calls.filter((c) => c.url.endsWith("/traverse")).length;
const rejectedTravRes = await travTool.execute("call-trav-dm", {
  seeds: ["node-dm-seed", "node-unscoped-seed"]
});
assert.deepEqual(rejectedTravRes.details.hits, []);
assert.equal(calls.filter((c) => c.url.endsWith("/traverse")).length, travCountBefore);

const applyTool = groupTools.find((t) => t.name === "superaligned_apply");
await applyTool.execute("call-2", {
  graph: "secret-graph",
  sessionKey: "dm-session",
  operations: [{ op: "write", content: "Group note", workspace: "personal-dm", session_key: "dm-session" }]
});
const applyCall = calls.filter((c) => c.url.endsWith("/apply")).at(-1);
assert.equal(applyCall.url, "http://127.0.0.1:9999/v1/graphs/main-graph/apply");
assert.equal(applyCall.body.session_key, "agent:main:whatsapp:group:123@g.us");
assert.equal(applyCall.body.operations[0].workspace, groupWs);
assert.equal(applyCall.body.operations[0].session_key, "agent:main:whatsapp:group:123@g.us");

await assert.rejects(
  () => applyTool.execute("call-bad-attr", { operations: [{ op: "write", content: "x", structured_attributes: { workspace: "personal-dm" } }] }),
  /isolated group chat/,
);
await assert.rejects(
  () => applyTool.execute("call-bad-node", { operations: [{ op: "add_node", type: "fact", properties: { workspace: "personal-dm" } }] }),
  /isolated group chat/,
);
await assert.rejects(
  () => applyTool.execute("call-bad-patch", { operations: [{ op: "update_attributes", target_id: "m1", patch: { workspace: "personal-dm" } }] }),
  /isolated group chat/,
);

const sidOnlyTools = registeredFactory({ sessionId: "agent:main:whatsapp:group:123@g.us" });
const sidRecallTool = sidOnlyTools.find((t) => t.name === "superaligned_recall");
await sidRecallTool.execute("call-sid", { prompt: "group?" });
const sidRecallCall = calls.filter((c) => c.url.endsWith("/recalls")).at(-1);
assert.equal(sidRecallCall.body.workspace, groupWs);
assert.equal(sidRecallCall.body.strictWorkspace, true);

await hooks.before_prompt_build({ sessionId: "agent:main:whatsapp:group:123@g.us", prompt: "hi" });
const hookCapture = calls.find((c) => c.url.includes("/hooks/openclaw"));
assert.equal(hookCapture.body.channel, "whatsapp");
assert.equal(hookCapture.body.isGroup, true);
assert.equal(hookCapture.body.peer, "123@g.us");
assert.equal(Object.hasOwn(hookCapture.body, "sessionKey"), false);

await assert.rejects(() => travTool.execute("call-3", { seeds: ["n1"], direction: "sideways" }));
await assert.rejects(() => recallTool.execute("call-4", undefined));
await assert.rejects(() => recallTool.execute("call-5", { prompt: "x", limit: 0 }));

const legacyRes = await recallTool.execute({ prompt: "legacy call" });
assert.equal(legacyRes.content[0].type, "text");

failGraph = "main-graph";
for (const [tool, args] of [
  [recallTool, { prompt: "down" }],
  [searchTool, { text: "down" }],
  [travTool, { seeds: ["node-group"] }],
  [applyTool, { content: "down" }],
]) {
  const res = await tool.execute("call-down", args);
  assert.equal(res.details.unavailable, true);
  assert.equal(typeof res.details.error, "string");
}

const abortCtrl = new AbortController();
abortCtrl.abort();
await assert.rejects(() => recallTool.execute("call-abort", { prompt: "aborted" }, abortCtrl.signal));
"#;
    fs::write(&test_path, smoke).unwrap_or_else(|e| panic!("{e}"));
    let out = aclp_hooks::process::command("node")
        .arg(&test_path)
        .output()
        .unwrap_or_else(|e| panic!("failed to run node: {e}"));
    assert!(
        out.status.success(),
        "node smoke test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
