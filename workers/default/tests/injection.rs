#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{
    CuratorConfig, DEFAULT_GRAPH, DEFAULT_INJECT_MAX_ITEMS, DEFAULT_INJECT_MAX_TOKENS,
    DEFAULT_LISTEN_ADDRESS, InferenceProvider, LearningConfig, WorkerConfig,
};
use superaligned_worker::hook::ContextItem;
use superaligned_worker::injection::{DropReason, Injection, ItemKind, in_holdout, pack_tracked};
use superaligned_worker::telemetry::WorkerTelemetryConfig;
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
        token: None,
        provider: InferenceProvider::Passthrough,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::new(),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_tools: Vec::new(),
        state_dir: dir.to_path_buf(),
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        session_instructions: false,
        playbook_index: false,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        holdout_rate: 0.0,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
        telemetry: WorkerTelemetryConfig::default(),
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
    assert_eq!(inj.targets(), vec!["pb-1", "mem-1", "mem-2"]);
    let payload = Value::Object(inj.payload("UserPromptSubmit").into_iter().collect());
    assert_eq!(payload["hookEvent"], "UserPromptSubmit");
    assert_eq!(payload["tokensInjected"], json!(inj.tokens()));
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
