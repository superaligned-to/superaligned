use std::convert::Infallible;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aclp::events::{
    ContentBlock, InputSubmittedParams, ModelCompletion, ModelFinishedParams, RunFinishedParams,
};
use aclp::{Callbacks, Client, ClientOptions, Server, ServerOptions};
use aclp_hooks::adapters::openclaw_hermes::openclaw_assistant_text;
use aclp_hooks::adapters::plugins::openclaw_plugin_file;
use aclp_hooks::{
    AclpEvent, ChangeAction, HarnessId, HookEnv, HookRuntime, PlanOptions, adapter_for, install,
    plan, status, uninstall,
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
        openclaw_assistant_text(&json!({ "response": "  Direct reply  " })).as_deref(),
        Some("Direct reply")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({ "assistantMessage": "From camelCase" })).as_deref(),
        Some("From camelCase")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({ "assistant_message": "From snake_case" })).as_deref(),
        Some("From snake_case")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({ "text": "Plain text" })).as_deref(),
        Some("Plain text")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({
            "assistantTexts": ["First line", "   ", "Second line"]
        }))
        .as_deref(),
        Some("First line\nSecond line")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({ "output": "String output" })).as_deref(),
        Some("String output")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({ "output": { "text": "Output text" } })).as_deref(),
        Some("Output text")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({
            "output": { "content": [{ "type": "text", "text": "Block A" }, { "type": "tool_use" }, { "type": "text", "text": "Block B" }] }
        }))
        .as_deref(),
        Some("Block A\nBlock B")
    );
    assert_eq!(
        openclaw_assistant_text(&json!({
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
        openclaw_assistant_text(&json!({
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
            assert!(matches!(
                p.outcome,
                ModelCompletion::Succeeded { output: None }
            ));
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
                "allowPromptInjection": true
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
        "api?.registerTool",
        "superaligned_recall",
        "superaligned_search",
        "superaligned_traverse",
        "superaligned_apply",
        "/v1/graphs/",
    ] {
        assert!(js.contains(needle), "generated index.js missing {needle:?}");
    }
}
