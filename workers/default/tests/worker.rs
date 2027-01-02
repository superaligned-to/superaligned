#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp::events::{
    ClientInfo, ContextCompactionRequestedParams, InputSubmittedParams, ModelFinishedParams,
    SessionEndedParams, SessionStartedParams, SoftwareRef, ToolFinishedParams,
};
use aclp::{Client, ClientOptions};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::buffer::{Buffer, SPOOL};
use superaligned_worker::config::{
    DEFAULT_GRAPH, DEFAULT_LISTEN_ADDRESS, InferenceProvider, WorkerConfig,
};
use superaligned_worker::hook::{MAX_HOOK_BODY_BYTES, context_schema};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

fn record(calls: &Calls, path: String, body: Value) {
    if let Ok(mut c) = calls.lock() {
        c.push((path, body));
    }
}

fn writes(calls: &Calls) -> Vec<Value> {
    seen(calls, "/apply")
        .iter()
        .flat_map(|b| b["operations"].as_array().cloned().unwrap_or_default())
        .filter(|op| op["op"] == "write")
        .collect()
}

fn seen(calls: &Calls, suffix: &str) -> Vec<Value> {
    calls
        .lock()
        .map(|c| {
            c.iter()
                .filter(|(p, _)| p.ends_with(suffix))
                .map(|(_, b)| b.clone())
                .collect()
        })
        .unwrap_or_default()
}

async fn engine() -> (String, Calls) {
    let calls: Calls = Arc::default();
    let router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/recalls",
            post(|State(c): State<Calls>, Json(b): Json<Value>| async move {
                record(&c, "/v1/recalls".to_owned(), b);
                Json(json!({
                    "context": "", "truncated": false, "includedMemories": [], "omitted": [],
                    "settings": {},
                    "memories": [{"id": "mem-1", "content": "The amber renderer deploys behind the copper gateway."}]
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/recalls"), b);
                    let content = if g == "default" {
                        "The amber renderer deploys behind the copper gateway.".to_owned()
                    } else {
                        format!("Graph {g}: The amber renderer deploys behind the copper gateway.")
                    };
                    Json(json!({
                        "context": "", "truncated": false, "includedMemories": [], "omitted": [],
                        "settings": {},
                        "memories": [{"id": format!("mem-{g}"), "content": content}]
                    }))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/nodes/{id}",
            get(|Path((_g, id)): Path<(String, String)>| async move {
                Json(json!({
                    "id": id,
                    "type": "fact",
                    "properties": {},
                    "content": "node",
                    "provenance": {}
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/ontology",
            get(|Path(g): Path<String>| async move {
                Json(json!({"name": g, "node_types": [], "edge_types": []}))
            }),
        )
        .route(
            "/v1/graphs/{graph}/search/lexical",
            post(|Path(g): Path<String>| async move {
                Json(json!({"graph": g, "revision": 1, "hits": []}))
            }),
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
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    (format!("http://{addr}"), calls)
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "superaligned-worker-it-{}",
        uuid::Uuid::new_v4().simple()
    ))
}

fn cfg(url: &str, dir: &std::path::Path, idle: Duration) -> WorkerConfig {
    WorkerConfig {
        server_url: url.to_owned(),
        token: aclp_hooks::cloud::Bearer::None,
        provider: InferenceProvider::Passthrough,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::new(),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_subagents: false,
        capture_tools: Vec::new(),
        state_dir: dir.to_path_buf(),
        idle_flush: idle,
        max_concurrency: None,
        inject_max_items: superaligned_worker::config::DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: superaligned_worker::config::DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_instructions: true,
        session_rules: true,
        session_dedup: true,
        session_dedup_turns: 0,
        pretool_max_injections: superaligned_worker::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: superaligned_worker::config::CuratorConfig::default(),
        learning: superaligned_worker::config::LearningConfig::default(),
    }
}

struct Live {
    base_url: String,
    client: Client,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

async fn start(c: WorkerConfig) -> Live {
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let base_url = format!("http://{addr}");
    let url = format!("{base_url}/aclp");
    let (stop, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(superaligned_worker::serve(c, l, async {
        let _ = rx.await;
    }));
    let client = Client::new(ClientOptions::new(url)).unwrap_or_else(|e| panic!("{e}"));
    Live {
        base_url,
        client,
        stop,
        task,
    }
}

async fn halt(live: Live) {
    let _ = live.stop.send(());
    let _ = live.task.await;
}

fn test_http() -> reqwest::Client {
    reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("build test http client: {e}"))
}

fn event<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap_or_else(|e| panic!("{e}"))
}

async fn until(f: impl Fn() -> bool) -> bool {
    for _ in 0..200 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

async fn until_spooled(dir: &std::path::Path, needle: &str) -> bool {
    until(|| std::fs::read_to_string(dir.join(SPOOL)).is_ok_and(|s| s.contains(needle))).await
}

#[tokio::test]
async fn a_prompt_gets_context_and_the_session_is_written_when_it_ends() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let live = start(cfg(&url, &dir, Duration::from_secs(600))).await;
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    let input: InputSubmittedParams = event(json!({
        "sessionId": "s1",
        "content": [{"type": "text", "text": "Where does the amber renderer deploy?"}],
        "structuredContent": {"cwd": "/w/atlas", "repo": "atlas", "branch": "main"}
    }));
    let reply = live
        .client
        .request(&input, &schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(reply.context.len(), 1);
    assert_eq!(reply.context[0].id.as_deref(), Some("mem-default"));
    let recall = &seen(&calls, "/v1/graphs/default/recalls")[0];
    assert_eq!(recall["sessionKey"], "s1");
    assert_eq!(recall["workspace"], "atlas");
    assert_eq!(recall["includeSource"], false);
    assert_eq!(recall["includeContext"], false);
    assert_eq!(recall["withMemories"], true);

    let tool: ToolFinishedParams = event(json!({
        "sessionId": "s1",
        "call": {"name": "Write", "arguments": {"file_path": "src/gateway.rs", "content": "secret"}},
        "outcome": {"status": "succeeded"}
    }));
    let model: ModelFinishedParams = event(json!({
        "sessionId": "s1",
        "outcome": {"status": "succeeded", "output": {"content": [{"type": "text", "text": "It deploys behind the copper gateway."}]}}
    }));
    let end: SessionEndedParams = event(json!({"sessionId": "s1"}));
    live.client.notify(&tool).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(until_spooled(&dir, "src/gateway.rs").await);
    live.client.notify(&model).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(until_spooled(&dir, "It deploys behind the copper gateway.").await);
    live.client.notify(&end).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;

    assert!(until(|| seen(&calls, "/apply").len() == 1).await);
    let ws = writes(&calls);
    let texts: Vec<&str> = ws.iter().filter_map(|t| t["content"].as_str()).collect();
    assert_eq!(ws.len(), 3, "{ws:?}");
    assert!(texts[0].starts_with("Where does"), "{texts:?}");
    assert_eq!(
        texts[1],
        "tool: Write\nfile_path: src/gateway.rs\nstatus: success"
    );
    assert!(!texts.iter().any(|t| t.contains("secret")));
    let apply = &seen(&calls, "/v1/graphs/default/apply")[0];
    assert_eq!(apply["session_key"], "s1");
    assert!(
        apply["operations"]
            .as_array()
            .is_some_and(|ops| ops.iter().all(|op| op["workspace"] == "atlas"))
    );
    assert!(until(|| std::fs::read_to_string(dir.join(SPOOL)).is_ok_and(|s| s.is_empty())).await);

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compaction_flushes_spooled_turns_immediately_while_keeping_session_workspace() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let live = start(cfg(&url, &dir, Duration::from_secs(600))).await;
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    let input: InputSubmittedParams = event(json!({
        "sessionId": "s-compact",
        "content": [{"type": "text", "text": "Where does the amber renderer deploy?"}],
        "structuredContent": {"cwd": "/w/atlas", "repo": "atlas", "branch": "main"}
    }));
    let _ = live
        .client
        .request(&input, &schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let model: ModelFinishedParams = event(json!({
        "sessionId": "s-compact",
        "outcome": {"status": "succeeded", "output": {"content": [{"type": "text", "text": "Behind the copper gateway."}]}}
    }));
    live.client.notify(&model).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(until_spooled(&dir, "Behind the copper gateway.").await);
    assert!(seen(&calls, "/apply").is_empty());

    let compact: ContextCompactionRequestedParams = event(json!({
        "sessionId": "s-compact",
        "reason": "context limit approaching"
    }));
    live.client
        .notify(&compact)
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;

    assert!(until(|| seen(&calls, "/apply").len() == 1).await);
    assert!(until(|| std::fs::read_to_string(dir.join(SPOOL)).is_ok_and(|s| s.is_empty())).await);
    let first_apply = &seen(&calls, "/v1/graphs/default/apply")[0];
    assert_eq!(first_apply["session_key"], "s-compact");
    assert_eq!(writes(&calls).len(), 2);

    let after: ModelFinishedParams = event(json!({
        "sessionId": "s-compact",
        "outcome": {"status": "succeeded", "output": {"content": [{"type": "text", "text": "Confirmed post-compaction."}]}}
    }));
    let end: SessionEndedParams = event(json!({"sessionId": "s-compact"}));
    live.client.notify(&after).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(until_spooled(&dir, "Confirmed post-compaction.").await);
    live.client.notify(&end).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;

    assert!(until(|| seen(&calls, "/apply").len() == 2).await);
    let second_apply = &seen(&calls, "/v1/graphs/default/apply")[1];
    assert_eq!(second_apply["operations"][0]["workspace"], "atlas");

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn workspace_routing_sends_both_recall_and_flushed_writes_to_the_routed_graph() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.default_graph = "personal".to_owned();
    config.workspace_graphs = BTreeMap::from([
        ("/Users/alice/work".to_owned(), "work".to_owned()),
        ("/Users/alice/work/acme".to_owned(), "acme".to_owned()),
    ]);
    let live = start(config).await;
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    let input_acme: InputSubmittedParams = event(json!({
        "sessionId": "s-acme",
        "content": [{"type": "text", "text": "Where does the amber renderer deploy?"}],
        "structuredContent": {"cwd": "/Users/alice/work/acme/service", "repo": "acme", "branch": "main"}
    }));
    let reply = live
        .client
        .request(&input_acme, &schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(reply.context[0].id.as_deref(), Some("mem-acme"));
    assert_eq!(seen(&calls, "/v1/graphs/acme/recalls").len(), 1);

    let compact: ContextCompactionRequestedParams = event(json!({
        "sessionId": "s-acme",
        "reason": "auto"
    }));
    live.client
        .notify(&compact)
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;

    assert!(until(|| seen(&calls, "/v1/graphs/acme/apply").len() == 1).await);
    assert!(until(|| std::fs::read_to_string(dir.join(SPOOL)).is_ok_and(|s| s.is_empty())).await);

    let after: ModelFinishedParams = event(json!({
        "sessionId": "s-acme",
        "outcome": {"status": "succeeded", "output": {"content": [{"type": "text", "text": "Still in acme after compaction."}]}}
    }));
    let end: SessionEndedParams = event(json!({"sessionId": "s-acme"}));
    live.client.notify(&after).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(until_spooled(&dir, "Still in acme after compaction.").await);
    live.client.notify(&end).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;

    assert!(until(|| seen(&calls, "/v1/graphs/acme/apply").len() == 2).await);

    let personal_before = seen(&calls, "/v1/graphs/personal/recalls").len();
    let input_fallback: InputSubmittedParams = event(json!({
        "sessionId": "s-personal",
        "content": [{"type": "text", "text": "Where does the amber renderer deploy?"}],
        "structuredContent": {"cwd": "/Users/alice/notes", "repo": "notes"}
    }));
    let reply = live
        .client
        .request(&input_fallback, &schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(reply.context[0].id.as_deref(), Some("mem-personal"));
    assert_eq!(
        seen(&calls, "/v1/graphs/personal/recalls").len(),
        personal_before + 1
    );

    let end_personal: SessionEndedParams = event(json!({"sessionId": "s-personal"}));
    live.client
        .notify(&end_personal)
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(until(|| seen(&calls, "/v1/graphs/personal/apply").len() == 1).await);

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn discovery_and_native_http_hook_endpoints_work_for_claude_continue_copilot_and_errors() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.workspace_graphs = BTreeMap::from([("/Users/alice/work".to_owned(), "work".to_owned())]);
    let live = start(config).await;
    let http = test_http();

    let disc = http
        .get(format!("{}/.well-known/aclp", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("discovery: {e}"));
    assert_eq!(disc.status(), reqwest::StatusCode::OK);
    let disc_json: Value = disc
        .json()
        .await
        .unwrap_or_else(|e| panic!("discovery json: {e}"));
    assert_eq!(disc_json["name"], "superaligned");
    assert_eq!(disc_json["endpoint"], format!("{}/aclp", live.base_url));

    let aclp_get = http
        .get(format!("{}/aclp", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("aclp get: {e}"));
    assert_eq!(aclp_get.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);

    let resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "SessionStart",
            "session_id": "cc-1",
            "cwd": "/Users/alice/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude session start: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let ss_body: Value = resp.json().await.unwrap_or_default();
    assert_eq!(
        ss_body["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    assert!(
        ss_body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("<superaligned-memory>")
                && s.contains("workspace `billing`")
                && s.contains("recall")),
        "{ss_body}"
    );

    let resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "cc-1",
            "prompt": "Where does the amber renderer deploy?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude prompt: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        body["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    assert!(
        body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("<superaligned-memory>")
                && s.contains("Graph work:")
                && s.contains("recall")
                && s.contains("remember")
                && s.contains("</superaligned-memory>")),
        "{body}"
    );
    assert_eq!(seen(&calls, "/v1/graphs/work/recalls").len(), 1);

    let resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "PostToolUse",
            "session_id": "cc-1",
            "tool_name": "Write",
            "tool_input": {"file_path": "src/deploy.rs", "content": "hidden"}
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude tool: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert_eq!(resp.json::<Value>().await.unwrap_or_default(), json!({}));

    let resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "PreCompact",
            "session_id": "cc-1",
            "trigger": "auto"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude compact: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert_eq!(resp.json::<Value>().await.unwrap_or_default(), json!({}));

    assert!(until(|| seen(&calls, "/v1/graphs/work/apply").len() == 1).await);

    let resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "Stop",
            "session_id": "cc-1",
            "last_assistant_message": "Updated src/deploy.rs for copper gateway."
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude stop: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert_eq!(resp.json::<Value>().await.unwrap_or_default(), json!({}));

    let resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "SessionEnd",
            "session_id": "cc-1",
            "reason": "logout"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude end: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert!(until(|| seen(&calls, "/v1/graphs/work/apply").len() == 2).await);
    let second_apply = &seen(&calls, "/v1/graphs/work/apply")[1];
    assert_eq!(
        second_apply["operations"][0]["content"],
        "Updated src/deploy.rs for copper gateway."
    );
    assert_eq!(second_apply["operations"][0]["workspace"], "billing");

    let resp = http
        .post(format!("{}/aclp/hooks/continue", live.base_url))
        .json(&json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "cont-1",
            "prompt": "Where does the amber renderer deploy?",
            "cwd": "/tmp/personal"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("continue prompt: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        body["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    assert!(
        body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("copper gateway")),
        "{body}"
    );

    let resp = http
        .post(format!("{}/aclp/hooks/copilot", live.base_url))
        .json(&json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "cop-vscode-1",
            "prompt": "Where does the amber renderer deploy?",
            "cwd": "/Users/alice/work/copilot-app"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("copilot vscode prompt: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        body["hookSpecificOutput"]["hookEventName"],
        "UserPromptSubmit"
    );
    assert!(
        body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("<superaligned-memory>")
                && s.contains("Graph work:")
                && s.contains("recall")
                && s.contains("remember")
                && s.contains("</superaligned-memory>")),
        "{body}"
    );

    let resp = http
        .post(format!(
            "{}/aclp/hooks/copilot?event=userPromptTransformed",
            live.base_url
        ))
        .json(&json!({
            "sessionId": "cop-cli-1",
            "prompt": "Where does the amber renderer deploy?",
            "transformedPrompt": "Where does the amber renderer deploy?",
            "cwd": "/Users/alice/work/cli-app"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("copilot cli prompt: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        body["modifiedTransformedPrompt"].as_str().is_some_and(|s| s
            .contains("<superaligned-memory>")
            && s.contains("Graph work:")
            && s.contains("remember")
            && s.contains("</superaligned-memory>\n\nWhere does the amber renderer deploy?")),
        "{body}"
    );

    let resp = http
        .post(format!(
            "{}/aclp/hooks/cursor?event=beforeSubmitPrompt",
            live.base_url
        ))
        .json(&json!({
            "conversation_id": "cur-1",
            "prompt": "Where does the amber renderer deploy?",
            "workspace_roots": ["/tmp/cursor-repo"]
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("cursor prompt: {e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        resp.json::<Value>().await.unwrap_or_default(),
        json!({"continue": true})
    );

    let bad_json = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .body("not-json")
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(bad_json.status(), reqwest::StatusCode::BAD_REQUEST);

    let missing_event = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({"session_id": "s1"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(missing_event.status(), reqwest::StatusCode::BAD_REQUEST);

    let unknown_harness = http
        .post(format!("{}/aclp/hooks/not-a-harness", live.base_url))
        .json(&json!({"hook_event_name": "Stop", "session_id": "s1"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(unknown_harness.status(), reqwest::StatusCode::NOT_FOUND);

    let wrong_method = http
        .get(format!("{}/aclp/hooks/claude-code", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        wrong_method.status(),
        reqwest::StatusCode::METHOD_NOT_ALLOWED
    );

    let oversized = "a".repeat(MAX_HOOK_BODY_BYTES + 64);
    let too_big = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .body(oversized)
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(too_big.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn buffered_turns_survive_a_restart_and_flush_when_idle() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let live = start(cfg(&url, &dir, Duration::from_secs(600))).await;
    let model: ModelFinishedParams = event(json!({
        "sessionId": "s2",
        "outcome": {"status": "succeeded", "output": {"content": [{"type": "text", "text": "Release notes go in CHANGELOG.md."}]}}
    }));
    live.client.notify(&model).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;
    assert!(
        until(|| std::fs::read_to_string(dir.join(SPOOL)).is_ok_and(|s| s.contains("CHANGELOG")))
            .await
    );
    halt(live).await;
    assert!(seen(&calls, "/apply").is_empty());

    let b = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(b.pending(), 1);
    drop(b);

    let live = start(cfg(&url, &dir, Duration::from_millis(100))).await;
    assert!(until(|| seen(&calls, "/apply").len() == 1).await);
    assert_eq!(
        writes(&calls)[0]["content"],
        "Release notes go in CHANGELOG.md."
    );
    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn import_chunks_a_file_and_writes_it_as_memories() {
    let (url, calls) = engine().await;
    let dir = tmp();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let file = dir.join("runbook.md");
    std::fs::write(
        &file,
        "Payments API is tier 1.\n\nEscalation opens a P1 incident.",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let path = file.display().to_string();
    let out = superaligned_worker::import(
        &cfg(&url, &dir, Duration::from_secs(1)),
        "ops",
        std::slice::from_ref(&path),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out, [format!("{path}: 1 chunk(s) written to ops")]);
    let m = &seen(&calls, "/v1/graphs/ops/apply")[0];
    assert_eq!(m["operations"][0]["document_ref"], path);
    assert_eq!(
        m["operations"][0]["content"],
        "Payments API is tier 1.\n\nEscalation opens a P1 incident."
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_changed_file_is_imported_again_and_an_unchanged_one_is_a_replay() {
    let (url, calls) = engine().await;
    let dir = tmp();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let file = dir.join("notes.md");
    let path = file.display().to_string();
    let config = cfg(&url, &dir, Duration::from_secs(1));
    for text in [
        "Deploys happen on Friday.",
        "Deploys happen on Friday.",
        "Deploys happen on Monday.",
    ] {
        std::fs::write(&file, text).unwrap_or_else(|e| panic!("{e}"));
        superaligned_worker::import(&config, "ops", std::slice::from_ref(&path))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let keys: Vec<Value> = seen(&calls, "/v1/graphs/ops/apply")
        .iter()
        .map(|m| m["idempotency_key"].clone())
        .collect();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0], keys[1]);
    assert_ne!(keys[1], keys[2]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn import_with_session_key_and_workspace_tags_chunks() {
    let (url, calls) = engine().await;
    let dir = tmp();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let file = dir.join("chat.md");
    std::fs::write(&file, "User prefers morning standups at 9am.")
        .unwrap_or_else(|e| panic!("{e}"));
    let path = file.display().to_string();
    let out = superaligned_worker::import_with(
        &cfg(&url, &dir, Duration::from_secs(1)),
        "ops",
        std::slice::from_ref(&path),
        Some("agent:main:whatsapp:dm:42"),
        Some("openclaw:dm:main"),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out, [format!("{path}: 1 chunk(s) written to ops")]);
    let m = &seen(&calls, "/v1/graphs/ops/apply")[0];
    assert_eq!(m["session_key"], "agent:main:whatsapp:dm:42");
    assert_eq!(
        m["operations"][0]["session_key"],
        "agent:main:whatsapp:dm:42"
    );
    assert_eq!(m["operations"][0]["workspace"], "openclaw:dm:main");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn healthz_readyz_probe_and_bearer_auth_work_end_to_end() {
    let (url, _calls) = engine().await;
    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.aclp_token = Some("worker-secret-token".to_owned());
    let live = start(config).await;
    let http = test_http();

    let health = http
        .get(format!("{}/healthz", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("healthz: {e}"));
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    let hbody: Value = health.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hbody["ok"], true);
    assert_eq!(hbody["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(hbody["provider"], "passthrough");
    assert_eq!(hbody["default_graph"], "default");
    assert_eq!(hbody["spool_sessions"], 0);
    assert_eq!(hbody["spool_turns"], 0);
    assert_eq!(hbody["failed_turns"], 0);

    let ready = http
        .get(format!("{}/readyz", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("readyz: {e}"));
    assert_eq!(ready.status(), reqwest::StatusCode::OK);
    assert_eq!(
        ready.json::<Value>().await.unwrap_or_default(),
        json!({"ok": true})
    );

    assert!(
        superaligned_worker::probe_health(&format!("{}/healthz", live.base_url))
            .await
            .is_ok()
    );

    let no_auth_hook = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live.base_url
        ))
        .json(
            &json!({"sessionId": "agent:main:whatsapp:dm:1", "prompt": "Where does amber deploy?"}),
        )
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(no_auth_hook.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(
        no_auth_hook.json::<Value>().await.unwrap_or_default(),
        json!({"error": "unauthorized"})
    );

    let bad_auth_aclp = http
        .post(format!("{}/aclp", live.base_url))
        .header("authorization", "Bearer wrong-token")
        .json(&json!({}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(bad_auth_aclp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let ok_hook = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live.base_url
        ))
        .header("authorization", "Bearer worker-secret-token")
        .json(
            &json!({"sessionId": "agent:main:whatsapp:dm:1", "prompt": "Where does amber deploy?"}),
        )
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ok_hook.status(), reqwest::StatusCode::OK);

    let health_after: Value = http
        .get(format!("{}/healthz", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(health_after["spool_sessions"], 1);
    assert_eq!(health_after["spool_turns"], 1);

    halt(live).await;

    let closed_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let dead_addr = closed_listener
        .local_addr()
        .unwrap_or_else(|e| panic!("{e}"));
    drop(closed_listener);
    assert!(
        superaligned_worker::probe_health(&format!("http://{dead_addr}/healthz"))
            .await
            .is_err()
    );

    let dir2 = tmp();
    let dead_engine_cfg = cfg(
        &format!("http://{dead_addr}"),
        &dir2,
        Duration::from_secs(60),
    );
    let live2 = start(dead_engine_cfg).await;
    let not_ready = http
        .get(format!("{}/readyz", live2.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(not_ready.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = not_ready.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().is_some_and(|s| !s.is_empty()));
    halt(live2).await;

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[tokio::test]
async fn retry_endpoint_requeues_failed_turns_into_the_running_worker() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.aclp_token = Some("worker-secret-token".to_owned());
    let live = start(config).await;
    let http = test_http();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        dir.join(superaligned_worker::buffer::FAILED),
        concat!(
            r#"{"session":"s-failed","id":"t1","role":"user","content":"The billing service lives in Frankfurt.","at":"2026-12-01T10:00:00Z"}"#,
            "\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let unauthorized = http
        .post(format!("{}/retry", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);

    let wrong_method = http
        .get(format!("{}/retry", live.base_url))
        .header("authorization", "Bearer worker-secret-token")
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        wrong_method.status(),
        reqwest::StatusCode::METHOD_NOT_ALLOWED
    );

    let res = http
        .post(format!("{}/retry", live.base_url))
        .header("authorization", "Bearer worker-secret-token")
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    assert_eq!(
        res.json::<Value>().await.unwrap_or_default(),
        json!({"turns": 1, "sessions": 1, "duplicates": 0})
    );
    assert!(
        until(|| writes(&calls).iter().any(|op| op
            .to_string()
            .contains("billing service lives in Frankfurt")))
        .await,
        "{:?}",
        calls.lock().map(|c| c.clone()).unwrap_or_default()
    );
    assert_eq!(
        std::fs::read_to_string(dir.join(superaligned_worker::buffer::FAILED)).unwrap_or_default(),
        ""
    );

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn openclaw_capture_only_tools_and_assistant_messages_behave_correctly() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.capture_tools = vec!["custom_deploy".to_owned()];
    let live = start(config).await;
    let http = test_http();
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    let resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build&capture_only=1",
            live.base_url
        ))
        .json(&json!({
            "sessionKey": "agent:main:whatsapp:dm:555",
            "prompt": "Remember that my favorite tea is sencha."
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    assert_eq!(resp.json::<Value>().await.unwrap_or_default(), json!({}));
    assert!(seen(&calls, "/recalls").is_empty());

    let aclp_capture_only: InputSubmittedParams = event(json!({
        "sessionId": "agent:main:whatsapp:dm:555",
        "content": [{"type": "text", "text": "Also remember I prefer morning meetings."}],
        "structuredContent": {"captureOnly": true}
    }));
    let reply = live
        .client
        .request(&aclp_capture_only, &schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(reply.context.is_empty());
    assert!(seen(&calls, "/recalls").is_empty());

    for (tool_name, params) in [
        ("exec", json!({"command": "systemctl restart app"})),
        ("message", json!({"channel": "whatsapp", "action": "send"})),
        ("memory_write", json!({"path": "notes.md"})),
        ("custom_deploy", json!({"action": "promote"})),
        ("memory_search", json!({"pattern": "tea"})),
    ] {
        let resp = http
            .post(format!(
                "{}/aclp/hooks/openclaw?event=after_tool_call",
                live.base_url
            ))
            .json(&json!({
                "sessionKey": "agent:main:whatsapp:dm:555",
                "toolName": tool_name,
                "params": params
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
    }

    let resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=llm_output",
            live.base_url
        ))
        .json(&json!({
            "sessionKey": "agent:main:whatsapp:dm:555",
            "assistantTexts": ["Noted your tea and meeting preferences."]
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=agent_end",
            live.base_url
        ))
        .json(&json!({
            "sessionKey": "agent:main:whatsapp:dm:555",
            "messages": [
                {"role": "user", "content": "Thanks"},
                {"role": "assistant", "content": [{"type": "text", "text": "All saved in memory."}]}
            ]
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=session_end",
            live.base_url
        ))
        .json(&json!({"sessionKey": "agent:main:whatsapp:dm:555"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    assert!(until(|| seen(&calls, "/apply").len() == 1).await);
    let ws = writes(&calls);
    let texts: Vec<&str> = ws.iter().filter_map(|t| t["content"].as_str()).collect();
    assert_eq!(ws.len(), 8, "{texts:?}");
    assert!(texts.iter().any(|t| t.contains("sencha")));
    assert!(texts.iter().any(|t| t.contains("morning meetings")));
    assert!(texts.iter().any(|t| t.starts_with("tool: exec")));
    assert!(texts.iter().any(|t| t.starts_with("tool: message")));
    assert!(texts.iter().any(|t| t.starts_with("tool: memory_write")));
    assert!(texts.iter().any(|t| t.starts_with("tool: custom_deploy")));
    assert!(!texts.iter().any(|t| t.contains("memory_search")));
    assert!(texts.contains(&"Noted your tea and meeting preferences."));
    assert!(texts.contains(&"All saved in memory."));
    assert!(
        ws.iter()
            .all(|op| op["workspace"].as_str() == Some("openclaw:dm:main")),
        "{ws:?}"
    );

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn scoped_engine() -> (String, Calls) {
    let calls: Calls = Arc::default();
    let router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/recalls"), b);
                    Json(json!({
                        "context": "", "truncated": false, "includedMemories": [], "omitted": [],
                        "settings": {},
                        "memories": [
                            {"id": "mem-dm", "content": "PRIVATE DM SECRET: bank pin 9999"},
                            {"id": "mem-group", "content": "GROUP FACT: Friday team lunch at noon"}
                        ]
                    }))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/nodes/{id}",
            get(|Path((_g, id)): Path<(String, String)>| async move {
                let ws = if id == "mem-group" {
                    "openclaw:group:whatsapp:120363@g.us"
                } else {
                    "openclaw:dm:main"
                };
                Json(json!({
                    "id": id,
                    "type": "fact",
                    "properties": {"workspace": ws},
                    "content": "node",
                    "provenance": {}
                }))
            }),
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
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind scoped engine: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    (format!("http://{addr}"), calls)
}

#[tokio::test]
async fn openclaw_routes_agent_graphs_and_isolates_group_recall_from_dm_memories() {
    let (url, calls) = scoped_engine().await;
    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.default_graph = "personal".to_owned();
    config.agent_graphs = BTreeMap::from([("work".to_owned(), "work_graph".to_owned())]);
    let live = start(config).await;
    let http = test_http();

    let dm_resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live.base_url
        ))
        .json(&json!({
            "sessionId": "agent:work:telegram:dm:12345",
            "prompt": "What is our deployment schedule?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(dm_resp.status(), reqwest::StatusCode::OK);
    let dm_recalls = seen(&calls, "/v1/graphs/work_graph/recalls");
    assert_eq!(dm_recalls.len(), 1);
    assert_eq!(dm_recalls[0]["workspace"], "openclaw:dm:work");

    let _ = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=session_end",
            live.base_url
        ))
        .json(&json!({"sessionId": "agent:work:telegram:dm:12345"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(until(|| seen(&calls, "/v1/graphs/work_graph/apply").len() == 1).await);
    let dm_apply = &seen(&calls, "/v1/graphs/work_graph/apply")[0];
    assert_eq!(dm_apply["operations"][0]["workspace"], "openclaw:dm:work");

    let personal_before = seen(&calls, "/v1/graphs/personal/recalls").len();
    let group_resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live.base_url
        ))
        .json(&json!({
            "sessionId": "agent:main:whatsapp:group:120363@g.us",
            "cwd": "/Users/alice/private-repo",
            "prompt": "What are the plans for Friday lunch and bank pin?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(group_resp.status(), reqwest::StatusCode::OK);
    let group_body: Value = group_resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let ctx = group_body["context"].as_str().unwrap_or_default();
    assert!(ctx.contains("Friday team lunch"), "{group_body}");
    assert!(!ctx.contains("PRIVATE DM SECRET"), "{group_body}");
    let group_recalls = seen(&calls, "/v1/graphs/personal/recalls");
    assert_eq!(group_recalls.len(), personal_before + 1);
    assert_eq!(
        group_recalls[personal_before]["workspace"],
        "openclaw:group:whatsapp:120363@g.us"
    );

    let _ = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=session_end",
            live.base_url
        ))
        .json(&json!({"sessionId": "agent:main:whatsapp:group:120363@g.us"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(until(|| seen(&calls, "/v1/graphs/personal/apply").len() == 1).await);
    let group_apply = &seen(&calls, "/v1/graphs/personal/apply")[0];
    assert_eq!(
        group_apply["operations"][0]["workspace"],
        "openclaw:group:whatsapp:120363@g.us"
    );

    halt(live).await;

    let dir2 = tmp();
    let mut allow_cfg = cfg(&url, &dir2, Duration::from_secs(600));
    allow_cfg.default_graph = "personal".to_owned();
    allow_cfg.allow_dm_in_groups = true;
    let live2 = start(allow_cfg).await;
    let allowed_resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live2.base_url
        ))
        .json(&json!({
            "sessionId": "agent:main:whatsapp:group:120363@g.us",
            "prompt": "What are the plans for Friday lunch and bank pin?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(allowed_resp.status(), reqwest::StatusCode::OK);
    let allowed_body: Value = allowed_resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let allowed_ctx = allowed_body["context"].as_str().unwrap_or_default();
    assert!(allowed_ctx.contains("PRIVATE DM SECRET"), "{allowed_body}");
    assert!(allowed_ctx.contains("Friday team lunch"), "{allowed_body}");

    halt(live2).await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

async fn enriched_scoped_engine() -> (String, Calls) {
    let calls: Calls = Arc::default();
    let router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/recalls"), b);
                    let memories = if g == "enriched" {
                        json!([
                            {
                                "id": "mem-dm",
                                "content": "PRIVATE DM SECRET: bank pin 9999",
                                "category": "fact",
                                "workspace": "openclaw:dm:main"
                            },
                            {
                                "id": "mem-group",
                                "content": "GROUP FACT: Friday team lunch at noon",
                                "category": "decision",
                                "entityRef": "project:lunch",
                                "workspace": "openclaw:group:whatsapp:120363@g.us",
                                "relations": [
                                    {"edge": "depends_on", "target": "node-cat", "targetLabel": "catering"},
                                    {"edge": "supersedes", "target": "mem-old"},
                                    {"edge": "related", "target": "mem-extra", "targetLabel": "dropped"}
                                ]
                            }
                        ])
                    } else {
                        json!([
                            {"id": "mem-dm", "content": "PRIVATE DM SECRET: bank pin 9999"},
                            {"id": "mem-group", "content": "GROUP FACT: Friday team lunch at noon"}
                        ])
                    };
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": memories
                    }))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/nodes/{id}",
            get(
                |State(c): State<Calls>, Path((g, id)): Path<(String, String)>| async move {
                    record(&c, format!("/v1/graphs/{g}/nodes/{id}"), json!({}));
                    let ws = if id == "mem-group" {
                        "openclaw:group:whatsapp:120363@g.us"
                    } else {
                        "openclaw:dm:main"
                    };
                    Json(json!({
                        "id": id,
                        "type": "fact",
                        "properties": {"workspace": ws},
                        "content": "node",
                        "provenance": {}
                    }))
                },
            ),
        )
        .with_state(Arc::clone(&calls));
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind enriched scoped engine: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    (format!("http://{addr}"), calls)
}

#[tokio::test]
async fn group_recall_uses_inline_workspace_without_node_fetches_and_formats_enriched_memories() {
    let (url, calls) = enriched_scoped_engine().await;
    let http = test_http();

    let dir_enriched = tmp();
    let mut enriched_cfg = cfg(&url, &dir_enriched, Duration::from_secs(600));
    enriched_cfg.default_graph = "enriched".to_owned();
    let live_enriched = start(enriched_cfg).await;

    let resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live_enriched.base_url
        ))
        .json(&json!({
            "sessionId": "agent:main:whatsapp:group:120363@g.us",
            "prompt": "What are the plans for Friday lunch and bank pin?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let ctx = body["context"].as_str().unwrap_or_default();
    assert!(
        ctx.contains(
            "[decision | id:mem-group | about project:lunch] GROUP FACT: Friday team lunch at noon"
        ),
        "{body}"
    );
    assert!(ctx.contains("  -> depends_on catering"), "{body}");
    assert!(ctx.contains("  -> supersedes mem-old"), "{body}");
    assert!(!ctx.contains("dropped"), "{body}");
    assert!(!ctx.contains("PRIVATE DM SECRET"), "{body}");
    let node_fetches_enriched = calls
        .lock()
        .map(|c| c.iter().filter(|(p, _)| p.contains("/nodes/")).count())
        .unwrap_or(0);
    assert_eq!(node_fetches_enriched, 0);

    halt(live_enriched).await;

    let dir_legacy = tmp();
    let mut legacy_cfg = cfg(&url, &dir_legacy, Duration::from_secs(600));
    legacy_cfg.default_graph = "legacy".to_owned();
    let live_legacy = start(legacy_cfg).await;

    let legacy_resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live_legacy.base_url
        ))
        .json(&json!({
            "sessionId": "agent:main:whatsapp:group:120363@g.us",
            "prompt": "What are the plans for Friday lunch and bank pin?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(legacy_resp.status(), reqwest::StatusCode::OK);
    let legacy_body: Value = legacy_resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let legacy_ctx = legacy_body["context"].as_str().unwrap_or_default();
    assert!(
        legacy_ctx.contains("GROUP FACT: Friday team lunch at noon"),
        "{legacy_body}"
    );
    assert!(!legacy_ctx.contains("PRIVATE DM SECRET"), "{legacy_body}");
    let node_fetches_legacy = calls
        .lock()
        .map(|c| c.iter().filter(|(p, _)| p.contains("/nodes/")).count())
        .unwrap_or(0);
    assert_eq!(node_fetches_legacy, 2);

    halt(live_legacy).await;
    let _ = std::fs::remove_dir_all(&dir_enriched);
    let _ = std::fs::remove_dir_all(&dir_legacy);
}

#[tokio::test]
async fn session_start_injects_capped_playbook_index_for_workspace_and_global() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new()
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(
                |State(seen): State<Arc<Mutex<Vec<String>>>>,
                 axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
                    let q = q.unwrap_or_default();
                    if let Ok(mut g) = seen.lock() {
                        g.push(q.clone());
                    }
                    let scoped = json!({"id": "pb_ws", "name": "Deploy Billing", "workspace": "billing", "lifecycle": "active"});
                    let global = json!({"id": "pb_g", "name": "Cut A Release", "lifecycle": "active"});
                    let other = json!({"id": "pb_o", "name": "Other Repo Flow", "workspace": "other", "lifecycle": "active"});
                    let items = if q.contains("workspace=billing") {
                        vec![scoped]
                    } else {
                        vec![scoped, global, other]
                    };
                    Json(json!({"graph": "default", "enabled": true, "playbooks": items}))
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let dir = tmp();
    let mut c = cfg(&format!("http://{addr}"), &dir, Duration::from_secs(600));
    c.playbook_index = true;
    let live = start(c).await;
    let http = test_http();
    let body: Value = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "SessionStart",
            "session_id": "cc-pb-index",
            "cwd": "/Users/alice/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .json()
        .await
        .unwrap_or_default();
    let ctx = body["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(ctx.contains("Playbooks for `billing` and global:"), "{ctx}");
    assert!(ctx.contains("- pb_ws: Deploy Billing\n"), "{ctx}");
    assert!(ctx.contains("- pb_g: Cut A Release [global]\n"), "{ctx}");
    assert!(!ctx.contains("Other Repo Flow"), "{ctx}");
    assert!(ctx.contains("`get` with a playbook id"), "{ctx}");
    assert!(ctx.contains("`playbook_report`"), "{ctx}");
    let queries = seen.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(queries.len(), 2, "{queries:?}");
    assert!(
        queries.iter().all(|q| q.contains("lifecycle=active")),
        "{queries:?}"
    );

    let health: Value = http
        .get(format!("{}/healthz", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(health["features"]["playbook_index"], true);

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn session_started_emits_orientation_once_resets_after_compaction_and_respects_toggle() {
    let dir = tmp();
    let live = start(cfg("http://127.0.0.1:1", &dir, Duration::from_secs(600))).await;
    let ctx_schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    let ss_first: SessionStartedParams = event(json!({
        "sessionId": "s-orient"
    }));
    let first = live
        .client
        .request(&ss_first, &ctx_schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(first.context.len(), 1);
    assert_eq!(
        first.context[0].id.as_deref(),
        Some("superaligned-orientation")
    );
    assert!(first.context[0].content.starts_with("<superaligned-memory"));
    assert!(
        first.context[0]
            .content
            .contains("Superaligned persistent memory is active for this session.")
    );
    assert!(first.context[0].content.contains("recall"));
    assert!(first.context[0].content.contains("correct"));

    let second = live
        .client
        .request(&ss_first, &ctx_schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(second.context.is_empty());

    let http = test_http();
    let compact_resp = http
        .post(format!("{}/aclp/hooks/claude-code", live.base_url))
        .json(&json!({
            "hook_event_name": "PreCompact",
            "session_id": "s-orient"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(compact_resp.status(), reqwest::StatusCode::OK);

    let after_compact = live
        .client
        .request(&ss_first, &ctx_schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(after_compact.context.len(), 1);
    assert_eq!(
        after_compact.context[0].id.as_deref(),
        Some("superaligned-orientation")
    );

    let health: Value = http
        .get(format!("{}/healthz", live.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(health["features"]["session_instructions"], true);

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);

    let dir_off = tmp();
    let mut off_cfg = cfg("http://127.0.0.1:1", &dir_off, Duration::from_secs(600));
    off_cfg.session_instructions = false;
    let live_off = start(off_cfg).await;

    let off_reply = live_off
        .client
        .request(&ss_first, &ctx_schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(off_reply.context.is_empty());

    let off_health: Value = http
        .get(format!("{}/healthz", live_off.base_url))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(off_health["features"]["session_instructions"], false);

    halt(live_off).await;
    let _ = std::fs::remove_dir_all(&dir_off);
}

#[tokio::test]
async fn openclaw_group_routes_bypass_workspace_dirs_allows_dm_in_groups_and_normalizes_ctx_hooks()
{
    let calls: Calls = Arc::default();
    let router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/recalls"), b.clone());
                    let strict = b["strictWorkspace"].as_bool().unwrap_or(true);
                    let target_ws = b["workspace"].as_str().unwrap_or("");
                    let mut memories = Vec::new();
                    if !strict || target_ws == "openclaw:dm:main" {
                        memories.push(json!({
                            "id": "mem-dm",
                            "content": "DM PREF: Alice prefers dark mode.",
                            "workspace": "openclaw:dm:main"
                        }));
                    }
                    if !strict || target_ws == "openclaw:group:whatsapp:120363@g.us" {
                        memories.push(json!({
                            "id": "mem-group-this",
                            "content": "GROUP THIS: standup at 10am.",
                            "workspace": "openclaw:group:whatsapp:120363@g.us"
                        }));
                    }
                    if !strict || target_ws == "openclaw:group:whatsapp:999999@g.us" {
                        memories.push(json!({
                            "id": "mem-group-other",
                            "content": "OTHER GROUP SECRET: project omega.",
                            "workspace": "openclaw:group:whatsapp:999999@g.us"
                        }));
                    }
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": memories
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
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    let url = format!("http://{addr}");

    let dir = tmp();
    let mut config = cfg(&url, &dir, Duration::from_secs(600));
    config.default_graph = "personal".to_owned();
    config.strict_workspace = true;
    config.allow_dm_in_groups = true;
    config.workspace_graphs = BTreeMap::from([(
        "/Users/alice/work/secret".to_owned(),
        "work_graph".to_owned(),
    )]);
    let live = start(config).await;
    let http = test_http();

    let resp = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live.base_url
        ))
        .json(&json!({
            "sessionKey": "agent:main:whatsapp:group:120363@g.us",
            "workspaceDir": "/Users/alice/work/secret",
            "prompt": "What are my preferences and standup time?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let ctx = body["context"].as_str().unwrap_or_default();
    assert!(ctx.contains("DM PREF: Alice prefers dark mode."), "{body}");
    assert!(ctx.contains("GROUP THIS: standup at 10am."), "{body}");
    assert!(!ctx.contains("OTHER GROUP SECRET"), "{body}");

    assert!(seen(&calls, "/v1/graphs/work_graph/recalls").is_empty());
    let personal_recalls = seen(&calls, "/v1/graphs/personal/recalls");
    assert_eq!(personal_recalls.len(), 1);
    assert_eq!(personal_recalls[0]["strictWorkspace"], false);

    let ctx_prompt = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=before_prompt_build",
            live.base_url
        ))
        .json(&json!({
            "ctx": {
                "sessionId": "s-ctx",
                "prompt": "deploy service"
            }
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ctx_prompt.status(), reqwest::StatusCode::OK);

    let err_hook = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=after_tool_call",
            live.base_url
        ))
        .json(&json!({
            "sessionId": "s-err",
            "toolName": "write",
            "error": {"message": "permission denied"}
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(err_hook.status(), reqwest::StatusCode::OK);

    let _ = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=agent_end",
            live.base_url
        ))
        .json(&json!({
            "sessionKey": "agent:main:whatsapp:group:120363@g.us",
            "workspaceDir": "/Users/alice/work/secret",
            "response": "Standup is at 10am."
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=session_end",
            live.base_url
        ))
        .json(&json!({"sessionKey": "agent:main:whatsapp:group:120363@g.us"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=session_end",
            live.base_url
        ))
        .json(&json!({"sessionId": "s-ctx"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = http
        .post(format!(
            "{}/aclp/hooks/openclaw?event=session_end",
            live.base_url
        ))
        .json(&json!({"sessionId": "s-err"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    assert!(until(|| seen(&calls, "/apply").len() == 3).await);
    assert!(seen(&calls, "/v1/graphs/work_graph/apply").is_empty());
    let group_apply = seen(&calls, "/v1/graphs/personal/apply");
    let group_writes: Vec<&Value> = group_apply
        .iter()
        .flat_map(|b| b["operations"].as_array().into_iter().flatten())
        .collect();
    assert!(
        group_writes.iter().any(|op| {
            op["content"].as_str() == Some("Standup is at 10am.")
                && op["workspace"].as_str() == Some("openclaw:group:whatsapp:120363@g.us")
        }),
        "{group_writes:?}"
    );
    assert!(
        group_writes
            .iter()
            .any(|op| op["content"].as_str() == Some("deploy service")),
        "{group_writes:?}"
    );

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn aclp_and_http_hook_sessions_stamp_session_key_and_writer_harness_on_apply() {
    let (url, calls) = engine().await;
    let dir = tmp();
    let live = start(cfg(&url, &dir, Duration::from_secs(600))).await;
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));

    let codex_client = Client::new(
        ClientOptions::new(format!("{}/aclp", live.base_url)).client(ClientInfo {
            name: "aclp-hooks".to_owned(),
            version: Some("0.1.0".to_owned()),
            harness: Some(SoftwareRef {
                name: "codex".to_owned(),
                version: Some("1.0".to_owned()),
            }),
        }),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let input: InputSubmittedParams = event(json!({
        "sessionId": "t1",
        "content": [{"type": "text", "text": "The billing queue runs on Postgres 18."}]
    }));
    let _ = codex_client
        .request(&input, &schema)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let end: SessionEndedParams = event(json!({"sessionId": "t1"}));
    codex_client.notify(&end).unwrap_or_else(|e| panic!("{e}"));

    assert!(until(|| seen(&calls, "/apply").len() == 1).await);
    let aclp_apply = &seen(&calls, "/apply")[0];
    assert_eq!(aclp_apply["session_key"], json!("t1"), "{aclp_apply}");
    assert_eq!(aclp_apply["agent"], json!("codex"), "{aclp_apply}");

    let http = test_http();
    let prompt_resp = http
        .post(format!(
            "{}/aclp/hooks/codex?event=UserPromptSubmit",
            live.base_url
        ))
        .json(&json!({
            "session_id": "t2",
            "prompt": "Canary rollouts pause for ten minutes before shifting traffic."
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(prompt_resp.status(), reqwest::StatusCode::OK);

    let end_resp = http
        .post(format!(
            "{}/aclp/hooks/codex?event=SessionEnd",
            live.base_url
        ))
        .json(&json!({"session_id": "t2"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(end_resp.status(), reqwest::StatusCode::OK);

    assert!(until(|| seen(&calls, "/apply").len() == 2).await);
    let applies = seen(&calls, "/apply");
    let hook_apply = applies
        .iter()
        .find(|body| body["session_key"] == json!("t2"))
        .unwrap_or_else(|| panic!("missing t2 apply: {applies:?}"));
    assert_eq!(hook_apply["agent"], json!("codex"), "{hook_apply}");

    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}
