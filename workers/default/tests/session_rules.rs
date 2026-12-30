#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{ParseOutcome, WorkerConfig, parse_args};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Nodes,
    Missing,
    Garbage,
    Slow,
}

#[derive(Clone)]
struct Engine {
    nodes: Arc<BTreeMap<String, Vec<Value>>>,
    recalled: Arc<Vec<Value>>,
    answer: Answer,
    queries: Arc<Mutex<Vec<(String, Value)>>>,
}

struct Rig {
    url: String,
    http: reqwest::Client,
    queries: Arc<Mutex<Vec<(String, Value)>>>,
    dir: PathBuf,
    stop: oneshot::Sender<()>,
}

fn holds(props: &Value, path: &str, want: &Value) -> bool {
    let found = &props[path];
    match want.as_object() {
        Some(ops) => ops.iter().all(|(op, val)| match op.as_str() {
            "$ne" => found != val,
            "$exists" => found.is_null() != (*val == json!(true)),
            other => panic!("operator {other}"),
        }),
        None => found == want,
    }
}

async fn query(
    State(engine): State<Engine>,
    Path(graph): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    engine
        .queries
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((graph.clone(), body.clone()));
    match engine.answer {
        Answer::Missing => return StatusCode::NOT_FOUND.into_response(),
        Answer::Garbage => return Json(json!({"rows": 3})).into_response(),
        Answer::Slow => tokio::time::sleep(Duration::from_secs(30)).await,
        Answer::Nodes => {}
    }
    let filter = body["where"].as_object().cloned().unwrap_or_default();
    let nodes: Vec<Value> = engine
        .nodes
        .get(&graph)
        .into_iter()
        .flatten()
        .filter(|n| n["type"] == body["type"])
        .filter(|n| filter.iter().all(|(k, v)| holds(&n["properties"], k, v)))
        .take(usize::try_from(body["limit"].as_u64().unwrap_or(100)).unwrap_or(100))
        .cloned()
        .collect();
    Json(json!({"graph": graph, "revision": 1, "nodes": nodes, "has_more": false})).into_response()
}

async fn recall(State(engine): State<Engine>) -> Json<Value> {
    Json(json!({
        "context": "",
        "truncated": false,
        "includedMemories": [],
        "omitted": [],
        "settings": {},
        "memories": *engine.recalled
    }))
}

async fn start(
    nodes: &[(&str, Vec<Value>)],
    recalled: Vec<Value>,
    answer: Answer,
    tune: impl FnOnce(&mut WorkerConfig),
) -> Rig {
    let queries = Arc::new(Mutex::new(Vec::new()));
    let engine = Engine {
        nodes: Arc::new(
            nodes
                .iter()
                .map(|(g, n)| ((*g).to_owned(), n.clone()))
                .collect(),
        ),
        recalled: Arc::new(recalled),
        answer,
        queries: Arc::clone(&queries),
    };
    let router = Router::new()
        .route("/v1/graphs/{graph}/query", post(query))
        .route("/v1/graphs/{graph}/recalls", post(recall))
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(|| async { Json(json!({"playbooks": []})) }),
        )
        .with_state(engine);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let engine_addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let dir = std::env::temp_dir().join(format!("sa-session-rules-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let file = dir.join("worker.toml");
    std::fs::write(
        &file,
        format!(
            "server_url = \"http://{engine_addr}\"\nprovider = \"passthrough\"\nstate_dir = {:?}\n",
            dir.join("state").display().to_string()
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let args = ["--config".to_owned(), file.display().to_string()];
    let Ok(ParseOutcome::Run(mut cfg)) = parse_args(&args, &BTreeMap::new()) else {
        panic!("expected Run");
    };
    tune(&mut cfg);
    let front = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let addr = front.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(superaligned_worker::serve(*cfg, front, async {
        let _ = stopped.await;
    }));
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    Rig {
        url: format!("http://{addr}/aclp/hooks/claude-code"),
        http,
        queries,
        dir,
        stop,
    }
}

impl Rig {
    async fn hook(&self, event: &str, body: Value) -> String {
        let resp = self
            .http
            .post(format!("{}?event={event}", self.url))
            .json(&body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(resp.status().is_success(), "{event}: {}", resp.status());
        let text = resp.text().await.unwrap_or_else(|e| panic!("{e}"));
        let reply: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        reply["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    async fn open(&self, session: &str) -> String {
        self.hook(
            "SessionStart",
            json!({"session_id": session, "cwd": "/work/atlas", "source": "startup"}),
        )
        .await
    }

    async fn ask(&self, session: &str, prompt: &str) -> String {
        self.hook(
            "UserPromptSubmit",
            json!({"session_id": session, "cwd": "/work/atlas", "prompt": prompt}),
        )
        .await
    }

    fn asked(&self) -> Vec<(String, Value)> {
        self.queries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn end(self) {
        let _ = self.stop.send(());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rule(id: &str, kind: &str, content: &str, score: f64, day: u32, more: Value) -> Value {
    let mut props = json!({
        "status": "active",
        "origin": "explicit",
        "importance": {"score": score},
        "observedAt": format!("2026-11-{day:02}T10:00:00.000Z"),
    });
    for (key, val) in more.as_object().into_iter().flatten() {
        props[key] = val.clone();
    }
    json!({"id": id, "type": kind, "content": content, "properties": props})
}

fn positions(text: &str, wanted: &[&str]) -> Vec<usize> {
    wanted
        .iter()
        .map(|w| text.find(w).unwrap_or_else(|| panic!("{w} not in {text}")))
        .collect()
}

#[tokio::test]
async fn a_session_starts_with_its_own_rules_first_and_a_prompt_does_not_repeat_them() {
    let pnpm = "We use pnpm here, not npm.";
    let nodes = vec![
        rule("g-old", "preference", "Global older", 0.5, 1, json!({})),
        rule("g-new", "correction", "Global newer", 0.5, 2, json!({})),
        rule("g-top", "principle", "Global top", 0.9, 1, json!({})),
        rule(
            "w-pnpm",
            "preference",
            pnpm,
            0.4,
            1,
            json!({"workspace": "atlas"}),
        ),
        rule(
            "p-atlas",
            "preference",
            "Atlas by project",
            0.3,
            1,
            json!({"entityRef": "project:atlas"}),
        ),
    ];
    let recalled = vec![
        json!({"id": "w-pnpm", "content": pnpm, "category": "preference",
            "relations": [{"edge": "about", "target": "tool:pnpm", "targetLabel": "pnpm"}]}),
        json!({"id": "f-1", "content": "Lodash was removed in May.", "category": "fact"}),
    ];
    let rig = start(&[("default", nodes)], recalled, Answer::Nodes, |_| {}).await;
    let opened = rig.open("s-1").await;
    let at = positions(
        &opened,
        &[
            pnpm,
            "Atlas by project",
            "Global top",
            "Global newer",
            "Global older",
        ],
    );
    assert!(at.is_sorted(), "{opened}");

    let prompted = rig.ask("s-1", "install lodash").await;
    assert!(prompted.contains("Lodash was removed"), "{prompted}");
    assert!(!prompted.contains(pnpm), "{prompted}");
    let unopened = rig.ask("s-2", "install lodash").await;
    assert!(unopened.contains(pnpm), "{unopened}");

    let again = rig.open("s-1").await;
    assert!(!again.contains(pnpm), "{again}");
    rig.hook(
        "PreCompact",
        json!({"session_id": "s-1", "cwd": "/work/atlas", "trigger": "auto"}),
    )
    .await;
    let compacted = rig.open("s-1").await;
    assert!(compacted.contains(pnpm), "{compacted}");
    rig.end();
}

#[tokio::test]
async fn rules_that_are_not_for_this_session_stay_out() {
    let out = [
        ("other-ws", json!({"workspace": "billing"})),
        ("near-ws", json!({"workspace": "atlas-web"})),
        ("other-project", json!({"entityRef": "project:billing"})),
        ("maybe-project", json!({"entityRef": "billing"})),
        ("person", json!({"entityRef": "person:alice"})),
        ("role", json!({"tags": ["role:reviewer"]})),
        ("space", json!({"tags": ["space:team-a"]})),
        ("inferred", json!({"origin": "inferred"})),
        ("candidate", json!({"status": "candidate"})),
        ("superseded", json!({"status": "superseded"})),
        ("dormant", json!({"status": "dormant"})),
        ("archived", json!({"archived": true})),
        ("task", json!({"scope": "task"})),
    ];
    let mut nodes: Vec<Value> = out
        .iter()
        .map(|(id, more)| rule(id, "principle", &format!("text {id}"), 0.9, 1, more.clone()))
        .collect();
    nodes.push(rule("fact", "fact", "text fact", 0.9, 1, json!({})));
    nodes.push(rule("kept", "principle", "text kept", 0.1, 1, json!({})));
    let rig = start(&[("default", nodes)], Vec::new(), Answer::Nodes, |c| {
        c.session_instructions = false;
    })
    .await;
    let opened = rig.open("s-1").await;
    assert!(opened.contains("text kept"), "{opened}");
    assert_eq!(opened.matches("text ").count(), 1, "{opened}");

    let group = rig.open("agent:main:whatsapp:group:7@g.us").await;
    assert!(!group.contains("text kept"), "{group}");
    rig.end();
}

#[tokio::test]
async fn the_block_holds_ten_rules_and_four_hundred_tokens_at_most() {
    let short: Vec<Value> = (0..30)
        .map(|i| {
            rule(
                &format!("r{i}"),
                "principle",
                &format!("rule {i}"),
                0.5,
                1,
                json!({}),
            )
        })
        .collect();
    let rig = start(&[("default", short)], Vec::new(), Answer::Nodes, |c| {
        c.session_instructions = false;
    })
    .await;
    let opened = rig.open("s-1").await;
    assert_eq!(opened.matches("\n- ").count(), 10, "{opened}");
    rig.end();

    let long: Vec<Value> = (0..30)
        .map(|i| {
            let body = format!("{i} {}", "word ".repeat(if i == 0 { 500 } else { 60 }));
            rule(&format!("r{i}"), "principle", &body, 0.5, 1, json!({}))
        })
        .collect();
    let rig = start(&[("default", long)], Vec::new(), Answer::Nodes, |c| {
        c.session_instructions = false;
    })
    .await;
    let opened = rig.open("s-1").await;
    assert!(opened.matches("\n- ").count() >= 3, "{opened}");
    assert!(opened.chars().count() <= 1600, "{}", opened.len());
    rig.end();
}

#[tokio::test]
async fn a_routed_session_also_gets_the_rules_of_the_default_graph() {
    let rig = start(
        &[
            (
                "work",
                vec![rule("a", "principle", "From work", 0.2, 1, json!({}))],
            ),
            (
                "default",
                vec![rule("b", "preference", "From default", 0.9, 1, json!({}))],
            ),
        ],
        Vec::new(),
        Answer::Nodes,
        |c| {
            c.workspace_graphs
                .insert("/work/atlas".to_owned(), "work".to_owned());
        },
    )
    .await;
    let opened = rig.open("s-1").await;
    positions(&opened, &["From work", "From default"]);
    rig.end();
}

#[tokio::test]
async fn no_rules_or_no_usable_answer_leaves_the_session_start_as_it_was() {
    let nodes = || vec![rule("a", "principle", "A saved rule", 0.9, 1, json!({}))];
    let off = start(&[("default", nodes())], Vec::new(), Answer::Nodes, |c| {
        c.session_rules = false;
    })
    .await;
    let plain = off.open("s-1").await;
    assert!(!plain.is_empty());
    assert!(!plain.contains("A saved rule"), "{plain}");
    assert!(off.asked().is_empty(), "{:?}", off.asked());
    off.end();

    for (graph, answer) in [
        ("elsewhere", Answer::Nodes),
        ("default", Answer::Missing),
        ("default", Answer::Garbage),
        ("default", Answer::Slow),
    ] {
        let rig = start(&[(graph, nodes())], Vec::new(), answer, |_| {}).await;
        let started = std::time::Instant::now();
        assert_eq!(rig.open("s-1").await, plain);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(!rig.asked().is_empty());
        rig.end();
    }
}
