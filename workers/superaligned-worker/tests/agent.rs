#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::buffer::{Buffer, FAILED, SPOOL, Turn};
use superaligned_worker::check::{describe, probe};
use superaligned_worker::concurrency::effective_concurrency;
use superaligned_worker::config::{
    DEFAULT_GRAPH, DEFAULT_LISTEN_ADDRESS, HarnessKind, InferenceProvider, WorkerConfig,
};
use superaligned_worker::document::MAX_CHUNK_CHARS;
use superaligned_worker::mcp::TOOLS;
use superaligned_worker::{Worker, flush, import_with};
use tokio::net::TcpListener;

const KEY: &str = "sk-agent-secret";

#[derive(Clone, Default)]
struct Mock {
    answers: Arc<Mutex<VecDeque<(StatusCode, Value)>>>,
    chats: Arc<Mutex<Vec<Value>>>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    list_params: Arc<Mutex<Vec<Value>>>,
    applies: Arc<Mutex<Vec<(String, Value)>>>,
    tools: Arc<Mutex<Vec<&'static str>>>,
    retry_after: Arc<Mutex<VecDeque<Option<&'static str>>>>,
    seen: Arc<Mutex<Vec<Instant>>>,
}

fn lock<T: Clone>(m: &Mutex<T>) -> T {
    m.lock()
        .map(|g| g.clone())
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn mcp(State(m): State<Mock>, Json(req): Json<Value>) -> Json<Value> {
    let id = req["id"].clone();
    match req["method"].as_str() {
        Some("tools/list") => {
            if let Ok(mut lp) = m.list_params.lock() {
                lp.push(req["params"].clone());
            }
            let tools: Vec<Value> = lock(&m.tools)
                .into_iter()
                .map(|n| json!({"name": n, "description": format!("{n} tool"), "inputSchema": {"type": "object"}}))
                .collect();
            Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}))
        }
        _ => {
            let name = req["params"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if let Ok(mut c) = m.calls.lock() {
                c.push((name.clone(), req["params"]["arguments"].clone()));
            }
            let text = json!({"tool": name, "hits": []}).to_string();
            Json(
                json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}], "isError": false}}),
            )
        }
    }
}

async fn chat(State(m): State<Mock>, Json(req): Json<Value>) -> Response {
    if let Ok(mut c) = m.chats.lock() {
        c.push(req);
    }
    if let Ok(mut t) = m.seen.lock() {
        t.push(Instant::now());
    }
    let next = m.answers.lock().ok().and_then(|mut a| a.pop_front());
    let (status, body) = next.unwrap_or_else(|| (StatusCode::OK, say("done")));
    let hint = m
        .retry_after
        .lock()
        .ok()
        .and_then(|mut a| a.pop_front())
        .flatten();
    let mut res = (status, Json(body)).into_response();
    if let Some(h) = hint {
        res.headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static(h));
    }
    res
}

async fn apply(State(m): State<Mock>, Path(g): Path<String>, Json(b): Json<Value>) -> Json<Value> {
    if let Ok(mut a) = m.applies.lock() {
        a.push((g, b));
    }
    Json(json!({"revision": 2, "idempotent_replay": false, "results": []}))
}

async fn spawn(m: &Mock, answers: Vec<(StatusCode, Value)>) -> String {
    if let Ok(mut a) = m.answers.lock() {
        a.extend(answers);
    }
    if let Ok(mut t) = m.tools.lock()
        && t.is_empty()
    {
        t.extend(TOOLS);
        t.push("forget");
    }
    let router = Router::new()
        .route("/mcp", post(mcp))
        .route("/v1/chat/completions", post(chat))
        .route("/v1/graphs/{graph}/apply", post(apply))
        .with_state(m.clone());
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    format!("http://{addr}")
}

fn say(text: &str) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": text}}]})
}

fn use_tool(id: &str, name: &str, args: &Value) -> Value {
    json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
        {"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}
    ]}}]})
}

fn cfg(url: &str, provider: InferenceProvider, dir: PathBuf) -> WorkerConfig {
    WorkerConfig {
        server_url: url.to_owned(),
        token: None,
        provider,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::new(),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::from([(
            DEFAULT_GRAPH.to_owned(),
            "Track deploy targets.".to_owned(),
        )]),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_tools: Vec::new(),
        state_dir: dir,
        idle_flush: Duration::from_millis(1),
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
    }
}

fn openai(url: &str) -> InferenceProvider {
    InferenceProvider::OpenAi {
        base_url: format!("{url}/v1"),
        model: "m1".to_owned(),
        api_key: Some(KEY.to_owned()),
    }
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "superaligned-worker-agent-it-{}",
        uuid::Uuid::new_v4().simple()
    ))
}

fn turn(id: &str, role: &str, content: &str) -> Turn {
    Turn {
        id: id.to_owned(),
        role: role.to_owned(),
        content: content.to_owned(),
        at: "2026-11-30T10:00:00Z".to_owned(),
        workspace: Some("atlas".to_owned()),
        workspace_path: None,
        agent_id: None,
        harness: None,
        is_group: false,
    }
}

#[tokio::test]
async fn the_model_works_the_graph_through_mcp_until_it_answers() {
    let m = Mock::default();
    let search = json!({"graph": "default", "query": "amber renderer"});
    let write = json!({"graph": "default", "session_key": "s1", "operations": [
        {"op": "write", "content": "The amber renderer deploys behind the copper gateway.", "category": "fact"}
    ]});
    let url = spawn(
        &m,
        vec![
            (StatusCode::OK, use_tool("c1", "search", &search)),
            (StatusCode::OK, use_tool("c2", "batch", &write)),
            (StatusCode::OK, say("Stored one fact.")),
        ],
    )
    .await;
    let dir = tmp();
    let buf = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    for t in [
        turn("t1", "user", "Where does the amber renderer deploy?"),
        turn("t2", "assistant", "Behind the copper gateway."),
    ] {
        buf.push("s1", t).unwrap_or_else(|e| panic!("{e}"));
    }
    let w = Worker::new(&cfg(&url, openai(&url), dir.clone())).unwrap_or_else(|e| panic!("{e}"));
    tokio::time::sleep(Duration::from_millis(5)).await;
    flush(&w, &buf, Duration::from_millis(1)).await;

    let calls = lock(&m.calls);
    assert_eq!(
        calls,
        [("search".to_owned(), search), ("batch".to_owned(), write)]
    );
    let chats = lock(&m.chats);
    assert_eq!(chats.len(), 3);
    let offered: Vec<&str> = chats[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert_eq!(offered, TOOLS);
    let user = chats[0]["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(user.contains("Graph: default"), "{user}");
    assert!(user.contains("Track deploy targets."), "{user}");
    assert!(user.contains("Session s1"), "{user}");
    assert!(
        user.contains("[2026-11-30T10:00:00Z user in atlas] Where does the amber renderer deploy?"),
        "{user}"
    );
    let last = &chats[2]["messages"];
    let tool_msgs: Vec<&Value> = last
        .as_array()
        .into_iter()
        .flatten()
        .filter(|x| x["role"] == "tool")
        .collect();
    assert_eq!(tool_msgs.len(), 2);
    assert_eq!(tool_msgs[1]["tool_call_id"], "c2");
    assert!(
        tool_msgs[1]["content"]
            .as_str()
            .is_some_and(|c| c.contains("batch"))
    );
    assert!(lock(&m.applies).is_empty());
    assert_eq!(buf.pending(), 0);
    assert_eq!(
        std::fs::read_to_string(dir.join(SPOOL)).unwrap_or_default(),
        ""
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_tool_outside_the_allowlist_is_refused_without_reaching_mcp() {
    let m = Mock::default();
    let url = spawn(
        &m,
        vec![(
            StatusCode::OK,
            use_tool("c1", "forget", &json!({"graph": "default", "id": "n1"})),
        )],
    )
    .await;
    let w = Worker::new(&cfg(&url, openai(&url), tmp())).unwrap_or_else(|e| panic!("{e}"));
    w.session("default", "s1", &[turn("t1", "user", "forget n1")])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(lock(&m.calls).is_empty());
    let chats = lock(&m.chats);
    let reply = &chats[1]["messages"][3];
    assert_eq!(reply["content"], "error: forget is not available");
}

#[tokio::test]
async fn a_failing_session_stays_spooled_then_parks_after_three_tries() {
    let m = Mock::default();
    let refused = (
        StatusCode::UNAUTHORIZED,
        json!({"error": {"message": format!("bad key {KEY}")}}),
    );
    let url = spawn(&m, vec![refused.clone(), refused.clone(), refused]).await;
    let dir = tmp();
    let buf = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    buf.push("s1", turn("t1", "user", "We deploy on Fridays."))
        .unwrap_or_else(|e| panic!("{e}"));
    let w = Worker::new(&cfg(&url, openai(&url), dir.clone())).unwrap_or_else(|e| panic!("{e}"));
    for i in 1..=3 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        flush(&w, &buf, Duration::from_millis(1)).await;
        let spooled = std::fs::read_to_string(dir.join(SPOOL)).unwrap_or_default();
        assert_eq!(spooled.contains("Fridays"), i < 3, "try {i}");
    }
    assert_eq!(buf.pending(), 0);
    let parked = std::fs::read_to_string(dir.join(FAILED)).unwrap_or_default();
    assert!(parked.contains("We deploy on Fridays."), "{parked}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn passthrough_writes_each_turn_as_a_memory_through_apply() {
    let m = Mock::default();
    let url = spawn(&m, Vec::new()).await;
    let w = Worker::new(&cfg(&url, InferenceProvider::Passthrough, tmp()))
        .unwrap_or_else(|e| panic!("{e}"));
    w.session(
        "default",
        "s1",
        &[
            turn("t1", "user", "We deploy on Fridays."),
            turn("t2", "assistant", "Noted."),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(lock(&m.chats).is_empty());
    assert!(lock(&m.calls).is_empty());
    let applies = lock(&m.applies);
    assert_eq!(applies.len(), 1);
    assert_eq!(applies[0].0, "default");
    let ops = &applies[0].1["operations"];
    assert_eq!(ops[0]["op"], "write");
    assert_eq!(ops[0]["content"], "We deploy on Fridays.");
    assert_eq!(ops[0]["session_key"], "s1");
    assert_eq!(ops[0]["workspace"], "atlas");
    assert_eq!(ops[0]["condition"], "if_absent_by_hash");
    assert_eq!(ops[1]["content"], "Noted.");
    assert_eq!(applies[0].1["idempotency_key"], "worker:default:s1:t1:t2");
}

#[tokio::test]
async fn flush_routes_sessions_to_the_graph_matching_their_latest_workspace() {
    let m = Mock::default();
    let url = spawn(&m, Vec::new()).await;
    let dir = tmp();
    let mut config = cfg(&url, InferenceProvider::Passthrough, dir.clone());
    config.default_graph = "personal".to_owned();
    config.workspace_graphs = BTreeMap::from([
        ("/Users/alice/work".to_owned(), "work".to_owned()),
        ("acme".to_owned(), "acme".to_owned()),
    ]);
    let buf = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    buf.push(
        "s-work",
        Turn {
            id: "t1".to_owned(),
            role: "user".to_owned(),
            content: "Deploy billing".to_owned(),
            at: "2026-11-30T10:00:00Z".to_owned(),
            workspace: Some("billing".to_owned()),
            workspace_path: Some("/Users/alice/work/billing".to_owned()),
            agent_id: None,
            harness: None,
            is_group: false,
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    buf.push(
        "s-acme",
        Turn {
            id: "t2".to_owned(),
            role: "user".to_owned(),
            content: "Ship acme".to_owned(),
            at: "2026-11-30T10:00:01Z".to_owned(),
            workspace: Some("acme".to_owned()),
            workspace_path: None,
            agent_id: None,
            harness: None,
            is_group: false,
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let w = Worker::new(&config).unwrap_or_else(|e| panic!("{e}"));
    tokio::time::sleep(Duration::from_millis(5)).await;
    flush(&w, &buf, Duration::from_millis(1)).await;

    let applies = lock(&m.applies);
    let graphs: Vec<&str> = applies.iter().map(|(g, _)| g.as_str()).collect();
    assert_eq!(graphs, vec!["acme", "work"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn check_verifies_an_agent_that_reads_the_ontology() {
    let m = Mock::default();
    let url = spawn(
        &m,
        vec![(
            StatusCode::OK,
            use_tool("c1", "ontology_get", &json!({"graph": "default"})),
        )],
    )
    .await;
    let res = probe(&cfg(&url, openai(&url), tmp())).await;
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(lock(&m.calls)[0].0, "ontology_get");
    assert_eq!(
        lock(&m.list_params),
        vec![json!({"graph": "default"}), json!({"graph": "default"})]
    );
    assert!(lock(&m.applies).is_empty());
}

#[tokio::test]
async fn tools_list_passes_the_target_graph_for_named_graphs() {
    let m = Mock::default();
    let url = spawn(&m, vec![(StatusCode::OK, say("ok"))]).await;
    let w = Worker::new(&cfg(&url, openai(&url), tmp())).unwrap_or_else(|e| panic!("{e}"));
    w.session("ops", "s1", &[turn("t1", "user", "Check ops deploy.")])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let listed = w
        .agent
        .mcp
        .tools_for("ops")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(listed.len(), TOOLS.len());
    assert_eq!(
        lock(&m.list_params),
        vec![json!({"graph": "ops"}), json!({"graph": "ops"})]
    );
}

#[tokio::test]
async fn check_fails_an_agent_that_never_calls_a_tool() {
    let m = Mock::default();
    let url = spawn(&m, vec![(StatusCode::OK, say("I cannot use tools."))]).await;
    let e = probe(&cfg(&url, openai(&url), tmp()))
        .await
        .err()
        .unwrap_or_default();
    assert!(e.contains("without calling ontology_get"), "{e}");
}

#[tokio::test]
async fn check_fails_a_refusal_without_printing_the_key() {
    let m = Mock::default();
    let body = json!({"error": {"message": format!("Incorrect API key provided: {KEY}")}});
    let url = spawn(&m, vec![(StatusCode::UNAUTHORIZED, body)]).await;
    let e = probe(&cfg(&url, openai(&url), tmp()))
        .await
        .err()
        .unwrap_or_default();
    assert!(e.contains("401"), "{e}");
    assert!(!e.contains(KEY), "{e}");
}

#[tokio::test]
async fn check_needs_every_graph_tool_even_for_passthrough() {
    let m = Mock::default();
    let url = spawn(&m, Vec::new()).await;
    let ok = probe(&cfg(&url, InferenceProvider::Passthrough, tmp())).await;
    assert!(ok.is_ok(), "{ok:?}");
    if let Ok(mut t) = m.tools.lock() {
        t.retain(|n| *n != "batch");
    }
    let e = probe(&cfg(&url, InferenceProvider::Passthrough, tmp()))
        .await
        .err()
        .unwrap_or_default();
    assert!(e.contains("lists 5 of the 6 graph tools"), "{e}");
}

#[test]
fn each_provider_is_described_without_its_key() {
    assert_eq!(
        describe(&InferenceProvider::Passthrough),
        "passthrough (no model; turns are stored as written)"
    );
    assert_eq!(
        describe(&openai("http://127.0.0.1:8080")),
        "openai-compatible at http://127.0.0.1:8080/v1, model m1"
    );
    let harness = |model: Option<&str>| InferenceProvider::Harness {
        kind: HarnessKind::OpenCode,
        model: model.map(str::to_owned),
        bin: None,
    };
    assert_eq!(describe(&harness(None)), "opencode CLI");
    assert_eq!(describe(&harness(Some("m2"))), "opencode CLI, model m2");
}

#[derive(Clone, Default)]
struct ConcurrentMock {
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    applies: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<String>>>,
    delay: Duration,
}

fn enter_flight(m: &ConcurrentMock) {
    let now = m.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
    m.peak.fetch_max(now, Ordering::SeqCst);
}

fn leave_flight(m: &ConcurrentMock) {
    m.in_flight.fetch_sub(1, Ordering::SeqCst);
}

async fn concurrent_mcp(Json(req): Json<Value>) -> Json<Value> {
    let id = req["id"].clone();
    match req["method"].as_str() {
        Some("tools/list") => {
            let tools: Vec<Value> = TOOLS
                .iter()
                .map(|n| json!({"name": n, "description": format!("{n} tool"), "inputSchema": {"type": "object"}}))
                .collect();
            Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}))
        }
        _ => {
            let text = json!({"ok": true}).to_string();
            Json(
                json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": text}], "isError": false}}),
            )
        }
    }
}

async fn concurrent_apply(
    State(m): State<ConcurrentMock>,
    Path(_g): Path<String>,
    Json(b): Json<Value>,
) -> Json<Value> {
    enter_flight(&m);
    tokio::time::sleep(m.delay).await;
    if let Some(sk) = b["session_key"].as_str()
        && let Ok(mut list) = m.applies.lock()
    {
        list.push(sk.to_owned());
    }
    leave_flight(&m);
    Json(json!({"revision": 2, "idempotent_replay": false, "results": []}))
}

async fn concurrent_chat(
    State(m): State<ConcurrentMock>,
    Json(req): Json<Value>,
) -> (StatusCode, Json<Value>) {
    enter_flight(&m);
    let prompt = req["messages"][1]["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let tag = if prompt.contains("large.md, part 1 of 2.") {
        Some("large:part1")
    } else if prompt.contains("large.md, part 2 of 2.") {
        Some("large:part2")
    } else {
        None
    };
    if let Some(t) = tag
        && let Ok(mut ev) = m.events.lock()
    {
        ev.push(format!("start:{t}"));
    }
    tokio::time::sleep(m.delay).await;
    if let Some(t) = tag
        && let Ok(mut ev) = m.events.lock()
    {
        ev.push(format!("end:{t}"));
    }
    leave_flight(&m);
    (StatusCode::OK, Json(say("done")))
}

async fn spawn_concurrent_mock(delay: Duration) -> (String, ConcurrentMock) {
    let m = ConcurrentMock {
        delay,
        ..ConcurrentMock::default()
    };
    let router = Router::new()
        .route("/mcp", post(concurrent_mcp))
        .route("/v1/chat/completions", post(concurrent_chat))
        .route("/v1/graphs/{graph}/apply", post(concurrent_apply))
        .with_state(m.clone());
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    (format!("http://{addr}"), m)
}

#[tokio::test]
async fn flush_runs_multiple_due_sessions_with_bounded_concurrency() {
    let (url, mock) = spawn_concurrent_mock(Duration::from_millis(100)).await;
    let dir = tmp();
    let buf = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    let session_count = 6usize;
    for i in 0..session_count {
        buf.push(
            &format!("s{i}"),
            turn(&format!("t{i}"), "user", &format!("fact {i}")),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    }
    let mut config = cfg(&url, InferenceProvider::Passthrough, dir.clone());
    config.max_concurrency = Some(4);
    let expected_cap = effective_concurrency(session_count, 4);
    assert_eq!(expected_cap, 3);

    let w = Worker::new(&config).unwrap_or_else(|e| panic!("{e}"));
    tokio::time::sleep(Duration::from_millis(5)).await;
    flush(&w, &buf, Duration::from_millis(1)).await;

    let peak = mock.peak.load(Ordering::SeqCst);
    assert!(
        peak > 1 && peak <= expected_cap,
        "expected peak in 2..={expected_cap}, got {peak}"
    );
    assert_eq!(buf.pending(), 0);
    let applies = lock(&mock.applies);
    assert_eq!(applies.len(), session_count);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn import_with_runs_files_concurrently_preserving_output_and_chunk_order() {
    let (url, mock) = spawn_concurrent_mock(Duration::from_millis(100)).await;
    let dir = tmp();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));

    let large_p1 = "x".repeat(9_000);
    let large_p2 = "y".repeat(9_000);
    let large_body = format!("{large_p1}\n\n{large_p2}");
    assert!(large_body.len() > MAX_CHUNK_CHARS);

    let medium_body = format!("{}\n\n{}", "m".repeat(5_000), "n".repeat(5_000));
    assert!(medium_body.len() > 4_000 && medium_body.len() < MAX_CHUNK_CHARS);

    let specs = [
        ("f0.md", "short fact zero".to_owned(), 1usize),
        ("large.md", large_body, 2usize),
        ("medium.md", medium_body, 1usize),
        ("f3.md", "short fact three".to_owned(), 1usize),
        ("f4.md", "short fact four".to_owned(), 1usize),
        ("f5.md", "short fact five".to_owned(), 1usize),
    ];
    let mut paths = Vec::with_capacity(specs.len());
    let mut expected_out = Vec::with_capacity(specs.len());
    for (name, body, expected_chunks) in &specs {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap_or_else(|e| panic!("write {name}: {e}"));
        let p_str = p.display().to_string();
        expected_out.push(format!(
            "{p_str}: {expected_chunks} chunk(s) written to ops"
        ));
        paths.push(p_str);
    }

    let mut config = cfg(&url, openai(&url), dir.clone());
    config.max_concurrency = Some(4);
    let expected_cap = effective_concurrency(paths.len(), 4);
    assert_eq!(expected_cap, 3);

    let out = import_with(&config, "ops", &paths, None, None)
        .await
        .unwrap_or_else(|e| panic!("import_with failed: {e}"));
    assert_eq!(out, expected_out);

    let peak = mock.peak.load(Ordering::SeqCst);
    assert!(
        peak > 1 && peak <= expected_cap,
        "expected peak in 2..={expected_cap}, got {peak}"
    );

    let events = lock(&mock.events);
    assert_eq!(
        events,
        vec![
            "start:large:part1",
            "end:large:part1",
            "start:large:part2",
            "end:large:part2",
        ]
    );

    let missing = dir.join("does_not_exist.md").display().to_string();
    let bad_paths = vec![paths[0].clone(), missing.clone(), paths[3].clone()];
    let err = import_with(&config, "ops", &bad_paths, None, None)
        .await
        .err()
        .unwrap_or_else(|| panic!("expected missing file error"));
    assert!(err.contains(&missing), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_import_that_writes_then_hits_the_round_cap_keeps_its_writes() {
    use superaligned_worker::agent::MAX_ROUNDS;

    let m = Mock::default();
    let answers: Vec<(StatusCode, Value)> = (0..MAX_ROUNDS)
        .map(|i| {
            (
                StatusCode::OK,
                use_tool(
                    &format!("c{i}"),
                    "batch",
                    &json!({"graph": "default", "operations": [{"op": "write", "content": format!("fact {i}"), "category": "fact"}]}),
                ),
            )
        })
        .collect();
    let url = spawn(&m, answers).await;
    let dir = tmp();
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let p = dir.join("long.md");
    std::fs::write(&p, "A long session with many durable facts.")
        .unwrap_or_else(|e| panic!("write: {e}"));
    let path = p.display().to_string();
    let out = import_with(
        &cfg(&url, openai(&url), dir.clone()),
        "default",
        std::slice::from_ref(&path),
        Some("s-long"),
        None,
    )
    .await
    .unwrap_or_else(|e| panic!("import failed: {e}"));
    assert_eq!(out, [format!("{path}: 1 chunk(s) written to default")]);
    let calls = lock(&m.calls);
    assert_eq!(calls.len(), MAX_ROUNDS);
    assert!(calls.iter().all(|(n, _)| n == "batch"));
    assert_eq!(lock(&m.chats).len(), MAX_ROUNDS);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_reader_is_told_to_write_near_the_cap_and_then_succeeds() {
    use superaligned_worker::agent::{MAX_ROUNDS, WRITE_NOW, chat_with_prompt};

    let chats: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = Arc::clone(&chats);
    let router = Router::new()
        .route(
            "/mcp",
            post(|Json(req): Json<Value>| async move {
                let id = req["id"].clone();
                if req["method"].as_str() == Some("tools/list") {
                    let tools: Vec<Value> = TOOLS
                        .iter()
                        .map(|n| json!({"name": n, "description": n, "inputSchema": {"type": "object"}}))
                        .collect();
                    return Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}));
                }
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"content": [{"type": "text", "text": "{}"}], "isError": false}
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |Json(req): Json<Value>| async move {
                if let Ok(mut c) = seen.lock() {
                    c.push(req.clone());
                }
                let msgs = req["messages"].as_array().cloned().unwrap_or_default();
                let last = msgs.last().cloned().unwrap_or_default();
                if last["content"] == WRITE_NOW {
                    return Json(use_tool(
                        "w1",
                        "batch",
                        &json!({"graph": "default", "operations": [{"op": "write", "content": "fact", "category": "fact"}]}),
                    ));
                }
                if last["tool_call_id"] == "w1" {
                    return Json(say("done"));
                }
                Json(use_tool(
                    &format!("r{}", msgs.len()),
                    "search",
                    &json!({"graph": "default", "query": "more"}),
                ))
            }),
        );
    let l = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let addr = l.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(l, router).await;
    });
    let url = format!("http://{addr}");
    let w = Worker::new(&cfg(&url, openai(&url), tmp())).unwrap_or_else(|e| panic!("{e}"));
    let log = chat_with_prompt(
        &reqwest::Client::new(),
        &format!("{url}/v1"),
        "m1",
        Some(KEY),
        &w.agent.mcp,
        "default",
        "sys",
        "task",
    )
    .await
    .unwrap_or_else(|e| panic!("expected the nudge to end in a write: {e}"));
    assert_eq!(
        log.lines().filter(|l| *l == "search").count(),
        MAX_ROUNDS - 2
    );
    assert!(log.ends_with("batch\n"), "{log}");
    let chats = lock(&chats);
    assert_eq!(chats.len(), MAX_ROUNDS);
    let names = |c: &Value| -> Vec<String> {
        c["tools"]
            .as_array()
            .map(|t| {
                t.iter()
                    .filter_map(|x| x.pointer("/function/name").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    assert_eq!(names(&chats[MAX_ROUNDS - 2]).len(), TOOLS.len());
    assert_eq!(names(&chats[MAX_ROUNDS - 1]), ["batch"]);
}

#[tokio::test]
async fn extraction_preserves_spool_on_max_rounds_and_fatal_mcp_and_handles_arg_shapes() {
    use superaligned_worker::agent::{MAX_ROUNDS, WRITE_NOW, chat_with_prompt};

    let m = Mock::default();
    let answers: Vec<(StatusCode, Value)> = (0..=MAX_ROUNDS)
        .map(|i| {
            (
                StatusCode::OK,
                use_tool(
                    &format!("c{i}"),
                    "search",
                    &json!({"graph": "default", "query": "loop"}),
                ),
            )
        })
        .collect();
    let url = spawn(&m, answers).await;
    let dir = tmp();
    let buf = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    buf.push("s-loop", turn("t1", "user", "Important durable fact."))
        .unwrap_or_else(|e| panic!("{e}"));
    let w = Worker::new(&cfg(&url, openai(&url), dir.clone())).unwrap_or_else(|e| panic!("{e}"));
    tokio::time::sleep(Duration::from_millis(5)).await;
    flush(&w, &buf, Duration::from_millis(1)).await;
    assert_eq!(buf.pending(), 1);
    let spooled = std::fs::read_to_string(dir.join(SPOOL)).unwrap_or_default();
    assert!(spooled.contains("Important durable fact."), "{spooled}");
    let loop_chats = lock(&m.chats);
    assert_eq!(loop_chats.len(), MAX_ROUNDS);
    assert!(
        loop_chats[MAX_ROUNDS - 2]["messages"]
            .as_array()
            .is_some_and(|ms| ms.iter().any(|x| x["content"] == WRITE_NOW))
    );
    assert_eq!(
        loop_chats[MAX_ROUNDS - 1]["tools"].as_array().map(Vec::len),
        Some(1)
    );
    let _ = std::fs::remove_dir_all(&dir);

    let bad_probe_mock = Mock::default();
    let bad_probe_url = spawn(
        &bad_probe_mock,
        vec![
            (
                StatusCode::OK,
                json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "ontology_get", "arguments": "{"}}
                ]}}]}),
            ),
            (StatusCode::OK, say("done")),
        ],
    )
    .await;
    let probe_err = probe(&cfg(&bad_probe_url, openai(&bad_probe_url), tmp()))
        .await
        .err()
        .unwrap_or_else(|| panic!("expected invalid ontology_get probe failure"));
    assert!(
        probe_err.contains("without calling ontology_get"),
        "{probe_err}"
    );
    assert!(lock(&bad_probe_mock.calls).is_empty());

    let arg_mock = Mock::default();
    let arg_url = spawn(
        &arg_mock,
        vec![
            (
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": {"message": format!("rate limit with {KEY}")}}),
            ),
            (
                StatusCode::OK,
                json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "ontology_get", "arguments": ""}},
                    {"id": "c2", "type": "function", "function": {"name": "ontology_get"}},
                    {"id": "c3", "type": "function", "function": {"name": "search", "arguments": {"graph": "default", "query": "ok"}}},
                    {"id": "c4", "type": "function", "function": {"name": "get", "arguments": "not-json"}}
                ]}}]}),
            ),
            (StatusCode::OK, say("done")),
        ],
    )
    .await;
    let w_args =
        Worker::new(&cfg(&arg_url, openai(&arg_url), tmp())).unwrap_or_else(|e| panic!("{e}"));
    let http = reqwest::Client::new();
    let log = chat_with_prompt(
        &http,
        &format!("{arg_url}/v1"),
        "m1",
        Some(KEY),
        &w_args.agent.mcp,
        "default",
        "sys",
        "task",
    )
    .await
    .unwrap_or_else(|e| panic!("expected retry + object/empty args success: {e}"));
    assert_eq!(log, "ontology_get\nontology_get\nsearch\n");
    assert!(!log.lines().any(|line| line == "get"), "{log}");
    assert_eq!(
        lock(&arg_mock.calls),
        vec![
            ("ontology_get".to_owned(), json!({})),
            ("ontology_get".to_owned(), json!({})),
            (
                "search".to_owned(),
                json!({"graph": "default", "query": "ok"})
            ),
        ]
    );

    let fatal_router = Router::new()
        .route(
            "/mcp",
            post(|Json(req): Json<Value>| async move {
                let id = req["id"].clone();
                if req["method"].as_str() == Some("tools/list") {
                    let tools: Vec<Value> = TOOLS
                        .iter()
                        .map(|n| json!({"name": n, "description": n, "inputSchema": {"type": "object"}}))
                        .collect();
                    return Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}));
                }
                if req.pointer("/params/name").and_then(Value::as_str) == Some("batch") {
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32000, "message": "write scope denied", "data": {"code": "forbidden"}}
                    }));
                }
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"content": [{"type": "text", "text": "{}"}], "isError": false}
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                Json(use_tool(
                    "c1",
                    "batch",
                    &json!({"graph": "default", "operations": []}),
                ))
            }),
        );
    let fl = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let faddr = fl.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(fl, fatal_router).await;
    });
    let fdir = tmp();
    let fbuf = Buffer::open(&fdir).unwrap_or_else(|e| panic!("{e}"));
    fbuf.push("s-fatal", turn("t1", "user", "Never drop this turn."))
        .unwrap_or_else(|e| panic!("{e}"));
    let furl = format!("http://{faddr}");
    let fw =
        Worker::new(&cfg(&furl, openai(&furl), fdir.clone())).unwrap_or_else(|e| panic!("{e}"));
    tokio::time::sleep(Duration::from_millis(5)).await;
    flush(&fw, &fbuf, Duration::from_millis(1)).await;
    assert_eq!(fbuf.pending(), 1);
    let fspool = std::fs::read_to_string(fdir.join(SPOOL)).unwrap_or_default();
    assert!(fspool.contains("Never drop this turn."), "{fspool}");
    let _ = std::fs::remove_dir_all(&fdir);
}

#[tokio::test]
async fn a_rate_limited_turn_waits_out_the_hint_and_is_not_failed() {
    let m = Mock::default();
    let limited = |msg: &str| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": {"message": msg, "type": "rate_limit_error", "code": "429"}}),
        )
    };
    if let Ok(mut r) = m.retry_after.lock() {
        r.extend([Some("1"), None, Some("0"), Some("0")]);
    }
    let url = spawn(
        &m,
        vec![
            limited("rate limited"),
            limited("Every account is out of quota; the earliest account is back in 1s"),
            limited("rate limited"),
            limited("rate limited"),
            (StatusCode::OK, say("done")),
        ],
    )
    .await;
    let dir = tmp();
    let buf = Buffer::open(&dir).unwrap_or_else(|e| panic!("{e}"));
    buf.push(
        "s-429",
        turn("t1", "user", "Keep this through the rate limit."),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let w = Worker::new(&cfg(&url, openai(&url), dir.clone())).unwrap_or_else(|e| panic!("{e}"));
    tokio::time::sleep(Duration::from_millis(5)).await;
    let t0 = Instant::now();
    flush(&w, &buf, Duration::from_millis(1)).await;
    let took = t0.elapsed();

    assert_eq!(buf.pending(), 0);
    assert_eq!(buf.stats().failed_turns, 0);
    assert!(!dir.join(FAILED).exists());
    let seen = lock(&m.seen);
    assert_eq!(seen.len(), 5);
    assert!(seen[1] - seen[0] >= Duration::from_secs(1), "{seen:?}");
    assert!(seen[2] - seen[1] >= Duration::from_secs(1), "{seen:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_rate_limit_pauses_every_call_to_the_provider() {
    use superaligned_worker::agent::chat_with_prompt;

    let m = Mock::default();
    if let Ok(mut r) = m.retry_after.lock() {
        r.push_back(Some("1"));
    }
    let url = spawn(
        &m,
        vec![(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": {"message": "rate limited"}}),
        )],
    )
    .await;
    let w = Worker::new(&cfg(&url, openai(&url), tmp())).unwrap_or_else(|e| panic!("{e}"));
    let base = format!("{url}/v1");
    let call = || {
        let (mcp, base) = (w.agent.mcp.clone(), base.clone());
        async move {
            chat_with_prompt(
                &reqwest::Client::new(),
                &base,
                "m1",
                Some(KEY),
                &mcp,
                "default",
                "sys",
                "task",
            )
            .await
        }
    };
    let a = tokio::spawn(call());
    while lock(&m.seen).is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let b = tokio::spawn(call());
    for h in [a, b] {
        h.await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|e| panic!("{e}"));
    }

    let seen = lock(&m.seen);
    assert_eq!(seen.len(), 3);
    for t in &seen[1..] {
        assert!(*t - seen[0] >= Duration::from_secs(1), "{seen:?}");
    }
}
