#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp::events::{
    InputSubmittedParams, ModelFinishedParams, SessionEndedParams, ToolFinishedParams,
};
use aclp::{Client, ClientOptions};
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use bfm_worker::buffer::{Buffer, SPOOL};
use bfm_worker::config::{InferenceProvider, WorkerConfig};
use bfm_worker::hook::context_schema;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

fn record(calls: &Calls, path: String, body: Value) {
    if let Ok(mut c) = calls.lock() {
        c.push((path, body));
    }
}

fn turns(calls: &Calls) -> Vec<Value> {
    seen(calls, "/mutate")
        .iter()
        .flat_map(|b| b["operations"].as_array().cloned().unwrap_or_default())
        .filter(|op| op["type"] == "turn")
        .map(|op| op["properties"].clone())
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
                    "degraded": false, "settings": {},
                    "memories": [{"id": "mem-1", "content": "The amber renderer deploys behind the copper gateway."}]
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
                Json(json!({"graph": g, "revision": 1, "hits": [], "degraded": false}))
            }),
        )
        .route(
            "/v1/graphs/{graph}/mutate",
            post(
                |State(c): State<Calls>, Path(g): Path<String>, Json(b): Json<Value>| async move {
                    record(&c, format!("/v1/graphs/{g}/mutate"), b);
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
        graph_instructions: BTreeMap::new(),
        aclp_port: 0,
        state_dir: dir.to_path_buf(),
        idle_flush: idle,
    }
}

struct Live {
    client: Client,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

async fn start(c: WorkerConfig) -> Live {
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let url = format!(
        "http://{}/aclp",
        l.local_addr().unwrap_or_else(|e| panic!("{e}"))
    );
    let (stop, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(bfm_worker::serve(c, l, async {
        let _ = rx.await;
    }));
    let client = Client::new(ClientOptions::new(url)).unwrap_or_else(|e| panic!("{e}"));
    Live { client, stop, task }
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
    assert_eq!(reply.context[0].id, "mem-1");
    let recall = &seen(&calls, "/v1/recalls")[0];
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

    assert!(until(|| seen(&calls, "/mutate").len() == 3).await);
    let turns = turns(&calls);
    let texts: Vec<&str> = turns.iter().filter_map(|t| t["content"].as_str()).collect();
    assert_eq!(turns.len(), 3, "{turns:?}");
    assert!(texts[0].starts_with("Where does"), "{texts:?}");
    assert_eq!(
        texts[1],
        "tool: Write\nfile_path: src/gateway.rs\nstatus: success"
    );
    assert!(!texts.iter().any(|t| t.contains("secret")));
    let mutate = &seen(&calls, "/v1/graphs/default/mutate")[0];
    assert_eq!(mutate["operations"][0]["properties"]["workspace"], "atlas");
    assert_eq!(mutate["operations"][1]["workspace"], "atlas");
    assert!(until(|| std::fs::read_to_string(dir.join(SPOOL)).is_ok_and(|s| s.is_empty())).await);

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
    assert!(seen(&calls, "/mutate").is_empty());

    let b = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(b.pending(), 1);
    drop(b);

    let live = start(cfg(&url, &dir, Duration::from_millis(100))).await;
    assert!(until(|| seen(&calls, "/mutate").len() == 1).await);
    assert_eq!(
        turns(&calls)[0]["content"],
        "Release notes go in CHANGELOG.md."
    );
    halt(live).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn import_chunks_a_file_and_writes_it_without_turns() {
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
    assert!(turns(&calls).is_empty());
    let m = &seen(&calls, "/v1/graphs/ops/mutate")[0];
    assert_eq!(m["operations"][0]["document_ref"], path);
    assert_eq!(
        m["operations"][0]["content"],
        "Payments API is tier 1.\n\nEscalation opens a P1 incident."
    );
    let _ = std::fs::remove_dir_all(&dir);
}
