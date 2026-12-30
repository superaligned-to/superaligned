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
use aclp_hooks::adapters::openclaw_hermes::openclaw_plugin_ready;
use aclp_hooks::{
    AclpEvent, ChangeAction, HarnessId, HookEnv, HookRuntime, MANAGED, OpenclawPluginConfig,
    PlanOptions, adapter_for, describe, install, plan, status, uninstall,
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
                "superaligned": {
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
        == "Restart the OpenClaw gateway if it is currently running to load the updated plugin config."));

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
        after_install["plugins"]["entries"]["superaligned"],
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
    assert!(
        after_uninstall["plugins"]["entries"]
            .get("superaligned")
            .is_none()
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
        after["plugins"]["entries"]["superaligned"]["config"],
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
    let tmp = TempDir::new("cloud-token");
    let env = tmp.env();
    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    let old = json!({ "plugins": {
            "slots": { "memory": "superaligned" },
            "entries": { "superaligned": { "enabled": true, "config": {
                "url": "https://cloud.example", "token": "sa_pat_old", "graph": "work"
            } } }
        } });
    fs::create_dir_all(env.home.join(".openclaw")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(&cfg_path, format!("// mine\n{old}")).unwrap_or_else(|e| panic!("{e}"));

    let runtime = HookRuntime::stable("/bin/aclp-hook", "/bin/superaligned").with_openclaw_config(
        OpenclawPluginConfig {
            url: Some("https://cloud.example".to_owned()),
            cloud: true,
            ..OpenclawPluginConfig::default()
        },
    );
    let opts = PlanOptions {
        runtime,
        ..PlanOptions::default()
    };
    let p = plan(HarnessId::Openclaw, &env, &opts);
    assert!(!status(&p).is_ok_and(|s| s.installed));
    install(&p).unwrap_or_else(|e| panic!("{e}"));
    assert!(status(&p).is_ok_and(|s| s.installed));

    let after: Value = fs::read_to_string(&cfg_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| panic!("invalid openclaw.json"));
    let config = &after["plugins"]["entries"]["superaligned"]["config"];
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
    assert!(
        p.notes.iter().any(|n| n.contains("plugins install")),
        "{:?}",
        p.notes
    );
}

#[test]
fn openclaw_native_upgrade_removes_stale_aclp_entry_and_extension_dir() {
    let tmp = TempDir::new("native-upgrade");
    let env = tmp.env();
    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    let ext_dir = env.home.join(".openclaw").join("extensions").join("aclp");
    fs::create_dir_all(&ext_dir).unwrap_or_else(|e| panic!("{e}"));
    for name in ["package.json", "openclaw.plugin.json", "index.js"] {
        fs::write(ext_dir.join(name), MANAGED).unwrap_or_else(|e| panic!("{e}"));
    }
    let doc = json!({ "plugins": {
        "slots": { "memory": "superaligned" },
        "entries": {
            "aclp": { "enabled": true },
            "superaligned": {
                "enabled": true,
                "config": { "mode": "exclusive", "graph": "work" }
            }
        }
    } });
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
fn openclaw_without_the_npm_plugin_names_the_command_that_installs_it() {
    let tmp = TempDir::new("no-plugin");
    let env = tmp.env();
    let cfg_path = env.home.join(".openclaw").join("openclaw.json");
    fs::create_dir_all(env.home.join(".openclaw")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        &cfg_path,
        r#"{"plugins":{"entries":{"aclp":{"enabled":true}}}}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let own = openclaw_plugin_ready(&env, false).unwrap_err();
    assert!(
        own.contains("`openclaw plugins install npm:@superaligned/openclaw --pin --force`"),
        "{own}"
    );
    assert_eq!(own.lines().count(), 1);
    let cloud = openclaw_plugin_ready(&env, true).unwrap_err();
    assert!(cloud.contains("npm:@superaligned/openclaw@"), "{cloud}");

    fs::write(&cfg_path, "{ broken").unwrap_or_else(|e| panic!("{e}"));
    let broken = openclaw_plugin_ready(&env, false).unwrap_err();
    assert!(broken.contains("openclaw.json"), "{broken}");

    for ready in [
        r#"{"plugins":{"entries":{"superaligned":{"enabled":true}}}}"#,
        r#"{"plugins":{"slots":{"memory":"superaligned"}}}"#,
    ] {
        fs::write(&cfg_path, ready).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(openclaw_plugin_ready(&env, false), Ok(()), "{ready}");
    }
}
