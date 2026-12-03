#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp::events::{
    ContextCompactionRequestedParams, InputSubmittedParams, ModelFinishedParams,
    SessionEndedParams, ToolFinishedParams,
};
use aclp::{Client, ClientOptions};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use bfm_worker::buffer::{Buffer, SPOOL};
use bfm_worker::config::{DEFAULT_GRAPH, InferenceProvider, WorkerConfig};
use bfm_worker::hook::{MAX_HOOK_BODY_BYTES, context_schema};
use serde_json::{Value, json};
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
    std::env::temp_dir().join(format!("bfm-worker-it-{}", uuid::Uuid::new_v4().simple()))
}

fn cfg(url: &str, dir: &std::path::Path, idle: Duration) -> WorkerConfig {
    WorkerConfig {
        server_url: url.to_owned(),
        token: None,
        provider: InferenceProvider::Passthrough,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_port: 0,
        state_dir: dir.to_path_buf(),
        idle_flush: idle,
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
    let task = tokio::spawn(bfm_worker::serve(c, l, async {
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
    assert_eq!(recall["abstain"], true);
    assert_eq!(recall["sessionKey"], "s1");
    assert_eq!(recall["workspace"], "atlas");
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
    for r in [
        live.client.notify(&tool),
        live.client.notify(&model),
        live.client.notify(&end),
    ] {
        r.unwrap_or_else(|e| panic!("{e}"));
    }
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

    let after: ModelFinishedParams = event(json!({
        "sessionId": "s-acme",
        "outcome": {"status": "succeeded", "output": {"content": [{"type": "text", "text": "Still in acme after compaction."}]}}
    }));
    let end: SessionEndedParams = event(json!({"sessionId": "s-acme"}));
    live.client.notify(&after).unwrap_or_else(|e| panic!("{e}"));
    live.client.notify(&end).unwrap_or_else(|e| panic!("{e}"));
    let _ = live.client.flush().await;

    assert!(until(|| seen(&calls, "/v1/graphs/acme/apply").len() == 2).await);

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
    assert_eq!(seen(&calls, "/v1/graphs/personal/recalls").len(), 1);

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
    let http = reqwest::Client::new();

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
    assert_eq!(disc_json["name"], "bfm");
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
    assert_eq!(resp.json::<Value>().await.unwrap_or_default(), json!({}));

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
            .is_some_and(|s| s.contains("Graph work:")),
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
            .is_some_and(|s| s.contains("Graph work:")),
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
        body["modifiedTransformedPrompt"]
            .as_str()
            .is_some_and(|s| s.contains("Graph work:")
                && s.contains("Where does the amber renderer deploy?")),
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
    let out = bfm_worker::import(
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
