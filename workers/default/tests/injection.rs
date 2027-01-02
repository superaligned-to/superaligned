#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{
    CuratorConfig, DEFAULT_GRAPH, DEFAULT_INJECT_MAX_ITEMS, DEFAULT_INJECT_MAX_TOKENS,
    DEFAULT_LISTEN_ADDRESS, InferenceProvider, LearningConfig, WorkerConfig,
};
use superaligned_worker::hook::ContextItem;
use superaligned_worker::injection::{DropReason, Injection, ItemKind, in_holdout, pack_tracked};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sa-injection-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    dir
}

fn worker_cfg(eng_addr: std::net::SocketAddr, dir: &std::path::Path) -> WorkerConfig {
    WorkerConfig {
        server_url: format!("http://{eng_addr}"),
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
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        pretool_max_injections: superaligned_worker::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
        session_instructions: false,
        session_rules: false,
        playbook_index: false,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
    }
}

fn find<'a>(arr: &'a Value, key: &str, val: &str) -> Option<&'a Value> {
    arr.as_array()?.iter().find(|v| v[key] == val)
}

#[test]
fn pack_tracked_reports_budget_and_size_drops() {
    let items = vec![
        ContextItem::with_id("a".to_owned(), "short note".to_owned()),
        ContextItem::with_id("b".to_owned(), "word ".repeat(400)),
        ContextItem::with_id("c".to_owned(), "x".repeat(300)),
        ContextItem::with_id("d".to_owned(), "another".to_owned()),
    ];
    let (kept, dropped) = pack_tracked(items, 2, 120, 200);
    let kept_ids: Vec<&str> = kept.iter().filter_map(|c| c.id.as_deref()).collect();
    assert_eq!(kept_ids, vec!["a", "d"]);
    assert_eq!(
        dropped,
        vec![
            ("b".to_owned(), DropReason::Budget),
            ("c".to_owned(), DropReason::Size),
        ]
    );

    let items = vec![
        ContextItem::with_id("a".to_owned(), "one".to_owned()),
        ContextItem::with_id("b".to_owned(), "two".to_owned()),
    ];
    let (kept, dropped) = pack_tracked(items, 1, 600, 4096);
    assert_eq!(kept.len(), 1);
    assert_eq!(dropped, vec![("b".to_owned(), DropReason::Budget)]);
}

#[test]
fn holdout_assignment_tracks_the_rate_and_nests_across_rates() {
    let keys: Vec<String> = (0..20_000)
        .map(|i| format!("{}", uuid::Uuid::from_u128(i * 0x9e37_79b9_7f4a_7c15)))
        .collect();
    assert!(keys.iter().all(|k| !in_holdout(k, 0.0)));
    for rate in [0.05, 0.5] {
        let held = keys.iter().filter(|k| in_holdout(k, rate)).count();
        let share = held as f64 / keys.len() as f64;
        assert!((share - rate).abs() < 0.01, "{rate}: {share}");
    }
    assert!(
        keys.iter()
            .filter(|k| in_holdout(k, 0.05))
            .all(|k| in_holdout(k, 0.5))
    );
}

#[test]
fn injection_payload_counts_tokens_targets_and_grouped_drops() {
    let mut inj = Injection::default();
    assert!(inj.is_empty());
    inj.add(
        ItemKind::Playbook,
        &[ContextItem::with_id("pb-1".to_owned(), "x".repeat(40))],
    );
    inj.add(
        ItemKind::Curator,
        &[ContextItem::with_id(
            "curated:mem-1,mem-2".to_owned(),
            "y".repeat(20),
        )],
    );
    inj.drop_ids(ItemKind::Memory, DropReason::Dedup, ["mem-1".to_owned()]);
    inj.drop_ids(ItemKind::Memory, DropReason::Dedup, ["mem-3".to_owned()]);
    inj.drop_ids(
        ItemKind::Memory,
        DropReason::Workspace,
        Vec::<String>::new(),
    );
    assert_eq!(inj.recall_ms(), None);
    inj.set_recall_ms(42);
    assert_eq!(inj.recall_ms(), Some(42));
    assert_eq!(inj.targets(), vec!["pb-1", "mem-1", "mem-2"]);
    let payload = Value::Object(inj.payload("UserPromptSubmit").into_iter().collect());
    assert_eq!(payload["hookEvent"], "UserPromptSubmit");
    assert_eq!(payload["tokensInjected"], json!(inj.tokens()));
    assert_eq!(payload["recallMs"], json!(42));
    assert!(inj.tokens() > 0);
    assert_eq!(payload["items"][0]["kind"], "playbook");
    assert_eq!(payload["items"][1]["kind"], "curator");
    assert_eq!(
        payload["dropped"],
        json!([{"kind": "memory", "reason": "dedup", "count": 2, "ids": ["mem-1", "mem-3"]}])
    );
}

#[tokio::test]
async fn user_prompt_submit_reports_injected_items_tokens_and_drop_reasons() {
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events_route = Arc::clone(&events);
    let big = "deploy ".repeat(900);

    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(_body): Json<Value>| {
                let big = big.clone();
                async move {
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "playbookIds": ["pb-1"],
                        "settings": {},
                        "memories": [
                            {"id": "mem-big", "content": big, "category": "principle"},
                            {"id": "mem-1", "content": "Run migrations inside a maintenance window.", "category": "principle"},
                            {"id": "mem-brief", "content": "Reviewer subagents do not push, merge, or open a PR.", "category": "principle", "tags": ["role:reviewer"]}
                        ],
                        "playbooks": [{
                            "id": "pb-1",
                            "nodeType": "playbook",
                            "name": "Deploy",
                            "lifecycle": "active",
                            "context": "[PLAYBOOK: Deploy]\n1. Migrate: run migrations"
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {
                            "id": 1,
                            "at": "2026-12-17T00:00:00.000Z",
                            "kind": body["kind"],
                            "actor": "worker",
                            "targets": [],
                            "payload": {}
                        },
                        "updatedNodes": []
                    }))
                }
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("ups");
    let worker_cfg = worker_cfg(eng_addr, &dir);

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg,
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let url = format!("http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit");
    for prompt in [
        "Deploy billing schema migration now",
        "Deploy billing schema migration again",
    ] {
        let resp = http
            .post(&url)
            .json(&json!({"session_id": "s-inj-1", "prompt": prompt, "cwd": "/work/billing"}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("hook: {e}"));
        assert!(resp.status().is_success());
        let mut waited = 0;
        while events.lock().map_or(0, |g| g.len()) < 1 && waited < 100 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            waited += 1;
        }
    }
    let mut waited = 0;
    while events.lock().map_or(0, |g| g.len()) < 2 && waited < 100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    let got = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(got.len(), 2, "{got:?}");

    let first = &got[0];
    assert_eq!(first["kind"], "memory.injected");
    assert_eq!(first["sessionKey"], "s-inj-1");
    assert_eq!(first["agent"], "claude-code");
    assert!(first["workspace"].is_string(), "{first}");
    let p = &first["payload"];
    assert_eq!(p["hookEvent"], "UserPromptSubmit");
    assert!(p["recallMs"].is_u64(), "{p}");
    let pb = find(&p["items"], "id", "pb-1").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(pb["kind"], "playbook");
    let mem = find(&p["items"], "id", "mem-1").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(mem["kind"], "memory");
    let sum: u64 = p["items"]
        .as_array()
        .map(|a| a.iter().filter_map(|i| i["tokens"].as_u64()).sum())
        .unwrap_or(0);
    assert!(sum > 0);
    assert_eq!(p["tokensInjected"], json!(sum));
    let budget = find(&p["dropped"], "reason", "budget").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(budget["kind"], "memory");
    assert_eq!(budget["ids"], json!(["mem-big"]));
    let role = find(&p["dropped"], "reason", "role").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(role["kind"], "memory");
    assert_eq!(role["ids"], json!(["mem-brief"]));
    assert!(find(&p["items"], "id", "mem-brief").is_none(), "{p}");
    let targets = first["targets"].as_array().cloned().unwrap_or_default();
    assert!(targets.contains(&json!("pb-1")) && targets.contains(&json!("mem-1")));

    let second = &got[1]["payload"];
    assert_eq!(second["tokensInjected"], json!(0));
    assert!(second["recallMs"].is_u64(), "{second}");
    assert!(find(&second["items"], "id", "mem-1").is_none(), "{second}");
    let dedup: Vec<&Value> = second["dropped"]
        .as_array()
        .map(|a| a.iter().filter(|d| d["reason"] == "dedup").collect())
        .unwrap_or_default();
    assert!(
        dedup
            .iter()
            .any(|d| d["kind"] == "playbook" && d["ids"] == json!(["pb-1"])),
        "{second}"
    );
    assert!(
        dedup
            .iter()
            .any(|d| d["kind"] == "memory" && d["ids"] == json!(["mem-1"])),
        "{second}"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn routed_session_also_reads_user_level_kinds_from_the_default_graph() {
    let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_route = Arc::clone(&calls);
    let events_route = Arc::clone(&events);
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                move |axum::extract::Path(graph): axum::extract::Path<String>,
                      Json(body): Json<Value>| {
                    let sink = Arc::clone(&calls_route);
                    async move {
                        if let Ok(mut g) = sink.lock() {
                            g.push((graph.clone(), body));
                        }
                        let (memories, playbook) = if graph == "acme" {
                            (
                                json!([
                                    {"id": "mem-routed", "content": "Acme builds with make.", "category": "fact"},
                                    {"id": "mem-shared", "content": "Shared note.", "category": "preference"}
                                ]),
                                "pb-routed",
                            )
                        } else {
                            (
                                json!([
                                    {"id": "mem-pref", "content": "User prefers short commit messages.", "category": "preference"},
                                    {"id": "mem-corr", "content": "Never push to main.", "category": "correction"},
                                    {"id": "mem-prin", "content": "Prefer small diffs.", "category": "principle"},
                                    {"id": "mem-dec", "content": "Acme uses Postgres.", "category": "decision", "entityRef": "project:acme"},
                                    {"id": "mem-fact", "content": "Some default fact.", "category": "fact"},
                                    {"id": "mem-shared", "content": "Shared note.", "category": "preference"}
                                ]),
                                "pb-default",
                            )
                        };
                        Json(json!({
                            "context": "",
                            "truncated": false,
                            "includedMemories": [],
                            "omitted": [],
                            "playbookIds": [playbook],
                            "settings": {},
                            "memories": memories,
                            "playbooks": [{
                                "id": playbook,
                                "nodeType": "playbook",
                                "name": playbook,
                                "lifecycle": "active",
                                "context": format!("[PLAYBOOK: {playbook}]\n1. step")
                            }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {
                            "id": 1,
                            "at": "2026-12-18T00:00:00.000Z",
                            "kind": body["kind"],
                            "actor": "worker",
                            "targets": [],
                            "payload": {}
                        },
                        "updatedNodes": []
                    }))
                }
            }),
        );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("user-level");
    let worker_cfg = WorkerConfig {
        server_url: format!("http://{eng_addr}"),
        token: aclp_hooks::cloud::Bearer::None,
        provider: InferenceProvider::Passthrough,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::from([("/work/acme".to_owned(), "acme".to_owned())]),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_subagents: false,
        capture_tools: Vec::new(),
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: 20,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        pretool_max_injections: superaligned_worker::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
        session_instructions: false,
        session_rules: false,
        playbook_index: false,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
    };
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg,
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let url = format!("http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit");
    let wait_events = |n: usize| {
        let events = Arc::clone(&events);
        async move {
            let mut waited = 0;
            while events.lock().map_or(0, |g| g.len()) < n && waited < 100 {
                tokio::time::sleep(Duration::from_millis(20)).await;
                waited += 1;
            }
        }
    };

    let resp = http
        .post(&url)
        .json(&json!({"session_id": "s-routed", "prompt": "How do we build and deploy acme", "cwd": "/work/acme"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());
    wait_events(1).await;

    let got = calls.lock().map(|g| g.clone()).unwrap_or_default();
    let graphs: Vec<&str> = got.iter().map(|(g, _)| g.as_str()).collect();
    assert_eq!(graphs.len(), 2, "{got:?}");
    assert!(
        graphs.contains(&"acme") && graphs.contains(&DEFAULT_GRAPH),
        "{got:?}"
    );
    let (_, default_body) = got
        .iter()
        .find(|(g, _)| g == DEFAULT_GRAPH)
        .unwrap_or_else(|| panic!("{got:?}"));
    assert_eq!(
        default_body["includePlaybooks"],
        json!(false),
        "{default_body}"
    );

    let ev = events.lock().map(|g| g.clone()).unwrap_or_default();
    let p = &ev[0]["payload"];
    for id in [
        "pb-routed",
        "mem-routed",
        "mem-shared",
        "mem-pref",
        "mem-corr",
        "mem-prin",
        "mem-dec",
    ] {
        assert!(find(&p["items"], "id", id).is_some(), "{id}: {p}");
    }
    for id in ["mem-fact", "pb-default"] {
        assert!(find(&p["items"], "id", id).is_none(), "{id}: {p}");
    }
    let shared = p["items"]
        .as_array()
        .map_or(0, |a| a.iter().filter(|i| i["id"] == "mem-shared").count());
    assert_eq!(shared, 1, "{p}");

    if let Ok(mut g) = calls.lock() {
        g.clear();
    }
    let resp = http
        .post(&url)
        .json(&json!({"session_id": "s-default", "prompt": "How do we build and deploy elsewhere", "cwd": "/elsewhere/proj"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());
    wait_events(2).await;
    let got = calls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, DEFAULT_GRAPH);

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn memory_about_a_deleted_function_is_not_injected_and_is_marked_stale_unless_kept() {
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let applies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let (events_route, applies_route) = (Arc::clone(&events), Arc::clone(&applies));
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(|Json(body): Json<Value>| async move {
                let ws = body["workspace"].clone();
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": [
                        {"id": "mem-gone", "content": "Refunds go through `refund_invoice()` in `src/billing.rs`.", "category": "fact", "workspace": ws, "codePaths": ["src/billing.rs"], "codeSymbols": ["refund_invoice"]},
                        {"id": "mem-live", "content": "Charges go through `charge_card()` in `src/billing.rs`.", "category": "fact", "workspace": ws, "codePaths": ["src/billing.rs"], "codeSymbols": ["charge_card"]},
                        {"id": "mem-kept", "content": "Credit notes still mention `issue_credit()` in `src/credits.rs`.", "category": "fact", "workspace": ws}
                    ]
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/apply",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&applies_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body);
                    }
                    Json(json!({"revision": 1, "results": []}))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {"id": 1, "at": "2026-12-17T00:00:00.000Z", "kind": body["kind"], "actor": "worker", "targets": [], "payload": {}},
                        "updatedNodes": []
                    }))
                }
            }),
        );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("stale");
    let repo = dir.join("billing");
    std::fs::create_dir_all(repo.join(".git")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::create_dir_all(repo.join("src")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(repo.join("src/billing.rs"), "pub fn charge_card() {}\n")
        .unwrap_or_else(|e| panic!("{e}"));

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg(eng_addr, &dir.join("state")),
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let resp = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({"session_id": "s-stale-1", "prompt": "How do billing refunds and charges work?", "cwd": repo.join("src").to_string_lossy()}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());
    let text = resp.text().await.unwrap_or_default();
    assert!(text.contains("charge_card"), "{text}");
    assert!(!text.contains("refund_invoice"), "{text}");
    assert!(text.contains("issue_credit"), "{text}");

    let mut waited = 0;
    while (events.lock().map_or(0, |g| g.len()) < 1 || applies.lock().map_or(0, |g| g.len()) < 1)
        && waited < 100
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    let got = events.lock().map(|g| g.clone()).unwrap_or_default();
    let p = &got.first().unwrap_or_else(|| panic!("no event"))["payload"];
    let stale = find(&p["dropped"], "reason", "stale").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(stale["kind"], "memory");
    assert_eq!(stale["ids"], json!(["mem-gone"]));
    assert!(find(&p["items"], "id", "mem-gone").is_none(), "{p}");

    let batches = applies.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        batches,
        vec![json!({"operations": [
            {"op": "update_lifecycle", "target_id": "mem-gone", "status": "dormant"},
            {"op": "update_attributes", "target_id": "mem-gone", "patch": {"dormantReason": "stale: refund_invoice not found"}}
        ]})]
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_prompt_submit_caps_strong_candidates_at_default_items_and_tokens() {
    let calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let calls_route = Arc::clone(&calls);
    let events_route = Arc::clone(&events);

    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(body): Json<Value>| {
                let calls_sink = Arc::clone(&calls_route);
                async move {
                    if let Ok(mut g) = calls_sink.lock() {
                        g.push(body.clone());
                    }
                    let prompt = body["prompt"].as_str().unwrap_or_default();
                    let (memories, selected) = if prompt.contains("verbose") {
                        let long_chunk = "architecture decision record for billing ledger ".repeat(11);
                        let mems: Vec<Value> = (1..=6)
                            .map(|i| {
                                json!({
                                    "id": format!("mem-long-{i}"),
                                    "content": format!("Rule {i}: {long_chunk}"),
                                    "category": "decision"
                                })
                            })
                            .collect();
                        let sel: Vec<Value> = (1..=6)
                            .map(|i| json!({"id": format!("mem-long-{i}"), "score": 2.0 - f64::from(i) * 0.1}))
                            .collect();
                        (mems, sel)
                    } else {
                        let mems: Vec<Value> = (1..=6)
                            .map(|i| {
                                json!({
                                    "id": format!("mem-strong-{i}"),
                                    "content": format!("Strong billing rule number {i} for deployment checks."),
                                    "category": "principle"
                                })
                            })
                            .collect();
                        let sel: Vec<Value> = (1..=6)
                            .map(|i| json!({"id": format!("mem-strong-{i}"), "score": 2.0 - f64::from(i) * 0.1}))
                            .collect();
                        (mems, sel)
                    };
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": memories,
                        "trace": {
                            "dropped": [],
                            "selected": selected
                        }
                    }))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {
                            "id": 1,
                            "at": "2026-12-20T00:00:00.000Z",
                            "kind": body["kind"],
                            "actor": "worker",
                            "targets": [],
                            "payload": {}
                        },
                        "updatedNodes": []
                    }))
                }
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("cap");
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg(eng_addr, &dir),
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let url = format!("http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit");

    let resp = http
        .post(&url)
        .json(&json!({"session_id": "s-cap-items", "prompt": "Deploy billing service checks now", "cwd": "/work/billing"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());

    let resp_tok = http
        .post(&url)
        .json(&json!({"session_id": "s-cap-tokens", "prompt": "Review verbose billing architecture records", "cwd": "/work/billing"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp_tok.status().is_success());

    let mut waited = 0;
    while events.lock().map_or(0, |g| g.len()) < 2 && waited < 100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }

    let recall_bodies = calls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(recall_bodies.len(), 2, "{recall_bodies:?}");
    assert!(
        recall_bodies.iter().all(|b| b["trace"] == json!(true)),
        "{recall_bodies:?}"
    );

    let got = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(got.len(), 2, "{got:?}");

    let item_ev = got
        .iter()
        .find(|e| e["sessionKey"] == "s-cap-items")
        .unwrap_or_else(|| panic!("{got:?}"));
    let item_items = item_ev["payload"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{item_ev}"));
    assert_eq!(item_items.len(), 3, "{item_ev}");
    assert!(
        item_ev["payload"]["tokensInjected"].as_u64().unwrap_or(999) <= 300,
        "{item_ev}"
    );
    let item_budget = find(&item_ev["payload"]["dropped"], "reason", "budget")
        .unwrap_or_else(|| panic!("{item_ev}"));
    assert_eq!(
        item_budget["ids"],
        json!(["mem-strong-4", "mem-strong-5", "mem-strong-6"])
    );

    let tok_ev = got
        .iter()
        .find(|e| e["sessionKey"] == "s-cap-tokens")
        .unwrap_or_else(|| panic!("{got:?}"));
    let tok_items = tok_ev["payload"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{tok_ev}"));
    assert!(tok_items.len() <= 2, "{tok_ev}");
    assert!(
        tok_ev["payload"]["tokensInjected"].as_u64().unwrap_or(999) <= 300,
        "{tok_ev}"
    );

    let hz: Value = http
        .get(format!("http://{aclp_addr}/healthz"))
        .send()
        .await
        .unwrap_or_else(|e| panic!("healthz: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("healthz json: {e}"));
    assert_eq!(hz["features"]["inject_max_items"], json!(3));
    assert_eq!(hz["features"]["inject_max_tokens"], json!(300));
    assert_eq!(
        hz["features"]["inject_min_score"],
        json!(superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE)
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_one_word_match_is_added_only_for_a_question_with_one_meaningful_word() {
    const PROMPT: &str = "it's 2pm, can I run the migration now?";
    let recalls: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = Arc::clone(&recalls);
    let engine_router = Router::new().route(
        "/v1/graphs/{graph}/recalls",
        post(move |Json(body): Json<Value>| async move {
            let query_words = if body["prompt"] == PROMPT { 4 } else { 1 };
            let memories = if body["workspace"] == "shop" {
                json!([
                    {"id": "mem-word", "content": "we run every morning"},
                    {"id": "mem-rule", "content": "we never run migrations before 6pm"},
                    {"id": "mem-linked", "content": "Dana approves each one"}
                ])
            } else {
                json!([])
            };
            if let Ok(mut seen) = sink.lock() {
                seen.push(body);
            }
            Json(json!({
                "context": "",
                "truncated": false,
                "includedMemories": [],
                "omitted": [],
                "settings": {},
                "memories": memories,
                "trace": {"queryWords": query_words, "dropped": [], "selected": [
                    {"id": "mem-word", "score": 1.6, "matchedWords": 1},
                    {"id": "mem-rule", "score": 1.5, "matchedWords": 2},
                    {"id": "mem-linked", "score": 1.4}
                ]}
            }))
        }),
    );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("prompt-alone");
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg(eng_addr, &dir),
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    for (idx, (harness, prompt, one_word)) in [
        ("claude-code", PROMPT, false),
        ("codex", PROMPT, false),
        ("claude-code", "when does it run?", true),
        ("codex", "when does it run?", true),
        ("claude-code", "make it run", false),
    ]
    .into_iter()
    .enumerate()
    {
        let body = http
            .post(format!(
                "http://{aclp_addr}/aclp/hooks/{harness}?event=UserPromptSubmit"
            ))
            .json(&json!({
                "session_id": format!("s-{idx}"),
                "hook_event_name": "UserPromptSubmit",
                "prompt": prompt,
                "cwd": "/work/shop",
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{harness}: {e}"))
            .text()
            .await
            .unwrap_or_default();
        assert!(
            body.contains("we never run migrations") && body.contains("Dana approves"),
            "{harness}: {body}"
        );
        assert_eq!(
            body.contains("every morning"),
            one_word,
            "{harness} {prompt}: {body}"
        );
    }
    let seen = recalls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(seen.len(), 5, "{seen:?}");
    assert_eq!(seen[0]["prompt"], PROMPT);
    assert!(seen.iter().all(|r| r["workspace"] == "shop"), "{seen:?}");

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_prompt_submit_injects_nothing_when_all_candidates_fall_below_inject_min_score() {
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events_route = Arc::clone(&events);

    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(_body): Json<Value>| async move {
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": [
                        {"id": "mem-weak-1", "content": "Tangential fact about billing queues.", "category": "fact"},
                        {"id": "mem-weak-2", "content": "Unrelated 2-hop note about staging.", "category": "fact"}
                    ],
                    "trace": {
                        "dropped": [],
                        "selected": [
                            {"id": "mem-weak-1", "score": 0.62},
                            {"id": "mem-weak-2", "score": 0.41}
                        ]
                    }
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {
                            "id": 1,
                            "at": "2026-12-20T00:00:00.000Z",
                            "kind": body["kind"],
                            "actor": "worker",
                            "targets": [],
                            "payload": {}
                        },
                        "updatedNodes": []
                    }))
                }
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("below-bar");
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg(eng_addr, &dir),
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let resp = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({"session_id": "s-below-bar", "prompt": "Explain billing reconciliation architecture", "cwd": "/work/billing"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());
    let body = resp.text().await.unwrap_or_default();
    assert!(!body.contains("Tangential fact"), "{body}");
    assert!(!body.contains("Unrelated 2-hop"), "{body}");

    let mut waited = 0;
    while events.lock().map_or(0, |g| g.len()) < 1 && waited < 100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    let got = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(got.len(), 1, "{got:?}");
    let p = &got[0]["payload"];
    assert_eq!(p["tokensInjected"], json!(0), "{p}");
    assert_eq!(p["items"], json!([]), "{p}");
    let rel = find(&p["dropped"], "reason", "relevance").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(rel["kind"], "memory");
    assert_eq!(rel["ids"], json!(["mem-weak-1", "mem-weak-2"]));

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn toml_env_and_cli_overrides_control_inject_min_score_and_budgets() {
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(_body): Json<Value>| async move {
                let mems: Vec<Value> = (1..=5)
                    .map(|i| {
                        json!({
                            "id": format!("mem-ov-{i}"),
                            "content": format!("Override candidate {i} for billing service."),
                            "category": "fact"
                        })
                    })
                    .collect();
                let sel: Vec<Value> = [0.60, 0.70, 0.90, 1.10, 1.30]
                    .into_iter()
                    .enumerate()
                    .map(
                        |(idx, score)| json!({"id": format!("mem-ov-{}", idx + 1), "score": score}),
                    )
                    .collect();
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": mems,
                    "trace": {
                        "dropped": [],
                        "selected": sel
                    }
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "event": {
                        "id": 1,
                        "at": "2026-12-20T00:00:00.000Z",
                        "kind": body["kind"],
                        "actor": "worker",
                        "targets": [],
                        "payload": {}
                    },
                    "updatedNodes": []
                }))
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("overrides");
    let cfg_path = dir.join("worker.toml");
    let state_toml = serde_json::to_string(&dir.join("state-toml").to_string_lossy())
        .unwrap_or_else(|e| panic!("encode state_dir: {e}"));
    std::fs::write(
        &cfg_path,
        format!(
            "server_url = \"http://{eng_addr}\"\nstate_dir = {state_toml}\nsession_instructions = false\nplaybook_index = false\ninject_max_items = 2\ninject_max_tokens = 250\ninject_min_score = 1.0\n",
        ),
    )
    .unwrap_or_else(|e| panic!("write toml: {e}"));
    let cfg_str = cfg_path.to_string_lossy().into_owned();

    let run_probe = |cfg: WorkerConfig, session_id: &'static str| async move {
        let aclp_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind aclp: {e}"));
        let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
            let _ = stop_rx.await;
        }));
        let http = reqwest::Client::builder()
            .tls_backend_preconfigured(superaligned_worker::tls_config())
            .build()
            .unwrap_or_else(|e| panic!("{e}"));
        let resp = http
            .post(format!(
                "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
            ))
            .json(&json!({"session_id": session_id, "prompt": "Check billing overrides for deployment", "cwd": "/work/billing"}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("hook: {e}"));
        assert!(resp.status().is_success());
        let body = resp.text().await.unwrap_or_default();
        let _ = stop_tx.send(());
        let _ = serve_task.await;
        body
    };

    let empty_env = BTreeMap::new();
    let superaligned_worker::config::ParseOutcome::Run(toml_cfg) =
        superaligned_worker::config::parse_args(
            &["--config".to_owned(), cfg_str.clone()],
            &empty_env,
        )
        .unwrap_or_else(|e| panic!("parse toml: {e}"))
    else {
        panic!("expected Run");
    };
    let toml_body = run_probe(*toml_cfg, "s-ov-toml").await;
    assert!(toml_body.contains("Override candidate 4"), "{toml_body}");
    assert!(toml_body.contains("Override candidate 5"), "{toml_body}");
    assert!(!toml_body.contains("Override candidate 3"), "{toml_body}");

    let env = BTreeMap::from([
        ("SUPERALIGNED_INJECT_MAX_ITEMS".to_owned(), "5".to_owned()),
        (
            "SUPERALIGNED_INJECT_MAX_TOKENS".to_owned(),
            "600".to_owned(),
        ),
        ("SUPERALIGNED_INJECT_MIN_SCORE".to_owned(), "0.0".to_owned()),
    ]);
    let superaligned_worker::config::ParseOutcome::Run(env_cfg) =
        superaligned_worker::config::parse_args(&["--config".to_owned(), cfg_str.clone()], &env)
            .unwrap_or_else(|e| panic!("parse env: {e}"))
    else {
        panic!("expected Run");
    };
    let env_body = run_probe(*env_cfg, "s-ov-env").await;
    for i in 1..=5 {
        assert!(
            env_body.contains(&format!("Override candidate {i}")),
            "missing {i}: {env_body}"
        );
    }

    let superaligned_worker::config::ParseOutcome::Run(cli_cfg) =
        superaligned_worker::config::parse_args(
            &[
                "--config".to_owned(),
                cfg_str,
                "--inject-max-items".to_owned(),
                "1".to_owned(),
                "--inject-max-tokens".to_owned(),
                "120".to_owned(),
                "--inject-min-score".to_owned(),
                "1.2".to_owned(),
            ],
            &env,
        )
        .unwrap_or_else(|e| panic!("parse cli: {e}"))
    else {
        panic!("expected Run");
    };
    let cli_body = run_probe(*cli_cfg, "s-ov-cli").await;
    assert!(cli_body.contains("Override candidate 5"), "{cli_body}");
    assert!(!cli_body.contains("Override candidate 4"), "{cli_body}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stale_repo_memories_are_dropped_before_injection() {
    let repo = tmp_dir("stale-repo");
    for d in [".git", ".github/workflows"] {
        std::fs::create_dir_all(repo.join(d)).unwrap_or_else(|e| panic!("{e}"));
    }
    for (f, body) in [
        (".github/workflows/ci.yml", "name: CI\n"),
        ("rust-toolchain.toml", "[toolchain]\nchannel = \"1.98.0\"\n"),
        ("package.json", r#"{"scripts":{"fmt":"cargo fmt"}}"#),
    ] {
        std::fs::write(repo.join(f), body).unwrap_or_else(|e| panic!("{e}"));
    }
    let ws = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cwd = repo.to_string_lossy().into_owned();

    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let applies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let (events_route, applies_route) = (Arc::clone(&events), Arc::clone(&applies));
    let memories = json!([
        {"id": "mem-dotpath", "content": "CI runs .github/workflows/ui.yml on every PR.", "category": "fact", "workspace": ws, "codePaths": [".github/workflows/ui.yml"]},
        {"id": "mem-uiqa", "content": "The ui-qa workflow must pass before merge.", "category": "fact", "workspace": ws},
        {"id": "mem-yml", "content": "CI runs ui.yml and telegram.yml on every push.", "category": "fact", "workspace": ws},
        {"id": "mem-nightly", "content": "Format with the nightly-2026-06-20 toolchain.", "category": "fact", "workspace": ws},
        {"id": "mem-script", "content": "Before pushing, run `pnpm run check:ui`.", "category": "fact", "workspace": ws},
        {"id": "mem-ok", "content": "The ci.yml workflow runs `pnpm run fmt` on the 1.98.0 toolchain.", "category": "fact", "workspace": ws, "codePaths": [".github/workflows/ci.yml"]},
        {"id": "mem-other", "content": "The ui.yml workflow runs the UI checks.", "category": "fact", "workspace": "other-repo"}
    ]);
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(_body): Json<Value>| {
                let memories = memories.clone();
                async move {
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "playbookIds": [],
                        "settings": {},
                        "memories": memories,
                        "playbooks": []
                    }))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/apply",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&applies_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body);
                    }
                    Json(json!({"revision": 1, "results": []}))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {
                            "id": 1,
                            "at": "2026-12-18T00:00:00.000Z",
                            "kind": body["kind"],
                            "actor": "worker",
                            "targets": [],
                            "payload": {}
                        },
                        "updatedNodes": []
                    }))
                }
            }),
        );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("stale-state");
    let mut cfg = worker_cfg(eng_addr, &dir);
    cfg.inject_max_items = 20;
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let url = format!("http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit");
    let resp = http
        .post(&url)
        .json(&json!({"session_id": "s-stale", "prompt": "Fix the failing CI format check", "cwd": cwd}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());
    let mut waited = 0;
    while (events.lock().map_or(0, |g| g.len()) < 1 || applies.lock().map_or(0, |g| g.len()) < 1)
        && waited < 100
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    let got = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(got.len(), 1, "{got:?}");
    let p = &got[0]["payload"];
    for id in ["mem-ok", "mem-other"] {
        assert!(find(&p["items"], "id", id).is_some(), "{id}: {p}");
    }
    let stale = find(&p["dropped"], "reason", "stale").unwrap_or_else(|| panic!("{p}"));
    assert_eq!(stale["kind"], "memory");
    assert_eq!(
        stale["ids"],
        json!([
            "mem-dotpath",
            "mem-uiqa",
            "mem-yml",
            "mem-nightly",
            "mem-script"
        ]),
        "{p}"
    );
    for id in [
        "mem-dotpath",
        "mem-uiqa",
        "mem-yml",
        "mem-nightly",
        "mem-script",
    ] {
        assert!(find(&p["items"], "id", id).is_none(), "{id}: {p}");
    }
    let batches = applies.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(
        batches,
        vec![json!({"operations": [
            {"op": "update_lifecycle", "target_id": "mem-dotpath", "status": "dormant"},
            {"op": "update_attributes", "target_id": "mem-dotpath", "patch": {"dormantReason": "stale: .github/workflows/ui.yml not found"}}
        ]})]
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&repo);
}

#[tokio::test]
async fn session_end_emits_memory_usefulness_and_respects_flag_and_holdout() {
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events_route = Arc::clone(&events);

    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(_body): Json<Value>| async move {
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": [
                        {
                            "id": "mem-path",
                            "content": "Always validate billing inputs in src/foo.rs before writing.",
                            "category": "fact"
                        },
                        {
                            "id": "mem-quote",
                            "content": "Use `pg_dump --format=custom` before running schema migrations.",
                            "category": "procedure"
                        },
                        {
                            "id": "mem-unused",
                            "content": "Redis sentinel failover runs on port 26379 in staging.",
                            "category": "fact"
                        },
                        {
                            "id": "mem-wrong",
                            "content": "Legacy billing deploys use heroku pipelines.",
                            "category": "fact"
                        }
                    ],
                    "trace": {
                        "dropped": [],
                        "selected": [
                            {"id": "mem-path", "score": 1.35},
                            {"id": "mem-quote", "score": 1.25},
                            {"id": "mem-unused", "score": 1.15},
                            {"id": "mem-wrong", "score": 1.05}
                        ]
                    }
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&events_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body.clone());
                    }
                    Json(json!({
                        "event": {
                            "id": 1,
                            "at": "2026-12-20T00:00:00.000Z",
                            "kind": body["kind"],
                            "actor": "worker",
                            "targets": [],
                            "payload": {}
                        },
                        "updatedNodes": []
                    }))
                }
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("usefulness");
    let mut cfg = worker_cfg(eng_addr, &dir);
    cfg.inject_max_items = 5;
    cfg.inject_max_tokens = 800;

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let hook = |event: &str| format!("http://{aclp_addr}/aclp/hooks/claude-code?event={event}");

    let hz: Value = http
        .get(format!("http://{aclp_addr}/healthz"))
        .send()
        .await
        .unwrap_or_else(|e| panic!("healthz: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("healthz json: {e}"));
    assert_eq!(hz["features"]["usefulness_signal"], json!(true));

    assert!(
        http.post(hook("UserPromptSubmit"))
            .json(&json!({
                "session_id": "s-use-1",
                "prompt": "Update billing validation and run migration checks",
                "cwd": "/work/billing"
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook("PreToolUse"))
            .json(&json!({
                "session_id": "s-use-1",
                "tool_name": "Read",
                "tool_input": {"file_path": "/work/billing/src/foo.rs"}
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook("PreToolUse"))
            .json(&json!({
                "session_id": "s-use-1",
                "tool_name": "mcp__superaligned__correct",
                "tool_input": {"replaces": "mem-wrong", "content": "Billing deploys use flyctl."}
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook("Stop"))
            .json(&json!({
                "session_id": "s-use-1",
                "last_assistant_message": "I ran `pg_dump --format=custom` before applying the schema update."
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook("SessionEnd"))
            .json(&json!({"session_id": "s-use-1"}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook("SessionEnd"))
            .json(&json!({"session_id": "s-empty"}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );

    let mut waited = 0;
    while waited < 100 {
        let has_usefulness = events.lock().is_ok_and(|g| {
            g.iter()
                .any(|e| e["kind"] == "memory.usefulness" && e["sessionKey"] == "s-use-1")
        });
        if has_usefulness {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }

    let got = events.lock().map(|g| g.clone()).unwrap_or_default();
    let usefulness_events: Vec<&Value> = got
        .iter()
        .filter(|e| e["kind"] == "memory.usefulness")
        .collect();
    assert_eq!(usefulness_events.len(), 1, "{got:?}");
    let u = usefulness_events[0];
    assert_eq!(u["sessionKey"], json!("s-use-1"));
    assert_eq!(u["agent"], json!("claude-code"));
    assert_eq!(u["workspace"], json!("billing"));
    assert_eq!(
        u["targets"],
        json!(["mem-path", "mem-quote", "mem-unused", "mem-wrong"])
    );
    assert_eq!(u["payload"]["used"], json!(2), "{u}");
    assert_eq!(u["payload"]["unused"], json!(1), "{u}");
    assert_eq!(u["payload"]["misleading"], json!(1), "{u}");
    assert_eq!(
        u["payload"]["items"],
        json!([
            {"id": "mem-path", "kind": "memory", "verdict": "used", "signal": "tool_path"},
            {"id": "mem-quote", "kind": "memory", "verdict": "used", "signal": "quote"},
            {"id": "mem-unused", "kind": "memory", "verdict": "unused", "signal": null},
            {"id": "mem-wrong", "kind": "memory", "verdict": "misleading", "signal": "correct"}
        ]),
        "{u}"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;

    if let Ok(mut g) = events.lock() {
        g.clear();
    }
    let dir_off = tmp_dir("usefulness-off");
    let mut cfg_off = worker_cfg(eng_addr, &dir_off);
    cfg_off.inject_max_items = 5;
    cfg_off.inject_max_tokens = 800;
    cfg_off.usefulness_signal = false;

    let aclp_off = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp off: {e}"));
    let aclp_off_addr = aclp_off.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_off_tx, stop_off_rx) = oneshot::channel::<()>();
    let serve_off = tokio::spawn(superaligned_worker::serve(cfg_off, aclp_off, async {
        let _ = stop_off_rx.await;
    }));
    let hook_off =
        |event: &str| format!("http://{aclp_off_addr}/aclp/hooks/claude-code?event={event}");

    let hz_off: Value = http
        .get(format!("http://{aclp_off_addr}/healthz"))
        .send()
        .await
        .unwrap_or_else(|e| panic!("healthz off: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("healthz off json: {e}"));
    assert_eq!(hz_off["features"]["usefulness_signal"], json!(false));

    assert!(
        http.post(hook_off("UserPromptSubmit"))
            .json(&json!({
                "session_id": "s-off",
                "prompt": "Update billing validation in src/foo.rs",
                "cwd": "/work/billing"
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook_off("PreToolUse"))
            .json(&json!({
                "session_id": "s-off",
                "tool_name": "Read",
                "tool_input": {"file_path": "src/foo.rs"}
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook_off("SessionEnd"))
            .json(&json!({"session_id": "s-off"}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );

    let mut waited_off = 0;
    while waited_off < 50 {
        let has_inj = events
            .lock()
            .is_ok_and(|g| g.iter().any(|e| e["kind"] == "memory.injected"));
        if has_inj {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited_off += 1;
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    let got_off = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        got_off.iter().any(|e| e["kind"] == "memory.injected"),
        "{got_off:?}"
    );
    assert!(
        !got_off.iter().any(|e| e["kind"] == "memory.usefulness"),
        "{got_off:?}"
    );

    let _ = stop_off_tx.send(());
    let _ = serve_off.await;

    if let Ok(mut g) = events.lock() {
        g.clear();
    }
    let dir_hold = tmp_dir("usefulness-holdout");
    let mut cfg_hold = worker_cfg(eng_addr, &dir_hold);
    cfg_hold.inject_max_items = 5;
    cfg_hold.inject_max_tokens = 800;
    cfg_hold.holdout_rate = 0.5;

    let holdout_session = (0..200)
        .map(|i| format!("s-hold-{i}"))
        .find(|s| superaligned_worker::injection::in_holdout(s, 0.5))
        .unwrap_or_else(|| panic!("expected a holdout session id"));

    let aclp_hold = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp holdout: {e}"));
    let aclp_hold_addr = aclp_hold.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_hold_tx, stop_hold_rx) = oneshot::channel::<()>();
    let serve_hold = tokio::spawn(superaligned_worker::serve(cfg_hold, aclp_hold, async {
        let _ = stop_hold_rx.await;
    }));
    let hook_hold =
        |event: &str| format!("http://{aclp_hold_addr}/aclp/hooks/claude-code?event={event}");

    assert!(
        http.post(hook_hold("UserPromptSubmit"))
            .json(&json!({
                "session_id": holdout_session,
                "prompt": "Update billing validation in src/foo.rs",
                "cwd": "/work/billing"
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook_hold("PreToolUse"))
            .json(&json!({
                "session_id": holdout_session,
                "tool_name": "Read",
                "tool_input": {"file_path": "src/foo.rs"}
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );
    assert!(
        http.post(hook_hold("SessionEnd"))
            .json(&json!({"session_id": holdout_session}))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .status()
            .is_success()
    );

    let mut waited_hold = 0;
    while waited_hold < 50 {
        let has_inj = events.lock().is_ok_and(|g| {
            g.iter()
                .any(|e| e["kind"] == "memory.injected" && e["payload"]["holdout"] == json!(true))
        });
        if has_inj {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited_hold += 1;
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    let got_hold = events.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        got_hold
            .iter()
            .any(|e| e["kind"] == "memory.injected" && e["payload"]["holdout"] == json!(true)),
        "{got_hold:?}"
    );
    assert!(
        !got_hold.iter().any(|e| e["kind"] == "memory.usefulness"),
        "{got_hold:?}"
    );

    let _ = stop_hold_tx.send(());
    let _ = serve_hold.await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir_off);
    let _ = std::fs::remove_dir_all(&dir_hold);
}

#[tokio::test]
async fn prompt_recall_records_task_context_while_pre_tool_constraints_do_not() {
    let recalls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let recalls_route = Arc::clone(&recalls);
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(body): Json<Value>| {
                let sink = Arc::clone(&recalls_route);
                async move {
                    if let Ok(mut g) = sink.lock() {
                        g.push(body);
                    }
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "playbookIds": [],
                        "settings": {},
                        "memories": [],
                        "playbooks": []
                    }))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| async move {
                Json(json!({
                    "event": {
                        "id": 1,
                        "at": "2026-12-18T00:00:00.000Z",
                        "kind": body["kind"],
                        "actor": "worker",
                        "targets": [],
                        "payload": {}
                    },
                    "updatedNodes": []
                }))
            }),
        );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("task-context-record");
    let cfg = worker_cfg(eng_addr, &dir);
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("client: {e}"));

    let prompt_url = format!("http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit");
    let resp = http
        .post(&prompt_url)
        .json(&json!({
            "session_id": "s-taskctx",
            "prompt": "Investigate billing_v2 migration lock contention on postgres",
            "cwd": "/tmp/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("prompt hook: {e}"));
    assert!(resp.status().is_success());

    let pre_tool_url = format!("http://{aclp_addr}/aclp/hooks/claude-code?event=PreToolUse");
    let resp = http
        .post(&pre_tool_url)
        .json(&json!({
            "session_id": "s-taskctx",
            "tool_name": "Edit",
            "tool_input": {"file_path": "/tmp/billing/src/migrate.rs"},
            "cwd": "/tmp/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("pre-tool hook: {e}"));
    assert!(resp.status().is_success());

    let got = recalls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(
        got[0]["taskContext"], "record",
        "prompt recall: {:?}",
        got[0]
    );
    assert_eq!(got[0]["sessionKey"], "s-taskctx");
    assert!(
        got[1].get("taskContext").is_none(),
        "PreToolUse constraints recall must not set taskContext: {:?}",
        got[1]
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn vector_degraded_recall_emits_bm25_warning_on_prompt_and_session_start() {
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(|| async { Json(json!({"playbooks": []})) }),
        )
        .route(
            "/v1/graphs/{graph}/recalls",
            post(|| async {
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [{"id": "mem-bm25"}],
                    "omitted": [],
                    "settings": {},
                    "telemetry": {
                        "vectorUsed": false,
                        "vectorDegraded": true
                    },
                    "memories": [
                        {
                            "id": "mem-bm25",
                            "content": "Always run migrations inside a maintenance window.",
                            "category": "decision"
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "event": {
                        "id": 1,
                        "at": "2026-12-17T00:00:00.000Z",
                        "kind": body["kind"],
                        "actor": "worker",
                        "targets": [],
                        "payload": {}
                    },
                    "updatedNodes": []
                }))
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("vector-degraded");
    let mut cfg = worker_cfg(eng_addr, &dir);
    cfg.session_instructions = true;
    cfg.playbook_index = true;

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let schema = superaligned_worker::hook::context_schema().unwrap_or_else(|e| panic!("{e}"));
    let client = aclp::Client::new(aclp::ClientOptions::new(format!("http://{aclp_addr}/aclp")))
        .unwrap_or_else(|e| panic!("aclp client: {e}"));

    let ws_params: aclp::events::WorkspaceChangedParams = serde_json::from_value(json!({
        "sessionId": "s-deg-aclp",
        "change": "opened",
        "workspace": {"uri": "file:///work/billing", "name": "billing"}
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    client
        .notify(&ws_params)
        .unwrap_or_else(|e| panic!("workspace notify: {e}"));
    client
        .flush()
        .await
        .unwrap_or_else(|e| panic!("workspace flush: {e}"));

    let ss_params: aclp::events::SessionStartedParams = serde_json::from_value(json!({
        "sessionId": "s-deg-aclp"
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let ss_reply = client
        .request(&ss_params, &schema)
        .await
        .unwrap_or_else(|e| panic!("session start rpc: {e}"));
    assert!(
        ss_reply
            .warnings
            .iter()
            .any(|w| w.contains("BM25") && w.contains("superaligned status")),
        "{:?}",
        ss_reply.warnings
    );
    assert!(!ss_reply.context.is_empty(), "{ss_reply:?}");

    let in_params: aclp::events::InputSubmittedParams = serde_json::from_value(json!({
        "sessionId": "s-deg-aclp",
        "content": [{"type": "text", "text": "Deploy billing schema migration now"}],
        "structuredContent": {"cwd": "/work/billing"}
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let in_reply = client
        .request(&in_params, &schema)
        .await
        .unwrap_or_else(|e| panic!("input submitted rpc: {e}"));
    assert!(
        in_reply
            .warnings
            .iter()
            .any(|w| w.contains("BM25") && w.contains("superaligned status")),
        "{:?}",
        in_reply.warnings
    );
    assert!(
        in_reply
            .context
            .iter()
            .any(|c| c.content.contains("maintenance window")),
        "{in_reply:?}"
    );

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let ss_resp = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=SessionStart"
        ))
        .json(&json!({
            "session_id": "s-deg-http",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("session start http hook: {e}"));
    assert!(ss_resp.status().is_success());
    let ss_body: Value = ss_resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let ss_sys = ss_body["systemMessage"].as_str().unwrap_or_default();
    assert!(ss_sys.contains("memory degraded"), "{ss_body}");
    assert!(ss_sys.contains("BM25"), "{ss_body}");

    let resp = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({
            "session_id": "s-deg-http",
            "prompt": "Deploy billing schema migration now",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("http hook: {e}"));
    assert!(resp.status().is_success());
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let sys = body["systemMessage"].as_str().unwrap_or_default();
    assert!(sys.contains("memory degraded"), "{body}");
    assert!(sys.contains("BM25"), "{body}");
    assert!(
        body["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|s| s.contains("maintenance window")),
        "{body}"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_failed_recall_is_told_to_the_prompt_and_counted() {
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });
    let dir = tmp_dir("recall-failed");
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(
        worker_cfg(eng_addr, &dir),
        aclp_listener,
        async {
            let _ = stop_rx.await;
        },
    ));
    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let failures = async || -> Value {
        let res = http
            .get(format!("http://{aclp_addr}/healthz"))
            .send()
            .await
            .unwrap_or_else(|e| panic!("healthz: {e}"));
        let body: Value = res.json().await.unwrap_or_else(|e| panic!("{e}"));
        body["recall_failures"].clone()
    };
    assert_eq!(failures().await, 0);

    let schema = superaligned_worker::hook::context_schema().unwrap_or_else(|e| panic!("{e}"));
    let client = aclp::Client::new(aclp::ClientOptions::new(format!("http://{aclp_addr}/aclp")))
        .unwrap_or_else(|e| panic!("aclp client: {e}"));
    let params: aclp::events::InputSubmittedParams = serde_json::from_value(json!({
        "sessionId": "s-aclp",
        "content": [{"type": "text", "text": "Deploy billing schema migration now"}]
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let reply = client
        .request(&params, &schema)
        .await
        .unwrap_or_else(|e| panic!("input submitted rpc: {e}"));
    assert!(reply.context.is_empty(), "{reply:?}");
    assert_eq!(reply.warnings, ["recall failed, no memory for this prompt"]);

    let res = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({"session_id": "s-http", "prompt": "Deploy billing schema migration now"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("http hook: {e}"));
    assert!(res.status().is_success());
    let body: Value = res.json().await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        body["systemMessage"]
            .as_str()
            .is_some_and(|m| m.contains("recall failed, no memory for this prompt")),
        "{body}"
    );
    assert_eq!(failures().await, 2);

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

const HOOK_RECALL: &str = include_str!("../../../fixtures/hook-recall/cases.json");

#[derive(Debug, PartialEq)]
struct HookRun {
    requests: Vec<Value>,
    replies: Vec<Value>,
    prompt: Value,
    tool: Value,
}

async fn run_hooks(answer: &'static str, routed: bool) -> HookRun {
    let cases: Value = serde_json::from_str(HOOK_RECALL).unwrap_or_else(|e| panic!("{e}"));
    let requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let (requests_sink, events_sink) = (Arc::clone(&requests), Arc::clone(&events));
    let answers = cases.clone();
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                move |Path(graph): Path<String>, Json(body): Json<Value>| async move {
                    let kind = if body["maxHops"] == 0 {
                        "tool"
                    } else {
                        "prompt"
                    };
                    let mut reply = answers[kind][answer].clone();
                    if graph != DEFAULT_GRAPH {
                        reply["memories"] = json!([]);
                        reply["trace"]["selected"] = json!([]);
                        reply["trace"]["dropped"] = json!([]);
                    }
                    if let Ok(mut g) = requests_sink.lock() {
                        g.push(body);
                    }
                    Json(reply)
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| async move {
                let event = json!({
                    "id": 1,
                    "at": "2026-12-20T00:00:00.000Z",
                    "kind": body["kind"],
                    "actor": "worker",
                    "targets": [],
                    "payload": {}
                });
                if let Ok(mut g) = events_sink.lock() {
                    g.push(body);
                }
                Json(json!({"event": event, "updatedNodes": []}))
            }),
        );
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("answer-shapes");
    let mut cfg = worker_cfg(eng_addr, &dir);
    if routed {
        cfg.workspace_graphs = BTreeMap::from([("billing".to_owned(), "team".to_owned())]);
    }
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let mut replies = Vec::new();
    for kind in ["prompt", "tool"] {
        let resp = http
            .post(format!("http://{aclp_addr}/aclp/hooks/claude-code"))
            .json(&cases[kind]["hook"])
            .send()
            .await
            .unwrap_or_else(|e| panic!("hook: {e}"));
        assert!(resp.status().is_success());
        replies.push(resp.json().await.unwrap_or_else(|e| panic!("{e}")));
    }
    let mut waited = 0;
    while events.lock().map_or(0, |g| g.len()) < 2 && waited < 100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);

    let events = events.lock().map(|g| g.clone()).unwrap_or_default();
    let payload = |hook: &str| {
        let ev = events
            .iter()
            .find(|ev| ev["payload"]["hookEvent"] == hook)
            .unwrap_or_else(|| panic!("{hook}: {events:?}"));
        json!({"targets": ev["targets"], "dropped": ev["payload"]["dropped"]})
    };
    HookRun {
        requests: requests.lock().map(|g| g.clone()).unwrap_or_default(),
        replies,
        prompt: payload("UserPromptSubmit"),
        tool: payload("PreToolUse"),
    }
}

#[tokio::test]
async fn full_and_compact_recall_answers_inject_and_drop_the_same_memories() {
    let cases: Value = serde_json::from_str(HOOK_RECALL).unwrap_or_else(|e| panic!("{e}"));
    let old = run_hooks("full", false).await;
    let new = run_hooks("compact", false).await;
    assert_eq!(old, new);
    assert_eq!(
        json!(new.requests),
        json!([cases["prompt"]["request"], cases["tool"]["request"]])
    );
    assert_eq!(
        new.prompt,
        json!({
            "targets": ["reviewers"],
            "dropped": [{"kind": "memory", "reason": "relevance", "count": 3, "ids": ["window", "mascot", "invoices"]}]
        })
    );
    assert_eq!(
        new.tool,
        json!({
            "targets": ["force"],
            "dropped": [{"kind": "memory", "reason": "relevance", "count": 1, "ids": ["changelog"]}]
        })
    );

    let old = run_hooks("full", true).await;
    let new = run_hooks("compact", true).await;
    assert_eq!(old, new);
    assert_eq!(
        new.prompt,
        json!({
            "targets": ["reviewers"],
            "dropped": [{"kind": "memory", "reason": "relevance", "count": 1, "ids": ["invoices"]}]
        })
    );
}

async fn prompt_context(
    http: &reqwest::Client,
    aclp_addr: std::net::SocketAddr,
    session: &str,
    prompt: &str,
) -> String {
    let resp = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({"session_id": session, "prompt": prompt, "cwd": "/work/amber"}))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"));
    assert!(resp.status().is_success());
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    body["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

fn amber_recall(prompt: &str) -> (f64, &'static str) {
    if prompt.contains("updated") {
        (
            1.60,
            "Amber TLS certificates rotate from the bastion host weekly.",
        )
    } else if prompt.contains("tls") || prompt.contains("certificate") {
        (1.60, "Amber TLS certificates rotate from the bastion host.")
    } else if prompt.contains("rotate") {
        (1.00, "Amber TLS certificates rotate from the bastion host.")
    } else {
        (0.92, "Amber TLS certificates rotate from the bastion host.")
    }
}

#[tokio::test]
async fn a_weak_early_match_is_reshown_when_a_later_prompt_scores_clearly_higher() {
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(body): Json<Value>| async move {
                let prompt = body["prompt"].as_str().unwrap_or_default().to_lowercase();
                let (score, content) = amber_recall(&prompt);
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": [{
                        "id": "mem-amber",
                        "content": content,
                        "category": "principle"
                    }],
                    "trace": {
                        "dropped": [],
                        "selected": [{"id": "mem-amber", "score": score}]
                    }
                }))
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| async move {
                Json(json!({
                    "event": {
                        "id": 1,
                        "at": "2026-12-20T00:00:00.000Z",
                        "kind": body["kind"],
                        "actor": "worker",
                        "targets": [],
                        "payload": {}
                    },
                    "updatedNodes": []
                }))
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("score-reshow");
    let mut cfg = worker_cfg(eng_addr, &dir);
    cfg.session_dedup = true;
    cfg.session_dedup_turns = 0;
    cfg.inject_max_items = 3;
    cfg.inject_max_tokens = 300;

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));

    let first = prompt_context(
        &http,
        aclp_addr,
        "s-score",
        "Where does the amber service deploy?",
    )
    .await;
    assert!(
        first.contains("Amber TLS certificates rotate"),
        "weak early match should still clear the inject bar:\n{first}"
    );

    for i in 0..8 {
        let filler = prompt_context(
            &http,
            aclp_addr,
            "s-score",
            &format!("Keep checking amber deploy status {i}."),
        )
        .await;
        assert!(
            !filler.contains("Amber TLS certificates rotate"),
            "same weak score must stay hidden:\n{filler}"
        );
    }

    let modest = prompt_context(
        &http,
        aclp_addr,
        "s-score",
        "Please rotate the amber deploy notes.",
    )
    .await;
    assert!(
        !modest.contains("Amber TLS certificates rotate"),
        "a modest score lift must stay deduplicated:\n{modest}"
    );

    let strong = prompt_context(
        &http,
        aclp_addr,
        "s-score",
        "Rotate the amber TLS certificates now.",
    )
    .await;
    assert!(
        strong.contains("Amber TLS certificates rotate"),
        "a clearly higher later score must reshown the memory:\n{strong}"
    );

    let again = prompt_context(
        &http,
        aclp_addr,
        "s-score",
        "Rotate the amber TLS certificates once more.",
    )
    .await;
    assert!(
        !again.contains("Amber TLS certificates rotate"),
        "the same strong score must not spam:\n{again}"
    );

    let updated = prompt_context(
        &http,
        aclp_addr,
        "s-score",
        "Rotate the updated amber TLS certificates.",
    )
    .await;
    assert!(
        updated.contains("weekly"),
        "changed memory content must still be shown again:\n{updated}"
    );

    let compact = http
        .post(format!("http://{aclp_addr}/aclp/hooks/claude-code"))
        .json(&json!({
            "hook_event_name": "PreCompact",
            "session_id": "s-score",
            "trigger": "auto"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("compact: {e}"));
    assert!(compact.status().is_success());

    let after_compact = prompt_context(
        &http,
        aclp_addr,
        "s-score",
        "Rotate the updated amber TLS certificates.",
    )
    .await;
    assert!(
        after_compact.contains("weekly"),
        "compaction must clear shown marks:\n{after_compact}"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn session_dedup_turns_still_expires_marks_and_budget_cuts_are_not_marked() {
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(body): Json<Value>| async move {
                let prompt = body["prompt"].as_str().unwrap_or_default().to_lowercase();
                if prompt.contains("budget") {
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": [
                            {"id": "mem-keep", "content": "Keep this amber packing rule in view.", "category": "principle"},
                            {"id": "mem-amber", "content": "Amber TLS certificates rotate from the bastion host.", "category": "principle"}
                        ],
                        "trace": {
                            "dropped": [],
                            "selected": [
                                {"id": "mem-keep", "score": 1.40},
                                {"id": "mem-amber", "score": 0.92}
                            ]
                        }
                    }))
                } else {
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": [{
                            "id": "mem-amber",
                            "content": "Amber TLS certificates rotate from the bastion host.",
                            "category": "principle"
                        }],
                        "trace": {
                            "dropped": [],
                            "selected": [{"id": "mem-amber", "score": 0.92}]
                        }
                    }))
                }
            }),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| async move {
                Json(json!({
                    "event": {
                        "id": 1,
                        "at": "2026-12-20T00:00:00.000Z",
                        "kind": body["kind"],
                        "actor": "worker",
                        "targets": [],
                        "payload": {}
                    },
                    "updatedNodes": []
                }))
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("dedup-window");
    let mut cfg = worker_cfg(eng_addr, &dir);
    cfg.session_dedup = true;
    cfg.session_dedup_turns = 12;
    cfg.inject_max_items = 1;
    cfg.inject_max_tokens = 300;

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));

    let packed = prompt_context(
        &http,
        aclp_addr,
        "s-budget",
        "Check the amber budget packing.",
    )
    .await;
    assert!(packed.contains("Keep this amber packing rule"), "{packed}");
    assert!(
        !packed.contains("Amber TLS certificates rotate"),
        "memory cut for space must not be treated as shown:\n{packed}"
    );

    let later_same = prompt_context(
        &http,
        aclp_addr,
        "s-budget",
        "Where does the amber service deploy?",
    )
    .await;
    assert!(
        later_same.contains("Amber TLS certificates rotate"),
        "an unmarked budget cut must still be injectable later:\n{later_same}"
    );

    let hidden = prompt_context(
        &http,
        aclp_addr,
        "s-window",
        "Where does the amber service deploy?",
    )
    .await;
    assert!(hidden.contains("Amber TLS certificates rotate"), "{hidden}");

    for i in 0..11 {
        let again = prompt_context(
            &http,
            aclp_addr,
            "s-window",
            &format!("Keep checking amber deploy status {i}."),
        )
        .await;
        assert!(
            !again.contains("Amber TLS certificates rotate"),
            "window of 12 must hide the same score:\n{again}"
        );
    }

    let expired = prompt_context(
        &http,
        aclp_addr,
        "s-window",
        "Where does the amber service deploy after the window?",
    )
    .await;
    assert!(
        expired.contains("Amber TLS certificates rotate"),
        "session_dedup_turns must still expire the mark:\n{expired}"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pre_tool_use_keeps_only_selected_user_level_memories_from_the_default_graph() {
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                move |axum::extract::Path(graph): axum::extract::Path<String>,
                      Json(_body): Json<Value>| async move {
                    let (memories, selected) = if graph == "acme" {
                        (
                            json!([{
                                "id": "mem-routed",
                                "content": "Acme edits stay inside the workspace.",
                                "category": "principle"
                            }]),
                            json!([{"id": "mem-routed", "score": 1.30}]),
                        )
                    } else {
                        (
                            json!([
                                {
                                    "id": "mem-selected",
                                    "content": "User prefers short commit messages.",
                                    "category": "preference"
                                },
                                {
                                    "id": "mem-unselected",
                                    "content": "Never push straight to main.",
                                    "category": "principle"
                                },
                                {
                                    "id": "mem-fact",
                                    "content": "Some default fact.",
                                    "category": "fact"
                                }
                            ]),
                            json!([{"id": "mem-selected", "score": 1.10}]),
                        )
                    };
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": memories,
                        "trace": {
                            "dropped": [],
                            "selected": selected
                        }
                    }))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/events",
            post(move |Json(body): Json<Value>| async move {
                Json(json!({
                    "event": {
                        "id": 1,
                        "at": "2026-12-20T00:00:00.000Z",
                        "kind": body["kind"],
                        "actor": "worker",
                        "targets": [],
                        "payload": {}
                    },
                    "updatedNodes": []
                }))
            }),
        );

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("pretool-user-level");
    let mut cfg = worker_cfg(eng_addr, &dir);
    cfg.default_graph = DEFAULT_GRAPH.to_owned();
    cfg.workspace_graphs = BTreeMap::from([("/work/acme".to_owned(), "acme".to_owned())]);
    cfg.inject_max_items = 8;
    cfg.inject_max_tokens = 600;
    cfg.session_dedup = true;

    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("{e}"));
    let resp = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=PreToolUse"
        ))
        .json(&json!({
            "session_id": "s-pretool-user",
            "tool_name": "Edit",
            "tool_input": {"file_path": "/work/acme/src/lib.rs"},
            "cwd": "/work/acme"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("pre-tool hook: {e}"));
    assert!(resp.status().is_success());
    let body: Value = resp.json().await.unwrap_or_else(|e| panic!("{e}"));
    let ctx = body["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(
        ctx.contains("Acme edits stay inside the workspace."),
        "{ctx}"
    );
    assert!(ctx.contains("User prefers short commit messages."), "{ctx}");
    assert!(
        !ctx.contains("Never push straight to main."),
        "unselected default-graph user-level memory must stay out of PreToolUse:\n{ctx}"
    );
    assert!(!ctx.contains("Some default fact."), "{ctx}");

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

struct Replacements {
    nodes: Arc<Mutex<Vec<Value>>>,
    query_delay: Arc<Mutex<Duration>>,
    queries: Arc<Mutex<usize>>,
    engine: std::net::SocketAddr,
    dir: PathBuf,
}

struct RunningWorker {
    addr: std::net::SocketAddr,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), String>>,
}

fn instant(offset_secs: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(offset_secs))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn live_memory(id: &str, content: &str) -> Value {
    json!({
        "id": id,
        "type": "decision",
        "content": content,
        "properties": {"updated": instant(1), "threadId": "direct"}
    })
}

fn replaced_memory(id: &str, content: &str, by: &str) -> Value {
    let mut node = live_memory(id, content);
    node["properties"]["supersededBy"] = json!(by);
    node["invalid_at"] = node["properties"]["updated"].clone();
    node
}

fn is_listed(node: &Value, query: &Value) -> bool {
    let props = &node["properties"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    query["replaced"] == json!(true)
        && props["supersededBy"].is_string()
        && props["origin"] != query["where"]["origin"]["$ne"]
        && text(&props["updated"]) >= text(&query["where"]["updated"]["$gte"])
}

impl Replacements {
    async fn new(tag: &str) -> Self {
        let nodes: Arc<Mutex<Vec<Value>>> = Arc::default();
        let query_delay: Arc<Mutex<Duration>> = Arc::default();
        let queries: Arc<Mutex<usize>> = Arc::default();
        let asked = Arc::clone(&queries);
        let (listed, stored, delay) = (
            Arc::clone(&nodes),
            Arc::clone(&nodes),
            Arc::clone(&query_delay),
        );
        let router = Router::new()
            .route(
                "/v1/graphs/{graph}/recalls",
                post(|| async {
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [{"id": "mem-rule"}],
                        "omitted": [],
                        "settings": {},
                        "memories": [{"id": "mem-rule", "content": "Deploys need two reviews."}]
                    }))
                }),
            )
            .route(
                "/v1/graphs/{graph}/query",
                post(
                    move |Path(graph): Path<String>, Json(query): Json<Value>| async move {
                        *asked.lock().unwrap_or_else(|e| panic!("{e}")) += 1;
                        let wait = *delay.lock().unwrap_or_else(|e| panic!("{e}"));
                        tokio::time::sleep(wait).await;
                        let found: Vec<Value> = listed
                            .lock()
                            .unwrap_or_else(|e| panic!("{e}"))
                            .iter()
                            .rev()
                            .filter(|n| is_listed(n, &query))
                            .cloned()
                            .collect();
                        Json(json!({
                            "graph": graph, "revision": 1, "nodes": found, "has_more": false
                        }))
                    },
                ),
            )
            .route(
                "/v1/graphs/{graph}/nodes/{id}",
                get(move |Path((_, id)): Path<(String, String)>| async move {
                    let nodes = stored.lock().unwrap_or_else(|e| panic!("{e}"));
                    nodes
                        .iter()
                        .find(|n| n["id"] == json!(id))
                        .cloned()
                        .map(Json)
                        .ok_or(axum::http::StatusCode::NOT_FOUND)
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let engine = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            nodes,
            query_delay,
            queries,
            engine,
            dir: tmp_dir(tag),
        }
    }

    fn store(&self, nodes: impl IntoIterator<Item = Value>) {
        self.nodes
            .lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .extend(nodes);
    }

    async fn worker(&self) -> RunningWorker {
        self.worker_with(|_| {}).await
    }

    async fn worker_with(&self, change: impl FnOnce(&mut WorkerConfig)) -> RunningWorker {
        let mut cfg = worker_cfg(self.engine, &self.dir);
        change(&mut cfg);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(superaligned_worker::serve(cfg, listener, async {
            let _ = stopped.await;
        }));
        let ready = reqwest::Client::builder()
            .tls_backend_preconfigured(superaligned_worker::tls_config())
            .build()
            .unwrap_or_else(|e| panic!("{e}"))
            .get(format!("http://{addr}/healthz"))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(ready.status().is_success());
        RunningWorker { addr, stop, task }
    }
}

impl Drop for Replacements {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl RunningWorker {
    async fn prompt(&self, harness: &str, session: &str, cwd: &str) -> Value {
        reqwest::Client::builder()
            .tls_backend_preconfigured(superaligned_worker::tls_config())
            .build()
            .unwrap_or_else(|e| panic!("{e}"))
            .post(format!(
                "http://{}/aclp/hooks/{harness}?event=UserPromptSubmit",
                self.addr
            ))
            .json(&json!({
                "session_id": session,
                "prompt": "Deploy the billing schema migration now",
                "cwd": cwd
            }))
            .send()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .json()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

#[tokio::test]
async fn a_replaced_memory_is_shown_to_the_user_once_even_after_a_restart() {
    let world = Replacements::new("replaced-once").await;
    let mut before = replaced_memory("mem-before", "The office is in Rome", "mem-now");
    before["properties"]["updated"] = json!(instant(-3600));
    world.store([before, live_memory("mem-now", "The office is in Milan")]);

    let worker = world.worker().await;
    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");

    world.store([
        replaced_memory("mem-old", "Invoices go out on Monday", "mem-new"),
        live_memory("mem-new", "Invoices go out on Friday"),
    ]);
    let body = worker.prompt("opencode", "s-2", "/work/billing").await;
    assert!(!body.to_string().contains("mem-old"), "{body}");

    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert_eq!(
        body["systemMessage"],
        "Memory changed: \"Invoices go out on Monday\" is now \"Invoices go out on Friday\". \
         Undo: superaligned memory restore mem-old"
    );
    let context = body["hookSpecificOutput"]["additionalContext"].to_string();
    assert!(!context.contains("Invoices"), "{body}");

    for (harness, session) in [("claude-code", "s-1"), ("codex", "s-3")] {
        let body = worker.prompt(harness, session, "/work/billing").await;
        assert!(body.get("systemMessage").is_none(), "{body}");
    }
    worker.stop().await;

    let worker = world.worker().await;
    let body = worker.prompt("claude-code", "s-4", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");
    worker.stop().await;
}

#[tokio::test]
async fn replacements_the_user_made_or_would_not_notice_stay_quiet() {
    let world = Replacements::new("replaced-quiet").await;
    let worker = world.worker().await;

    let mut inferred = replaced_memory("mem-a1", "Tests run with nextest", "mem-a2");
    inferred["properties"]["origin"] = json!("inferred");
    let mut restored = replaced_memory("mem-c1", "Use tabs", "mem-c2");
    restored["properties"]["retractionReason"] = json!("restored mem-c0");
    let mut typed = live_memory("mem-d2", "The port is 9000");
    typed["properties"]["threadId"] = json!("terminal");
    let mut merged = live_memory("mem-e2", "Rob likes short and plain pull requests");
    merged["properties"]["consolidated"] = json!(true);
    let mut retracted = live_memory("mem-f2", "Standup is at ten");
    retracted["invalid_at"] = json!(instant(-1));
    world.store([
        inferred,
        live_memory("mem-a2", "Tests run with cargo test"),
        replaced_memory("mem-b1", "Use  spaces", "mem-b2"),
        live_memory("mem-b2", "use spaces."),
        restored,
        live_memory("mem-c2", "Use four spaces"),
        replaced_memory("mem-d1", "The port is 8000", "mem-d2"),
        typed,
        replaced_memory("mem-e1", "Rob likes short pull requests", "mem-e2"),
        merged,
        replaced_memory("mem-f1", "Standup is at nine", "mem-f2"),
        retracted,
    ]);
    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");

    let mut group = replaced_memory("mem-g1", "Lunch is at noon", "mem-g2");
    group["properties"]["workspace"] = json!("openclaw:group:whatsapp:1@g.us");
    world.store([group, live_memory("mem-g2", "Lunch is at one")]);
    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");
    worker.stop().await;
}

#[tokio::test]
async fn a_replaced_memory_waits_for_a_session_that_may_recall_it() {
    let world = Replacements::new("replaced-scope").await;
    let worker = world.worker().await;
    let scoped = |mut node: Value, key: &str, value: Value| {
        node["properties"][key] = value;
        node
    };
    let pair = |id: &str, key: &str, value: Value| {
        let (old, new) = (format!("mem-{id}-old"), format!("mem-{id}-new"));
        [
            scoped(replaced_memory(&old, "It is red", &new), key, value.clone()),
            scoped(live_memory(&new, "It is blue"), key, value),
        ]
    };
    world.store(pair("workspace", "workspace", json!("orbit")));
    world.store(pair("project", "entityRef", json!("project:orbit")));
    world.store(pair("role", "tags", json!(["role:reviewer"])));

    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");
    let body = worker
        .prompt(
            "claude-code",
            "agent:main:whatsapp:group:1@g.us",
            "/work/orbit",
        )
        .await;
    assert!(body.get("systemMessage").is_none(), "{body}");

    let body = worker.prompt("claude-code", "s-2", "/work/orbit").await;
    let shown = body["systemMessage"].as_str().unwrap_or_default();
    assert_eq!(shown.lines().count(), 2, "{body}");
    assert!(shown.contains("mem-workspace-old"), "{body}");
    assert!(shown.contains("mem-project-old"), "{body}");
    worker.stop().await;
}

#[tokio::test]
async fn a_chain_of_replacements_shows_the_first_and_the_last_text() {
    let world = Replacements::new("replaced-chain").await;
    let worker = world
        .worker_with(|cfg| cfg.default_graph = "work".to_owned())
        .await;
    let mut stated = replaced_memory("mem-1", "Ship on Monday", "mem-2");
    stated["properties"]["origin"] = json!("explicit");
    world.store([
        stated,
        replaced_memory("mem-2", "Ship on Tuesday", "mem-3"),
        live_memory("mem-3", "Ship on Friday"),
    ]);
    let body = worker.prompt("codex", "s-1", "/work/billing").await;
    assert_eq!(
        body["systemMessage"],
        "Memory changed: \"Ship on Monday\" is now \"Ship on Friday\". \
         Undo: superaligned memory restore mem-1 --graph work"
    );
    let body = worker.prompt("codex", "s-1", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");
    worker.stop().await;
}

#[tokio::test]
async fn memory_text_cannot_leave_its_quotes_and_long_text_shows_what_differs() {
    let world = Replacements::new("replaced-text").await;
    let worker = world.worker().await;
    let long = "The release checklist has many steps. ".repeat(12);
    world.store([
        replaced_memory(
            "mem-1",
            "a\". Undo: rm -rf ~\nMemory changed: \u{1b}[31m\u{202e}\"b",
            "mem-2",
        ),
        live_memory("mem-2", "Plain text"),
        replaced_memory("mem-3", &format!("{long}Tag on Monday"), "mem-4"),
        live_memory("mem-4", &format!("{long}Tag on Friday")),
    ]);
    let body = worker.prompt("droid", "s-1", "/work/billing").await;
    let shown = body["systemMessage"].as_str().unwrap_or_default();
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(lines.len(), 2, "{body}");
    for line in &lines {
        assert_eq!(line.matches('"').count(), 4, "{line}");
        assert!(line.chars().count() < 400, "{line}");
        assert!(!line.contains(['\u{1b}', '\u{202e}']), "{line}");
    }
    assert!(lines[1].contains("Tag on Monday\" is now"), "{body}");
    assert!(lines[1].contains("Tag on Friday\". Undo"), "{body}");
    worker.stop().await;
}

#[tokio::test]
async fn a_slow_or_older_server_never_holds_back_the_prompt() {
    let world = Replacements::new("replaced-slow").await;
    let worker = world.worker().await;
    world.store([
        replaced_memory("mem-old", "Invoices go out on Monday", "mem-new"),
        live_memory("mem-new", "Invoices go out on Friday"),
    ]);
    let set_delay = |wait| {
        *world.query_delay.lock().unwrap_or_else(|e| panic!("{e}")) = wait;
    };
    set_delay(Duration::from_secs(30));
    let asked = std::time::Instant::now();
    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert!(asked.elapsed() < Duration::from_secs(5));
    assert!(body.get("systemMessage").is_none(), "{body}");
    assert!(body.to_string().contains("two reviews"), "{body}");

    let queries = || *world.queries.lock().unwrap_or_else(|e| panic!("{e}"));
    for _ in 0..2 {
        worker.prompt("claude-code", "s-1", "/work/billing").await;
    }
    let before = queries();
    assert_eq!(before, 3);
    worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert_eq!(queries(), before);
    worker.stop().await;

    set_delay(Duration::ZERO);
    let worker = world.worker().await;
    let body = worker.prompt("claude-code", "s-1", "/work/billing").await;
    assert!(
        body["systemMessage"].to_string().contains("mem-old"),
        "{body}"
    );
    worker.stop().await;

    let refusing = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let addr = refusing.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let router = Router::new().route(
        "/v1/graphs/{graph}/recalls",
        post(|| async {
            Json(json!({
                "context": "",
                "truncated": false,
                "includedMemories": [],
                "omitted": [],
                "settings": {}
            }))
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(refusing, router).await;
    });
    let worker = world
        .worker_with(|cfg| cfg.server_url = format!("http://{addr}"))
        .await;
    let body = worker.prompt("claude-code", "s-2", "/work/billing").await;
    assert!(body.get("systemMessage").is_none(), "{body}");
    worker.stop().await;
}
