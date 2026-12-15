#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aclp::events::{ClientInfo, InputSubmittedParams, SoftwareRef};
use aclp::{Client, ClientOptions};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::Worker;
use superaligned_worker::agent::{prompt_for_extraction, prompt_for_learning};
use superaligned_worker::buffer::{SPOOL, Turn};
use superaligned_worker::config::{
    CuratorConfig, DEFAULT_GRAPH, DEFAULT_INJECT_MAX_ITEMS, DEFAULT_INJECT_MAX_TOKENS,
    DEFAULT_LISTEN_ADDRESS, InferenceProvider, LearningConfig, ParseOutcome, WorkerConfig,
    parse_args,
};
use superaligned_worker::hook::context_schema;
use superaligned_worker::mcp::TOOLS;
use superaligned_worker::playbooks::{
    CompositeOntology, parse_composite_ontology, render_composite_prompt_section,
};
use superaligned_worker::telemetry::WorkerTelemetryConfig;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

fn tmp_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "superaligned-worker-pb-{tag}-{}",
        uuid::Uuid::new_v4().simple()
    ))
}

fn default_ontology_json() -> Value {
    json!({
        "name": "default",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true, "extract": true },
            { "name": "procedure", "kind": "category", "extract": true },
            {
                "name": "playbook",
                "description": "A structured multi-step operational playbook",
                "role": "composite",
                "extract": true,
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "intent", "value_type": "string", "required": false },
                    { "name": "workspace", "value_type": "string", "required": false },
                    { "name": "lifecycle", "value_type": "string", "required": false }
                ]
            },
            {
                "name": "step",
                "description": "A single ordered step within a playbook",
                "role": "composite_item",
                "extract": true,
                "properties": [
                    { "name": "title", "value_type": "string", "required": true },
                    { "name": "action", "value_type": "string", "required": true },
                    { "name": "verify", "value_type": "string", "required": false },
                    { "name": "on_failure", "value_type": "string", "required": false },
                    { "name": "order", "value_type": "integer", "required": false }
                ]
            }
        ],
        "edge_types": [
            { "name": "starts_at", "role": "entry", "domain": ["playbook"], "range": ["step"] },
            { "name": "next", "role": "sequence", "domain": ["step"], "range": ["step"] },
            { "name": "guarded_by", "role": "guard" },
            { "name": "on_failure", "role": "recovery" },
            { "name": "depends_on", "role": "dependency" }
        ]
    })
}

fn custom_ontology_json() -> Value {
    json!({
        "name": "ops_custom",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            {
                "name": "runbook",
                "role": "composite",
                "extract": true,
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "intent", "value_type": "string", "required": false },
                    { "name": "severity", "value_type": "string", "required": true }
                ]
            },
            {
                "name": "stage",
                "role": "composite_item",
                "extract": true,
                "properties": [
                    { "name": "title", "value_type": "string", "required": true },
                    { "name": "action", "value_type": "string", "required": true },
                    { "name": "timeout_sec", "value_type": "integer", "required": false }
                ]
            }
        ],
        "edge_types": [
            { "name": "first_stage", "role": "entry", "domain": ["runbook"], "range": ["stage"] },
            { "name": "then", "role": "sequence", "domain": ["stage"], "range": ["stage"] },
            { "name": "requires", "role": "dependency" },
            { "name": "blocked_by", "role": "guard" }
        ]
    })
}

fn disabled_extract_ontology_json() -> Value {
    json!({
        "name": "no_extract_pb",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            {
                "name": "playbook",
                "role": "composite",
                "extract": false,
                "properties": [{ "name": "name", "value_type": "string", "required": true }]
            },
            {
                "name": "step",
                "role": "composite_item",
                "extract": true,
                "properties": [{ "name": "title", "value_type": "string", "required": true }]
            }
        ],
        "edge_types": [
            { "name": "starts_at", "role": "entry" }
        ]
    })
}

#[test]
fn default_ontology_renders_playbook_composite_prompt_with_upsert_and_report_rules() {
    let spec = parse_composite_ontology(&default_ontology_json())
        .unwrap_or_else(|| panic!("expected default composite spec"));
    let prompt = prompt_for_extraction(&LearningConfig::default(), Some(&spec));
    for expected in [
        "playbook",
        "step",
        "starts_at",
        "next",
        "guarded_by",
        "on_failure",
        "depends_on",
        "Keep 1-liners flat",
        "Upsert in place",
        "playbook_report",
        "outcome=\"succeeded\"",
        "outcome=\"failed\"",
        "failed_step_id",
        "guard_content",
        "recovery",
    ] {
        assert!(
            prompt.contains(expected),
            "missing {expected:?} in:\n{prompt}"
        );
    }
}

#[test]
fn custom_ontology_dynamically_substitutes_types_edges_and_custom_properties() {
    let spec = parse_composite_ontology(&custom_ontology_json())
        .unwrap_or_else(|| panic!("expected custom composite spec"));
    let section = render_composite_prompt_section(&spec);
    for expected in [
        "runbook",
        "stage",
        "first_stage",
        "then",
        "requires",
        "blocked_by",
        "severity:string",
        "timeout_sec:integer",
        "playbook_report",
    ] {
        assert!(
            section.contains(expected),
            "missing custom token {expected:?} in:\n{section}"
        );
    }
    for default_only in ["starts_at", "guarded_by", "depends_on", "on_failure"] {
        assert!(
            !section.contains(default_only),
            "unexpected hardcoded default token {default_only:?} in:\n{section}"
        );
    }
}

#[test]
fn disabled_ontology_or_worker_toggle_omits_composite_extraction_section() {
    assert_eq!(
        parse_composite_ontology(&disabled_extract_ontology_json()),
        None
    );
    assert_eq!(
        parse_composite_ontology(&json!({
            "name": "flat",
            "node_types": [{ "name": "fact", "kind": "category", "fallback": true }],
            "edge_types": []
        })),
        None
    );
    assert_eq!(
        parse_composite_ontology(&json!({ "name": "free", "node_types": [], "edge_types": [] })),
        None
    );

    let learning = LearningConfig::default();
    let without_spec = prompt_for_extraction(&learning, None);
    assert_eq!(without_spec, prompt_for_learning(&learning));
    assert!(!without_spec.contains("Structured multi-step workflows"));
    assert!(!without_spec.contains("playbook_report"));

    let disabled_toggle = LearningConfig {
        playbooks: false,
        ..LearningConfig::default()
    };
    let with_disabled_toggle = prompt_for_extraction(
        &disabled_toggle,
        Some(&CompositeOntology::default_composite()),
    );
    assert_eq!(with_disabled_toggle, prompt_for_learning(&disabled_toggle));
    assert!(!with_disabled_toggle.contains("Structured multi-step workflows"));
}

#[test]
fn worker_config_parses_playbook_recall_and_extraction_flags_and_env() {
    let mut env = BTreeMap::new();
    env.insert(
        "SUPERALIGNED_INCLUDE_PLAYBOOKS".to_owned(),
        "false".to_owned(),
    );
    env.insert(
        "SUPERALIGNED_LEARNING_PLAYBOOKS".to_owned(),
        "false".to_owned(),
    );
    let outcome = parse_args(&[], &env).unwrap_or_else(|e| panic!("{e}"));
    let ParseOutcome::Run(cfg) = outcome else {
        panic!("expected Run");
    };
    assert!(!cfg.include_playbooks);
    assert!(!cfg.learning.playbooks);

    let args = vec!["--include-playbooks".to_owned(), "true".to_owned()];
    let overridden = parse_args(&args, &env).unwrap_or_else(|e| panic!("{e}"));
    let ParseOutcome::Run(cfg2) = overridden else {
        panic!("expected Run");
    };
    assert!(cfg2.include_playbooks);
}

#[derive(Clone, Default)]
struct ExtractMock {
    chats: Arc<Mutex<Vec<Value>>>,
    ontology_hits: Arc<Mutex<Vec<String>>>,
}

#[tokio::test]
async fn worker_session_fetches_graph_ontology_caches_and_passes_delivered_playbooks() {
    let mock = ExtractMock::default();
    let router = Router::new()
        .route(
            "/mcp",
            post(|Json(req): Json<Value>| async move {
                let id = req["id"].clone();
                if req["method"].as_str() == Some("tools/list") {
                    let tools: Vec<Value> = TOOLS
                        .iter()
                        .map(|n| {
                            json!({
                                "name": n,
                                "description": n,
                                "inputSchema": {"type": "object"}
                            })
                        })
                        .collect();
                    Json(json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}}))
                } else {
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"content": [{"type": "text", "text": "{}"}], "isError": false}
                    }))
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(
                |State(m): State<ExtractMock>, Json(req): Json<Value>| async move {
                    if let Ok(mut g) = m.chats.lock() {
                        g.push(req);
                    }
                    Json(json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}]}))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/ontology",
            get(
                |State(m): State<ExtractMock>, Path(g): Path<String>| async move {
                    if let Ok(mut h) = m.ontology_hits.lock() {
                        h.push(g.clone());
                    }
                    match g.as_str() {
                        "default" => (StatusCode::OK, Json(default_ontology_json())),
                        "ops" => (StatusCode::OK, Json(custom_ontology_json())),
                        "plain" => (StatusCode::OK, Json(disabled_extract_ontology_json())),
                        _ => (
                            StatusCode::NOT_FOUND,
                            Json(json!({"error": {"message": "not found"}})),
                        ),
                    }
                },
            ),
        )
        .with_state(mock.clone());

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = format!("http://{addr}");

    let dir = tmp_dir("extract");
    let config = WorkerConfig {
        server_url: base_url.clone(),
        token: None,
        provider: InferenceProvider::OpenAi {
            base_url: format!("{base_url}/v1"),
            model: "test-model".to_owned(),
            api_key: None,
        },
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::new(),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_tools: Vec::new(),
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(60),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_instructions: true,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
        telemetry: WorkerTelemetryConfig::default(),
    };

    let worker = Worker::new(&config).unwrap_or_else(|e| panic!("{e}"));
    let turns = vec![Turn {
        id: "t1".to_owned(),
        role: "user".to_owned(),
        content: "Deployed billing migration following the playbook cleanly.".to_owned(),
        at: "2026-12-15T10:00:00Z".to_owned(),
        workspace: Some("billing".to_owned()),
        workspace_path: None,
        agent_id: None,
        harness: Some("cursor".to_owned()),
        is_group: false,
        delivered_playbook_ids: vec!["pb-deploy-1".to_owned()],
    }];

    for graph in ["default", "ops", "ops", "plain", "fallback"] {
        worker
            .session(graph, "s-pb", &turns)
            .await
            .unwrap_or_else(|e| panic!("session on {graph}: {e}"));
    }

    let chats = mock.chats.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(chats.len(), 5);

    let default_sys = chats[0]["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    let default_user = chats[0]["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(default_sys.contains("starts_at"), "{default_sys}");
    assert!(default_sys.contains("guarded_by"), "{default_sys}");
    assert!(default_sys.contains("playbook_report"), "{default_sys}");
    assert!(default_user.contains("agent \"cursor\""), "{default_user}");
    assert!(
        default_user.contains("Delivered playbook ids in this session: [\"pb-deploy-1\"]"),
        "{default_user}"
    );
    let offered_tools: Vec<&str> = chats[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(
        offered_tools.contains(&"playbook_report"),
        "{offered_tools:?}"
    );

    let ops_sys = chats[1]["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(ops_sys.contains("runbook"), "{ops_sys}");
    assert!(ops_sys.contains("stage"), "{ops_sys}");
    assert!(ops_sys.contains("first_stage"), "{ops_sys}");
    assert!(ops_sys.contains("then"), "{ops_sys}");
    assert!(ops_sys.contains("requires"), "{ops_sys}");
    assert!(ops_sys.contains("severity:string"), "{ops_sys}");
    assert!(!ops_sys.contains("starts_at"), "{ops_sys}");
    assert!(!ops_sys.contains("guarded_by"), "{ops_sys}");

    let plain_sys = chats[3]["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(
        !plain_sys.contains("Structured multi-step workflows"),
        "{plain_sys}"
    );
    assert!(!plain_sys.contains("playbook_report"), "{plain_sys}");

    let fallback_sys = chats[4]["messages"][0]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(fallback_sys.contains("starts_at"), "{fallback_sys}");
    assert!(fallback_sys.contains("playbook_report"), "{fallback_sys}");

    let hits = mock
        .ontology_hits
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    assert_eq!(
        hits.iter().filter(|g| g.as_str() == "ops").count(),
        1,
        "expected ops ontology to be cached: {hits:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn live_hooks_stamp_agent_harness_capture_playbook_ids_and_honor_toggle() {
    let recalls: Arc<Mutex<Vec<Value>>> = Arc::default();
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    if let Ok(mut g) = log.lock() {
                        g.push(body.clone());
                    }
                    let include_pb = body
                        .get("includePlaybooks")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let pb_ids = if include_pb {
                        json!(["pb-deploy-1"])
                    } else {
                        json!([])
                    };
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [{"id": "mem-1", "locator": "default/mem-1.md"}],
                        "omitted": [],
                        "playbookIds": pb_ids,
                        "settings": {},
                        "memories": [{
                            "id": "mem-1",
                            "content": "Run migrations inside a maintenance window.",
                            "category": "principle",
                            "workspace": "billing"
                        }]
                    }))
                },
            ),
        )
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(|| async {
                Json(json!({
                    "graph": "default",
                    "enabled": true,
                    "summary": { "total": 1, "active": 1, "stale": 0, "dormant": 0, "totalRuns": 3 },
                    "playbooks": [{
                        "id": "pb-deploy-1",
                        "nodeType": "playbook",
                        "name": "Deploy Billing",
                        "intent": "Ship billing database migrations safely",
                        "workspace": "billing",
                        "lifecycle": "active",
                        "successCount": 3,
                        "failureCount": 0,
                        "agents": ["cursor"],
                        "dependencies": [],
                        "customProperties": {},
                        "steps": [{
                            "id": "step-1",
                            "nodeType": "step",
                            "order": 1,
                            "title": "Backup DB",
                            "action": "pg_dump billing_prod > backup.dump",
                            "verify": "ls -lh backup.dump",
                            "onFailure": "Abort deploy",
                            "guards": [],
                            "dependencies": [],
                            "customProperties": {}
                        }]
                    }]
                }))
            }),
        )
        .with_state(Arc::clone(&recalls));

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });
    let eng_url = format!("http://{eng_addr}");

    let dir = tmp_dir("hooks-on");
    let worker_cfg = WorkerConfig {
        server_url: eng_url.clone(),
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
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_instructions: false,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
        telemetry: WorkerTelemetryConfig::default(),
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

    let cursor_resp: Value = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/cursor?event=beforeSubmitPrompt"
        ))
        .json(&json!({
            "conversation_id": "s-cursor-1",
            "prompt": "How do I deploy billing migrations safely?",
            "workspace_roots": ["/work/billing"]
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("cursor hook: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("cursor json: {e}"));
    assert_eq!(cursor_resp["continue"], json!(true), "{cursor_resp}");

    let claude_resp: Value = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({
            "session_id": "s-claude-1",
            "prompt": "Deploy billing schema migration now",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude hook: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("claude json: {e}"));
    let claude_str = claude_resp.to_string();
    assert!(
        claude_str.contains("[PLAYBOOK: Deploy Billing | VERIFIED 3× | workspace: billing]"),
        "expected injected playbook block in claude-code hook output: {claude_str}"
    );

    let claude_second: Value = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({
            "session_id": "s-claude-1",
            "prompt": "Verify the billing migration backup command again",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude hook 2: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("claude json 2: {e}"));
    assert!(
        !claude_second
            .to_string()
            .contains("[PLAYBOOK: Deploy Billing"),
        "expected session dedup to skip repeating playbook: {claude_second}"
    );

    let aclp_client = Client::new(
        ClientOptions::new(format!("http://{aclp_addr}/aclp")).client(ClientInfo {
            name: "codex".to_owned(),
            version: Some("1.0.0".to_owned()),
            harness: Some(SoftwareRef {
                name: "codex".to_owned(),
                version: Some("1.0.0".to_owned()),
            }),
        }),
    )
    .unwrap_or_else(|e| panic!("aclp client: {e}"));
    let schema = context_schema().unwrap_or_else(|e| panic!("{e}"));
    let input: InputSubmittedParams = serde_json::from_value(json!({
        "sessionId": "s-codex-1",
        "content": [{"type": "text", "text": "Deploy billing schema migration cleanly"}],
        "structuredContent": {"cwd": "/work/billing", "repo": "billing"}
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let aclp_reply = aclp_client
        .request(&input, &schema)
        .await
        .unwrap_or_else(|e| panic!("aclp req: {e}"));
    assert!(
        aclp_reply
            .context
            .iter()
            .any(|item| item.id.as_deref() == Some("pb-deploy-1")),
        "expected playbook context item via ACLP: {:?}",
        aclp_reply.context
    );

    let cursor_aclp_client = Client::new(
        ClientOptions::new(format!("http://{aclp_addr}/aclp")).client(ClientInfo {
            name: "cursor".to_owned(),
            version: Some("1.0.0".to_owned()),
            harness: Some(SoftwareRef {
                name: "cursor".to_owned(),
                version: Some("1.0.0".to_owned()),
            }),
        }),
    )
    .unwrap_or_else(|e| panic!("cursor aclp client: {e}"));
    let cursor_aclp_input: InputSubmittedParams = serde_json::from_value(json!({
        "sessionId": "s-cursor-aclp-1",
        "content": [{"type": "text", "text": "Deploy billing schema migration from cursor rpc"}],
        "structuredContent": {"cwd": "/work/billing", "repo": "billing"}
    }))
    .unwrap_or_else(|e| panic!("{e}"));
    let cursor_aclp_reply = cursor_aclp_client
        .request(&cursor_aclp_input, &schema)
        .await
        .unwrap_or_else(|e| panic!("cursor aclp req: {e}"));
    assert!(
        cursor_aclp_reply.context.is_empty(),
        "observe-only cursor ACLP RPC must not inject context: {:?}",
        cursor_aclp_reply.context
    );

    let captured = recalls.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(captured.len(), 3, "{captured:?}");
    assert_eq!(captured[0]["agent"], json!("claude-code"));
    assert_eq!(captured[1]["agent"], json!("claude-code"));
    assert_eq!(captured[2]["agent"], json!("codex"));
    assert!(
        !captured.iter().any(|r| r["agent"] == json!("cursor")),
        "observe-only cursor hook must not trigger recall: {captured:?}"
    );

    let spool = std::fs::read_to_string(dir.join(SPOOL)).unwrap_or_default();
    assert!(
        spool.contains("\"delivered_playbook_ids\":[\"pb-deploy-1\"]"),
        "expected delivered_playbook_ids persisted in spool: {spool}"
    );
    assert!(spool.contains("\"harness\":\"cursor\""), "{spool}");
    assert!(spool.contains("\"harness\":\"claude-code\""), "{spool}");
    assert!(spool.contains("\"harness\":\"codex\""), "{spool}");

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);

    let dir_off = tmp_dir("hooks-off");
    let cfg_off = WorkerConfig {
        server_url: eng_url,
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
        state_dir: dir_off.clone(),
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_instructions: false,
        strict_workspace: true,
        include_playbooks: false,
        min_relevance: None,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
        telemetry: WorkerTelemetryConfig::default(),
    };
    let l2 = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp 2: {e}"));
    let addr2 = l2.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop2_tx, stop2_rx) = oneshot::channel::<()>();
    let t2 = tokio::spawn(superaligned_worker::serve(cfg_off, l2, async {
        let _ = stop2_rx.await;
    }));

    let _ = http
        .post(format!(
            "http://{addr2}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({
            "session_id": "s-claude-off",
            "prompt": "Deploy billing schema migration with playbooks disabled",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude off hook: {e}"));

    let captured_all = recalls.lock().map(|g| g.clone()).unwrap_or_default();
    let last = captured_all
        .last()
        .unwrap_or_else(|| panic!("missing recall"));
    assert_eq!(last["agent"], json!("claude-code"));
    assert_eq!(last["includePlaybooks"], json!(false));

    let _ = stop2_tx.send(());
    let _ = t2.await;
    let _ = std::fs::remove_dir_all(&dir_off);
}

#[tokio::test]
async fn live_hooks_consume_inline_recalled_playbooks_without_extra_http_call() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let list_calls = Arc::new(AtomicUsize::new(0));
    let list_calls_route = Arc::clone(&list_calls);
    let inline_block = "[PLAYBOOK: Inline Deploy | STALE | workspace: billing]\n⚠ Env changed — verify before running\n1. Verify Env: echo ok";
    let inline_block_route = inline_block.to_owned();

    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(move |Json(_body): Json<Value>| {
                let block = inline_block_route.clone();
                async move {
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [{"id": "mem-1", "locator": "default/mem-1.md"}],
                        "omitted": [],
                        "playbookIds": ["pb-inline-1"],
                        "settings": {},
                        "memories": [{
                            "id": "mem-1",
                            "content": "Run migrations inside a maintenance window.",
                            "category": "principle",
                            "workspace": "billing"
                        }],
                        "playbooks": [{
                            "id": "pb-inline-1",
                            "nodeType": "playbook",
                            "name": "Inline Deploy",
                            "lifecycle": "stale",
                            "staleReason": "Env changed",
                            "context": block
                        }]
                    }))
                }
            }),
        )
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(move || {
                let counter = Arc::clone(&list_calls_route);
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "graph": "default",
                        "enabled": true,
                        "summary": { "total": 0, "active": 0, "stale": 0, "dormant": 0, "totalRuns": 0 },
                        "playbooks": []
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
    let eng_url = format!("http://{eng_addr}");

    let dir = tmp_dir("hooks-inline");
    let worker_cfg = WorkerConfig {
        server_url: eng_url,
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
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_instructions: false,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
        telemetry: WorkerTelemetryConfig::default(),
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

    let claude_resp: Value = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({
            "session_id": "s-inline-1",
            "prompt": "Deploy billing schema migration now",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("claude hook: {e}"))
        .json()
        .await
        .unwrap_or_else(|e| panic!("claude json: {e}"));
    let claude_str = claude_resp.to_string();
    assert!(
        claude_str.contains("[PLAYBOOK: Inline Deploy | STALE | workspace: billing]"),
        "expected inline playbook injected: {claude_str}"
    );
    assert!(
        claude_str.contains("⚠ Env changed — verify before running"),
        "expected stale warning injected: {claude_str}"
    );
    assert_eq!(
        list_calls.load(Ordering::SeqCst),
        0,
        "worker must not call GET /playbooks when recall returns inline playbooks"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn default_600_token_budget_injects_complete_four_step_playbook_first_across_hooks() {
    let four_step_block = [
        "[PLAYBOOK: Reinstall Local Superaligned Binaries on macOS | VERIFIED 3× | workspace: superaligned]",
        "Intent: Rebuild, codesign, and restart local superaligned binaries cleanly on macOS Apple Silicon",
        "1. Build Release Workspace And Worker: cargo build --release --locked --bin superaligned --bin superaligned-engine && cargo build --release --manifest-path workers/default/Cargo.toml",
        "   verify: ls -lh target/release/superaligned* workers/default/target/release/superaligned-worker",
        "   on_failure: Run cargo check --workspace --locked to fix compile errors first",
        "2. Stop Launchd Services: launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/ai.superaligned.*.plist",
        "   verify: pgrep -fl superaligned || true",
        "   on_failure: Wait 2s and verify ports 7433 and 7434 are closed via lsof",
        "3. Install And Codesign Binaries: install -m 755 target/release/superaligned target/release/superaligned-engine workers/default/target/release/superaligned-worker ~/.local/bin/ && codesign --force --sign - ~/.local/bin/superaligned*",
        "   verify: codesign --verify ~/.local/bin/superaligned-worker && superaligned --version",
        "   guard: Never skip ad-hoc codesign on macOS Apple Silicon after overwriting local binaries or launchd sends SIGKILL.",
        "   on_failure: Remove stale ~/.local/bin/superaligned* files first then re-copy and re-sign",
        "4. Bootstrap Services And Verify Health: launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/ai.superaligned.engine.plist ~/Library/LaunchAgents/ai.superaligned.worker.plist",
        "   verify: curl -sf http://127.0.0.1:7433/v1/health && curl -sf http://127.0.0.1:7434/healthz",
        "   on_failure: Inspect ~/Library/Logs/superaligned-worker.err.log for startup errors",
    ]
    .join("\n");
    assert!(
        four_step_block.chars().count() >= 1_600 && four_step_block.chars().count() <= 1_900,
        "unexpected realistic block size: {} chars",
        four_step_block.chars().count()
    );

    let recall_bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
    let block_route = four_step_block.clone();
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                move |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| {
                    let block = block_route.clone();
                    async move {
                        if let Ok(mut g) = log.lock() {
                            g.push(body);
                        }
                        Json(json!({
                            "context": "",
                            "truncated": false,
                            "includedMemories": [{"id": "mem-port", "locator": "default/mem-port.md"}],
                            "omitted": [],
                            "playbookIds": ["pb-mac-reinstall"],
                            "settings": {},
                            "memories": [
                                {
                                    "id": "mem-port",
                                    "content": "Local engine uses port 7433 and worker uses port 7434.",
                                    "category": "fact",
                                    "workspace": "superaligned"
                                },
                                {
                                    "id": "mem-huge-overflow",
                                    "content": "X".repeat(1200),
                                    "category": "procedure",
                                    "workspace": "superaligned"
                                }
                            ],
                            "playbooks": [{
                                "id": "pb-mac-reinstall",
                                "nodeType": "playbook",
                                "name": "Reinstall Local Superaligned Binaries on macOS",
                                "lifecycle": "active",
                                "context": block
                            }]
                        }))
                    }
                },
            ),
        )
        .with_state(Arc::clone(&recall_bodies));

    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("hooks-default-600");
    let worker_cfg = WorkerConfig {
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
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(600),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_instructions: false,
        strict_workspace: true,
        include_playbooks: true,
        min_relevance: None,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
        telemetry: WorkerTelemetryConfig::default(),
    };
    assert_eq!(worker_cfg.inject_max_tokens, 600);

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

    let cases = [
        (
            "claude-code",
            "UserPromptSubmit",
            json!({
                "session_id": "s-cc-600",
                "prompt": "Reinstall local superaligned binaries on macOS",
                "cwd": "/work/superaligned"
            }),
            "/hookSpecificOutput/additionalContext",
        ),
        (
            "codex",
            "UserPromptSubmit",
            json!({
                "session_id": "s-cx-600",
                "prompt": "Reinstall local superaligned binaries on macOS",
                "cwd": "/work/superaligned"
            }),
            "/hookSpecificOutput/additionalContext",
        ),
        (
            "antigravity",
            "PreInvocation",
            json!({
                "conversationId": "s-ag-600",
                "lastUserInput": "Reinstall local superaligned binaries on macOS",
                "cwd": "/work/superaligned"
            }),
            "/injectSteps/0/systemMessage/systemMessage",
        ),
    ];

    for (harness, event, payload, pointer) in cases {
        let resp: Value = http
            .post(format!(
                "http://{aclp_addr}/aclp/hooks/{harness}?event={event}"
            ))
            .json(&payload)
            .send()
            .await
            .unwrap_or_else(|e| panic!("{harness} hook: {e}"))
            .json()
            .await
            .unwrap_or_else(|e| panic!("{harness} json: {e}"));
        let injected = resp
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{harness} missing context at {pointer}: {resp}"));
        let pb_pos = injected.find(&four_step_block).unwrap_or_else(|| {
            panic!("{harness} dropped or truncated 4-step playbook:\n{injected}")
        });
        let mem_pos = injected
            .find("Local engine uses port 7433")
            .unwrap_or_else(|| {
                panic!("{harness} missing flat memory alongside playbook:\n{injected}")
            });
        assert!(
            pb_pos < mem_pos,
            "{harness} must inject playbook before flat memory:\n{injected}"
        );
        assert!(
            !injected.contains("XXXXXXXX"),
            "{harness} must drop overflowing flat memory beyond 600-token budget:\n{injected}"
        );
    }

    let logged = recall_bodies.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(logged.len(), 3, "{logged:?}");
    for body in &logged {
        assert_eq!(body["budgetTokens"], json!(600), "{body}");
    }

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
