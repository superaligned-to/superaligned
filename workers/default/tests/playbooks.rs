#![forbid(unsafe_code)]

#[cfg(unix)]
mod fake;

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
use superaligned_worker::agent::{PROMPT, prompt_for_extraction, prompt_for_learning};
use superaligned_worker::buffer::{SPOOL, Turn};
#[cfg(unix)]
use superaligned_worker::config::HarnessKind;
use superaligned_worker::config::{
    CuratorConfig, DEFAULT_GRAPH, DEFAULT_INJECT_MAX_ITEMS, DEFAULT_INJECT_MAX_TOKENS,
    DEFAULT_LISTEN_ADDRESS, InferenceProvider, LearningConfig, ParseOutcome, WorkerConfig,
    parse_args,
};
use superaligned_worker::hook::{context_schema, is_noisy_shell_command_with_context};
use superaligned_worker::mcp::{REQUIRED_TOOLS, TOOLS};
use superaligned_worker::playbooks::{
    CompositeOntology, PLAYBOOK_INDEX_MAX_DECISIONS, PLAYBOOK_INDEX_MAX_TOKENS,
    pack_playbook_items, parse_composite_ontology, render_composite_prompt_section,
    render_playbook_block_from_view, render_playbook_index, render_playbook_index_with_ids,
};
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
    assert!(
        section.contains("a runbook without a stage is refused"),
        "{section}"
    );
    for default_only in ["starts_at", "guarded_by", "depends_on", "on_failure"] {
        assert!(
            !section.contains(default_only),
            "unexpected hardcoded default token {default_only:?} in:\n{section}"
        );
    }
}

#[test]
fn the_prompt_changes_a_playbook_and_a_step_without_losing_what_is_left_out() {
    let section = |ontology: Value| {
        let spec = parse_composite_ontology(&ontology).unwrap_or_else(|| panic!("composite spec"));
        render_composite_prompt_section(&spec)
    };
    let step = "To change a step, get it and send set_node with its id and all its properties: set_node removes what is left out, and add_node makes another step.";
    let whole =
        "do not create a duplicate: get it and send set_node with its id and all its properties.";

    let mut keyed = default_ontology_json();
    keyed["node_types"][2]["upsert_by"] = json!(["name", "workspace"]);
    let text = section(keyed);
    assert!(
        text.contains("do not create a duplicate: send add_node with exactly its name and workspace and only the properties that change, which keeps the rest, and add a starts_at edge only to replace all its step nodes."),
        "{text}"
    );
    assert!(text.contains(step), "{text}");
    assert!(!text.contains("patch it with set_node"), "{text}");

    let text = section(default_ontology_json());
    assert!(text.contains(whole) && text.contains(step), "{text}");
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
        token: aclp_hooks::cloud::Bearer::None,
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
        capture_subagents: false,
        capture_tools: Vec::new(),
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(60),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        pretool_max_injections: superaligned_worker::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
        session_instructions: true,
        session_rules: true,
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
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
        delivered_playbook_summaries: Vec::new(),
        cloud: false,
        batch: None,
        space: None,
        retries: 0,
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
    assert!(
        default_user.contains(
            "Every report, whether succeeded, recovered, or failed, needs the session agent and session_key \"s-pb\"."
        ),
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
        "expected ops schema to be cached: {hits:?}"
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
        state_dir: dir.clone(),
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
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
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
        state_dir: dir_off.clone(),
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
        strict_workspace: true,
        include_playbooks: false,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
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
        state_dir: dir.clone(),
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
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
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
                                    "content": "X".repeat(2600),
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
        state_dir: dir.clone(),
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
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
    };
    assert_eq!(worker_cfg.inject_max_tokens, 300);
    assert_eq!(worker_cfg.inject_playbook_max_tokens, 600);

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
        assert_eq!(body["budgetTokens"], json!(900), "{body}");
    }

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

fn five_step_block(name: &str, action_pad: usize) -> String {
    let mut lines = vec![
        format!("[PLAYBOOK: {name} | VERIFIED 2× | workspace: platform]"),
        "Intent: Roll a database schema migration to production without downtime".to_owned(),
        "   guard: Never run destructive migrations without a fresh verified backup.".to_owned(),
    ];
    let titles = [
        "Snapshot Database",
        "Dry Run Migration",
        "Apply Migration",
        "Verify Schema Version",
        "Announce Completion",
    ];
    for (idx, title) in titles.iter().enumerate() {
        let n = idx + 1;
        lines.push(format!(
            "{n}. {title}: run ./scripts/migrate-step-{n}.sh --env production --confirm {}",
            "p".repeat(action_pad)
        ));
        lines.push(format!("   verify: ./scripts/check-step-{n}.sh exits 0"));
        lines.push(format!(
            "   guard: Step {n} must stay inside the maintenance window."
        ));
        lines.push(format!(
            "   on_failure: Roll back with ./scripts/rollback-step-{n}.sh"
        ));
    }
    lines.join("\n")
}

#[tokio::test]
async fn own_playbook_budget_delivers_five_step_guarded_playbook_compacts_oversize_and_dedups_repeats()
 {
    let full_block = five_step_block("Production Schema Migration", 60);
    let huge_block = five_step_block("Huge Schema Migration", 700);
    let full_tokens = full_block.chars().count().div_ceil(4);
    assert!(
        (400..=600).contains(&full_tokens),
        "five-step block should need most of a 600-token budget: {full_tokens}"
    );
    assert!(huge_block.chars().count().div_ceil(4) > 1_200);

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::default();
    let route_calls = Arc::clone(&calls);
    let (full_route, huge_route) = (full_block.clone(), huge_block.clone());
    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                move |State(log): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| {
                    let n = route_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let huge = body["prompt"].as_str().unwrap_or_default().contains("huge");
                    let (pb_id, block) = if huge {
                        ("pb-huge", huge_route.clone())
                    } else {
                        ("pb-migrate", full_route.clone())
                    };
                    let mem_a = if n >= 1 {
                        "Production migrations run from the ops bastion host (updated)."
                    } else {
                        "Production migrations run from the ops bastion host."
                    };
                    async move {
                        if let Ok(mut g) = log.lock() {
                            g.push(body);
                        }
                        Json(json!({
                            "context": "",
                            "truncated": false,
                            "includedMemories": [],
                            "omitted": [],
                            "playbookIds": [pb_id],
                            "settings": {},
                            "memories": [
                                {"id": "mem-a", "content": mem_a, "category": "fact"},
                                {"id": "mem-b", "content": format!("Schema owners review {}", "r".repeat(900)), "category": "fact"},
                                {"id": "mem-c", "content": format!("Migration windows {}", "w".repeat(900)), "category": "fact"}
                            ],
                            "playbooks": [{
                                "id": pb_id,
                                "nodeType": "playbook",
                                "name": pb_id,
                                "lifecycle": "active",
                                "context": block
                            }]
                        }))
                    }
                },
            ),
        )
        .with_state(Arc::clone(&bodies));
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });

    let dir = tmp_dir("own-pb-budget");
    let worker_cfg = WorkerConfig {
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
        state_dir: dir.clone(),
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
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: true,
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
    let submit = |session: &'static str, prompt: &'static str| {
        let http = http.clone();
        async move {
            let resp: Value = http
                .post(format!(
                    "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
                ))
                .json(&json!({"session_id": session, "prompt": prompt, "cwd": "/work/platform"}))
                .send()
                .await
                .unwrap_or_else(|e| panic!("hook: {e}"))
                .json()
                .await
                .unwrap_or_else(|e| panic!("json: {e}"));
            resp.pointer("/hookSpecificOutput/additionalContext")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        }
    };

    let first = submit("s-own", "Roll the production schema migration safely").await;
    assert!(
        first.contains(&full_block),
        "five-step guarded playbook must be delivered in full:\n{first}"
    );
    assert!(first.contains("bastion host."), "{first}");
    assert!(
        first.contains("Schema owners review"),
        "flat memories keep their own budget next to the playbook:\n{first}"
    );

    let second = submit("s-own", "Continue the production schema migration rollout").await;
    assert!(
        !second.contains("[PLAYBOOK:") && !second.contains("Schema owners review"),
        "unchanged playbook and memories must not repeat in the session:\n{second}"
    );
    assert!(
        second.contains("bastion host (updated)."),
        "changed memory content must be re-injected:\n{second}"
    );

    let other = submit("s-other", "Roll the production schema migration safely").await;
    assert!(other.contains(&full_block), "{other}");

    let huge = submit("s-huge", "Run the huge production schema migration").await;
    assert!(
        huge.contains("[PLAYBOOK: Huge Schema Migration"),
        "oversize playbook must be compacted, not dropped:\n{huge}"
    );
    for title in [
        "1. Snapshot Database",
        "2. Dry Run Migration",
        "3. Apply Migration",
        "4. Verify Schema Version",
        "5. Announce Completion",
    ] {
        assert!(huge.contains(title), "missing {title}:\n{huge}");
    }
    assert!(
        huge.contains("`superaligned playbook show pb-huge`"),
        "{huge}"
    );
    assert!(!huge.contains("migrate-step-1.sh"), "{huge}");

    let logged = bodies.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        logged.iter().all(|b| b["budgetTokens"] == json!(900)),
        "{logged:?}"
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mcp_tools_add_emit_event_while_keeping_six_required_tools() {
    assert!(TOOLS.contains(&"emit_event"));
    assert!(TOOLS.contains(&"playbook_report"));
    assert_eq!(
        REQUIRED_TOOLS,
        [
            &["schema_get", "ontology_get"][..],
            &["search"],
            &["list"],
            &["get"],
            &["neighbors"],
            &["batch"]
        ]
    );
}

#[test]
fn agent_prompts_allow_composite_nodes_and_specify_sources_and_subject_schemas() {
    assert!(
        !PROMPT.contains("only for entity nodes"),
        "PROMPT must allow structured/composite node types: {PROMPT}"
    );
    assert!(
        PROMPT.contains("entity nodes and declared structured/composite node types"),
        "{PROMPT}"
    );
    let learning = prompt_for_learning(&LearningConfig::default());
    assert!(
        learning.contains(r#"sources=[{"kind":"turn","id":"<turn_id>"}]"#),
        "{learning}"
    );
    assert!(
        learning.contains(r#"subject="user"|"agent"|"world""#),
        "{learning}"
    );
}

#[test]
fn kernel_ontology_parses_guidance_upsert_channels_signals_and_generates_valid_batch_snippet() {
    let kernel_doc = json!({
        "name": "ops_kernel",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            { "name": "correction", "kind": "category" },
            {
                "name": "runbook",
                "role": "composite",
                "extract": true,
                "extract_guidance": "Always record the rollback command and target cluster.",
                "upsert_by": ["workspace", "name", "cluster"],
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "cluster", "value_type": "string", "required": true },
                    { "name": "workspace", "value_type": "string", "required": false },
                    { "name": "intent", "value_type": "string", "required": false }
                ]
            },
            {
                "name": "stage",
                "role": "composite_item",
                "extract": true,
                "extract_guidance": "Each stage must specify a concrete verification check.",
                "properties": [
                    { "name": "title", "value_type": "string", "required": true },
                    { "name": "action", "value_type": "string", "required": true },
                    { "name": "order", "value_type": "integer", "required": false }
                ]
            }
        ],
        "edge_types": [
            { "name": "first_stage", "role": "entry", "domain": ["runbook"], "range": ["stage"] },
            { "name": "then", "role": "sequence", "domain": ["stage"], "range": ["stage"] },
            { "name": "blocked_by", "role": "guard" }
        ],
        "channels": [
            {
                "name": "runbooks",
                "mode": "subgraph_chain",
                "root_types": ["runbook"],
                "item_types": ["stage"],
                "entry_edges": ["first_stage"],
                "sequence_edges": ["then"],
                "context_fields": ["cluster"]
            },
            {
                "name": "runbook_alerts",
                "mode": "alerts",
                "root_types": ["runbook"],
                "alert_prop": "stale_reason"
            }
        ],
        "signals": [
            {
                "kind": "runbook.verified",
                "target_types": ["runbook"],
                "ops": [{ "op": "inc", "prop": "success_count", "delta": 1 }]
            },
            {
                "kind": "runbook.recovered",
                "target_types": ["runbook"],
                "ops": [{ "op": "inc", "prop": "failure_count", "delta": 1 }]
            }
        ]
    });

    let spec =
        parse_composite_ontology(&kernel_doc).unwrap_or_else(|| panic!("expected kernel spec"));
    assert_eq!(spec.channels.len(), 2);
    assert_eq!(spec.channels[0].mode, "subgraph_chain");
    assert_eq!(spec.channels[1].mode, "alerts");
    assert_eq!(spec.signals.len(), 2);
    assert_eq!(spec.signals[0].kind, "runbook.verified");
    assert_eq!(
        spec.root_types[0].extract_guidance.as_deref(),
        Some("Always record the rollback command and target cluster.")
    );
    assert_eq!(
        spec.root_types[0].upsert_by,
        vec!["workspace", "name", "cluster"]
    );

    let section = render_composite_prompt_section(&spec);
    for expected in [
        "Always record the rollback command and target cluster.",
        "Each stage must specify a concrete verification check.",
        "upsert_by [workspace, name, cluster]",
        "Upsert keys for runbook: [workspace, name, cluster]",
        "runbooks (mode=subgraph_chain",
        "context_fields=[cluster]",
        "runbook_alerts (mode=alerts",
        r#"list(graph, type="runbook", workspace="<ws>")"#,
        "content: NULL",
        r#"outcome="recovered""#,
        r#"kind="playbook.recovered""#,
        "runbook.verified (targets: runbook)",
        "runbook.recovered (targets: runbook)",
        "emit_event",
    ] {
        assert!(
            section.contains(expected),
            "missing {expected:?} in:\n{section}"
        );
    }

    let snippet_line = section
        .lines()
        .find_map(|l| l.strip_prefix("- Minimal batch example: "))
        .unwrap_or_else(|| panic!("missing minimal batch example in:\n{section}"));
    let parsed_batch: Value = serde_json::from_str(snippet_line)
        .unwrap_or_else(|e| panic!("invalid JSON batch example: {e}\n{snippet_line}"));
    let ops = parsed_batch["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("missing operations in {parsed_batch}"));
    assert_eq!(ops[0]["op"], "add_node");
    assert_eq!(ops[0]["type"], "runbook");
    assert!(ops[0]["properties"].get("name").is_some());
    assert!(ops[0]["properties"].get("cluster").is_some());
    assert!(ops[0]["properties"].get("workspace").is_some());
    assert_eq!(ops[1]["type"], "stage");
    assert_eq!(ops[2]["type"], "stage");
    assert!(
        ops.iter()
            .any(|o| o["op"] == "add_edge" && o["type"] == "first_stage")
    );
    assert!(
        ops.iter()
            .any(|o| o["op"] == "add_edge" && o["type"] == "then")
    );
    assert!(
        ops.iter()
            .any(|o| o["op"] == "add_edge" && o["type"] == "blocked_by")
    );
}

#[test]
fn extract_false_cascades_even_when_channels_and_signals_exist_and_channel_only_ontologies_work() {
    let disabled_with_mechanisms = json!({
        "name": "disabled_composite",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            { "name": "playbook", "role": "composite", "extract": false, "properties": [{"name": "name", "value_type": "string", "required": true}] },
            { "name": "step", "role": "composite_item", "extract": true, "properties": [{"name": "title", "value_type": "string", "required": true}] }
        ],
        "edge_types": [
            { "name": "starts_at", "role": "entry" }
        ],
        "channels": [
            { "name": "playbooks", "mode": "subgraph_chain", "root_types": ["playbook"], "item_types": ["step"], "entry_edges": ["starts_at"] }
        ],
        "signals": [
            { "kind": "playbook.succeeded", "target_types": ["playbook"], "ops": [{"op": "inc", "prop": "success_count"}] }
        ]
    });
    assert_eq!(parse_composite_ontology(&disabled_with_mechanisms), None);

    let channel_only = json!({
        "name": "pinned_and_bag",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            {
                "name": "checklist",
                "extract": true,
                "extract_guidance": "Capture recurring release checklists.",
                "upsert_by": ["workspace", "name"],
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "workspace", "value_type": "string", "required": false },
                    { "name": "surface", "value_type": "string", "required": false }
                ]
            },
            {
                "name": "check_item",
                "extract": true,
                "properties": [
                    { "name": "title", "value_type": "string", "required": true }
                ]
            }
        ],
        "edge_types": [
            { "name": "includes", "domain": ["checklist"], "range": ["check_item"] }
        ],
        "channels": [
            {
                "name": "pinned_guides",
                "mode": "pinned",
                "root_types": ["checklist"],
                "context_fields": ["surface"]
            },
            {
                "name": "check_bags",
                "mode": "subgraph_bag",
                "root_types": ["checklist"],
                "item_types": ["check_item"],
                "entry_edges": ["includes"]
            }
        ],
        "signals": [
            {
                "kind": "checklist.checked",
                "target_types": ["checklist"],
                "ops": [{ "op": "inc", "prop": "check_count" }]
            }
        ]
    });

    let parsed = parse_composite_ontology(&channel_only)
        .unwrap_or_else(|| panic!("expected channel-only spec"));
    assert!(!parsed.has_composite_role);
    assert_eq!(parsed.channels.len(), 2);
    assert_eq!(parsed.channels[0].mode, "pinned");
    assert_eq!(parsed.channels[1].mode, "subgraph_bag");
    let section = render_composite_prompt_section(&parsed);
    assert!(section.contains("checklist"), "{section}");
    assert!(section.contains("check_item"), "{section}");
    assert!(section.contains("mode=pinned"), "{section}");
    assert!(section.contains("mode=subgraph_bag"), "{section}");
    assert!(section.contains("checklist.checked"), "{section}");
    assert!(section.contains("emit_event"), "{section}");
    assert!(!section.contains("playbook_report"), "{section}");
}

#[test]
fn render_playbook_block_from_view_includes_custom_properties_and_deduped_root_guards() {
    let view = json!({
        "id": "rb-1",
        "nodeType": "runbook",
        "name": "Rotate API Keys",
        "intent": "Rotate service credentials without downtime",
        "workspace": "billing",
        "lifecycle": "active",
        "successCount": 2,
        "customProperties": {
            "severity": "p1",
            "cluster": "eu-west-1",
            "empty_ignored": "   "
        },
        "guards": [
            { "id": "g-root-1", "content": "Never rotate primary and replica keys in the same window.", "closed": false },
            { "id": "g-closed", "content": "Old closed guard", "closed": true }
        ],
        "steps": [
            {
                "id": "s-1",
                "title": "Issue Secondary Key",
                "action": "vault write auth/keys/secondary",
                "verify": "vault read auth/keys/secondary",
                "customProperties": {
                    "timeout_sec": 30,
                    "owner": "platform"
                },
                "guards": [
                    { "id": "g-root-1", "content": "Never rotate primary and replica keys in the same window.", "closed": false },
                    { "id": "g-step-1", "content": "Confirm propagation before revoking old key.", "closed": false }
                ],
                "onFailure": "Re-enable previous key immediately"
            }
        ]
    });

    let block =
        render_playbook_block_from_view(&view).unwrap_or_else(|| panic!("expected rendered block"));
    assert!(
        block.starts_with(
            "[RUNBOOK: Rotate API Keys | VERIFIED 2× | workspace: billing | cluster=eu-west-1 | severity=p1]"
        ),
        "{block}"
    );
    assert_eq!(
        block
            .matches("   guard: Never rotate primary and replica keys in the same window.")
            .count(),
        1,
        "root guard must render once and not duplicate on step:\n{block}"
    );
    assert!(!block.contains("Old closed guard"), "{block}");
    assert!(
        block.contains("   owner=platform, timeout_sec=30"),
        "{block}"
    );
    assert!(
        block.contains("   guard: Confirm propagation before revoking old key."),
        "{block}"
    );
    assert!(
        block.contains("   on_failure: Re-enable previous key immediately"),
        "{block}"
    );
}

#[tokio::test]
async fn hooks_preserve_post_tool_failure_errors_and_workflow_build_test_commands() {
    assert!(is_noisy_shell_command_with_context("cargo test", false));
    assert!(!is_noisy_shell_command_with_context("cargo test", true));
    assert!(!is_noisy_shell_command_with_context("pnpm build", true));
    assert!(!is_noisy_shell_command_with_context("pnpm test", true));
    assert!(!is_noisy_shell_command_with_context("npm test", true));
    assert!(!is_noisy_shell_command_with_context(
        "cd /repo && cargo test",
        true
    ));
    assert!(is_noisy_shell_command_with_context("ls -la", true));
    assert!(is_noisy_shell_command_with_context("pwd", true));
    assert!(is_noisy_shell_command_with_context("git status", true));
    assert!(is_noisy_shell_command_with_context("cat .env", true));

    let engine_router = Router::new()
        .route("/v1/health", get(|| async { Json(json!({"ok": true})) }))
        .route(
            "/v1/graphs/{graph}/recalls",
            post(|| async {
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "playbookIds": ["pb-deploy-1"],
                    "settings": {},
                    "memories": []
                }))
            }),
        )
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(|| async {
                Json(json!({
                    "graph": "default",
                    "enabled": true,
                    "summary": { "total": 1, "active": 1, "stale": 0, "dormant": 0, "totalRuns": 1 },
                    "playbooks": [{
                        "id": "pb-deploy-1",
                        "nodeType": "playbook",
                        "name": "Deploy Billing",
                        "intent": "Deploy billing cleanly",
                        "workspace": "billing",
                        "lifecycle": "active",
                        "successCount": 1,
                        "failureCount": 0,
                        "agents": ["claude-code"],
                        "guards": [],
                        "dependencies": [],
                        "customProperties": {},
                        "steps": [{
                            "id": "step-1",
                            "nodeType": "step",
                            "order": 1,
                            "title": "Build Release",
                            "action": "cargo test",
                            "guards": [],
                            "dependencies": [],
                            "customProperties": {}
                        }]
                    }]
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

    let dir = tmp_dir("hooks-failure-steps");
    let worker_cfg = WorkerConfig {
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
        state_dir: dir.clone(),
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
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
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

    let secret_tok = format!("{}{}", "sk-", "failuresecret1234567890xy");
    let long_err = format!(
        "codesign failed with SIGKILL token={secret_tok} {}",
        "detail ".repeat(80)
    );
    let _ = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=PostToolUseFailure"
        ))
        .json(&json!({
            "session_id": "s-fail-workflow",
            "cwd": "/work/billing",
            "tool_name": "Bash",
            "tool_input": { "command": "cargo test --locked" },
            "error": long_err
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("post failure hook: {e}"));

    let _ = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=PostToolUse"
        ))
        .json(&json!({
            "session_id": "s-fail-workflow",
            "cwd": "/work/billing",
            "tool_name": "Bash",
            "tool_input": { "command": "pnpm build" }
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("post build hook: {e}"));

    let _ = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=PostToolUse"
        ))
        .json(&json!({
            "session_id": "s-fail-workflow",
            "cwd": "/work/billing",
            "tool_name": "Bash",
            "tool_input": { "command": "git status" }
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("post git status hook: {e}"));

    let _ = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .json(&json!({
            "session_id": "s-pb-workflow",
            "cwd": "/work/billing",
            "prompt": "Deploy billing cleanly right now"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("pb submit hook: {e}"));

    let _ = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=PostToolUse"
        ))
        .json(&json!({
            "session_id": "s-pb-workflow",
            "cwd": "/work/billing",
            "tool_name": "Bash",
            "tool_input": { "command": "npm test" }
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("pb npm test hook: {e}"));

    let _ = http
        .post(format!(
            "http://{aclp_addr}/aclp/hooks/claude-code?event=PostToolUse"
        ))
        .json(&json!({
            "session_id": "s-pb-workflow",
            "cwd": "/work/billing",
            "tool_name": "Bash",
            "tool_input": { "command": "ls -la" }
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("pb ls hook: {e}"));

    let spool = std::fs::read_to_string(dir.join(SPOOL)).unwrap_or_default();
    assert!(spool.contains("command: cargo test --locked"), "{spool}");
    assert!(spool.contains("status: failure"), "{spool}");
    assert!(
        spool.contains("error: codesign failed with SIGKILL"),
        "{spool}"
    );
    assert!(
        !spool.contains(&secret_tok),
        "error secret must be scrubbed before spooling: {spool}"
    );
    assert!(spool.contains("command: pnpm build"), "{spool}");
    assert!(spool.contains("command: npm test"), "{spool}");
    assert!(!spool.contains("command: git status"), "{spool}");
    assert!(!spool.contains("command: ls -la"), "{spool}");
    assert!(
        spool.contains("pb-deploy-1 (Deploy Billing | steps: 1:step-1=Build Release)"),
        "expected delivered playbook step map in spool: {spool}"
    );

    let fail_err_line = spool
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["session"] == "s-fail-workflow")
        .filter_map(|v| v["content"].as_str().map(str::to_owned))
        .find_map(|c| {
            c.lines()
                .find_map(|l| l.strip_prefix("error: ").map(str::to_owned))
        })
        .unwrap_or_else(|| panic!("missing error: line in spooled failure turn:\n{spool}"));
    assert!(
        fail_err_line.chars().count() <= 300,
        "error line exceeded 300 chars: {}",
        fail_err_line.chars().count()
    );

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn document_with_passes_explicit_agent_and_session_surfaces_delivered_playbook_summaries() {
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
            get(|| async { (StatusCode::OK, Json(default_ontology_json())) }),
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

    let dir = tmp_dir("doc-agent-and-summary");
    let config = WorkerConfig {
        server_url: base_url.clone(),
        token: aclp_hooks::cloud::Bearer::None,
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
        capture_subagents: false,
        capture_tools: Vec::new(),
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(60),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        pretool_max_injections: superaligned_worker::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
        session_instructions: true,
        session_rules: true,
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
    };

    let worker = Worker::new(&config).unwrap_or_else(|e| panic!("{e}"));
    worker
        .document_with(
            "default",
            "/tmp/fake-claude-runbook.md",
            "Step 1: build. Step 2: verify.",
            Some("doc:runbook"),
            Some("billing"),
        )
        .await
        .unwrap_or_else(|e| panic!("document_with: {e}"));

    let turns = vec![Turn {
        id: "t-rec".to_owned(),
        role: "user".to_owned(),
        content: "Hit SIGKILL on step 2 then codesigned and finished cleanly.".to_owned(),
        at: "2026-12-15T12:00:00Z".to_owned(),
        workspace: Some("billing".to_owned()),
        workspace_path: None,
        agent_id: None,
        harness: Some("claude-code".to_owned()),
        is_group: false,
        delivered_playbook_ids: vec!["pb-deploy-1".to_owned()],
        delivered_playbook_summaries: vec![
            "pb-deploy-1 (Deploy Billing | steps: 1:step-1=Build, 2:step-2=Install)".to_owned(),
        ],
        cloud: false,
        batch: None,
        space: None,
        retries: 0,
    }];
    worker
        .session("default", "s-rec", &turns)
        .await
        .unwrap_or_else(|e| panic!("session: {e}"));

    let chats = mock.chats.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(chats.len(), 2);

    let doc_user = chats[0]["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(
        doc_user.contains(r#"Pass session_key "doc:runbook" and agent "openai" to batch."#),
        "{doc_user}"
    );
    assert!(
        doc_user.contains(r#"Pass workspace "billing" on every write operation in batch."#),
        "{doc_user}"
    );

    let offered_tools: Vec<&str> = chats[0]["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(offered_tools.contains(&"emit_event"), "{offered_tools:?}");

    let rec_user = chats[1]["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(
        rec_user.contains(
            r#"Delivered playbook summaries: ["pb-deploy-1 (Deploy Billing | steps: 1:step-1=Build, 2:step-2=Install)"]"#
        ),
        "{rec_user}"
    );
    assert!(rec_user.contains(r#"outcome "recovered""#), "{rec_user}");
    assert!(
        rec_user.contains(r#"kind "playbook.recovered""#),
        "{rec_user}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_probe_uses_stream_json_stdin_without_bare_p_flag_and_surfaces_result_errors() {
    let router = Router::new()
        .route(
            "/mcp",
            post(|Json(req): Json<Value>| async move {
                let id = req["id"].clone();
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
            }),
        )
        .route(
            "/v1/graphs/{graph}/ontology",
            get(|| async { (StatusCode::OK, Json(default_ontology_json())) }),
        );

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = format!("http://{addr}");

    let dir = tmp_dir("agy-probe");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let ok_bin = dir.join("mock-agy-ok.sh");
    let ok_script = concat!(
        "#!/bin/sh\n",
        "for a in \"$@\"; do\n",
        "  if [ \"$a\" = \"-p\" ]; then\n",
        "    echo 'Error: -p took next flag as prompt' >&2\n",
        "    exit 2\n",
        "  fi\n",
        "done\n",
        "IFS= read -r line\n",
        "case \"$line\" in\n",
        "  *'\"event\":\"user\"'*'\"content\"'*) ;;\n",
        "  *) echo \"bad stdin: $line\" >&2; exit 2 ;;\n",
        "esac\n",
        "printf '%s\\n' '{\"event\":\"step_update\",\"step_update\":{\"step_type\":\"tool\",\"state\":\"DONE\",\"tool_name\":\"schema_get\"}}'\n",
        "printf '%s\\n' '{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"ok\"}}'\n"
    );
    fake::program(&ok_bin, ok_script);

    let cfg_ok = WorkerConfig {
        server_url: base_url.clone(),
        token: aclp_hooks::cloud::Bearer::None,
        provider: InferenceProvider::Harness {
            kind: HarnessKind::Antigravity,
            model: None,
            bin: Some(ok_bin.to_string_lossy().into_owned()),
        },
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
        state_dir: dir.clone(),
        idle_flush: Duration::from_secs(60),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        pretool_max_injections: superaligned_worker::config::DEFAULT_PRETOOL_MAX_INJECTIONS,
        session_instructions: true,
        session_rules: true,
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
    };
    let ok_msg = superaligned_worker::check::probe(&cfg_ok)
        .await
        .unwrap_or_else(|e| panic!("expected agy probe success: {e}"));
    assert!(ok_msg.contains("schema_get"), "{ok_msg}");

    let err_bin = dir.join("mock-agy-err.sh");
    let err_script = concat!(
        "#!/bin/sh\n",
        "cat >/dev/null\n",
        "printf '%s\\n' '{\"event\":\"result\",\"result\":{\"status\":\"ERROR\",\"error\":\"invalid model selection\"}}'\n",
        "exit 0\n"
    );
    fake::program(&err_bin, err_script);

    let mut cfg_err = cfg_ok;
    cfg_err.provider = InferenceProvider::Harness {
        kind: HarnessKind::Antigravity,
        model: None,
        bin: Some(err_bin.to_string_lossy().into_owned()),
    };
    let err_msg = superaligned_worker::check::probe(&cfg_err)
        .await
        .err()
        .unwrap_or_else(|| panic!("expected agy ERROR result to fail probe"));
    assert!(
        err_msg.contains("invalid model selection"),
        "expected nested agy result error message: {err_msg}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn playbook_index_dedupes_names_tags_globals_and_stays_under_token_cap() {
    let scoped = vec![
        json!({
            "id": "pb_a",
            "name": "Deploy Billing",
            "intent": "Ship the billing service to production with smoke checks and rollback ready"
        }),
        json!({"id": "pb_b", "name": "deploy billing"}),
    ];
    let global = vec![json!({"id": "pb_g", "name": "Cut A Release", "intent": "Tag and publish"})];
    let (out, ids) = render_playbook_index_with_ids(Some("billing"), &scoped, &global, &[])
        .unwrap_or_else(|| panic!("no index"));
    assert_eq!(ids, vec!["pb_a".to_owned(), "pb_g".to_owned()]);
    assert_eq!(out.matches("Deploy Billing").count(), 1, "{out}");
    assert!(!out.contains("deploy billing"), "{out}");
    assert!(
        out.contains("- pb_a: Deploy Billing — Ship the billing service"),
        "{out}"
    );
    assert!(out.contains("…"), "{out}");
    assert!(
        out.contains("- pb_g: Cut A Release [global] — Tag and publish"),
        "{out}"
    );
    assert!(
        out.contains("`get` with a playbook id or `recall` with its name"),
        "{out}"
    );
    assert!(out.contains("`playbook_report`"), "{out}");
    assert!(out.starts_with("<superaligned-memory>\n"), "{out}");
    assert!(out.ends_with("</superaligned-memory>"), "{out}");

    let many: Vec<Value> = (0..60)
        .map(|i| json!({"id": format!("pb{i}"), "name": format!("Playbook number {i} with a moderately long name"), "intent": "Trigger intent description for testing cap"}))
        .collect();
    let capped = render_playbook_index(None, &[], &many, &[]).unwrap_or_else(|| panic!("no index"));
    assert!(
        superaligned_worker::curator::estimate_tokens(&capped) <= PLAYBOOK_INDEX_MAX_TOKENS,
        "{capped}"
    );
    assert!(capped.contains("more\n"), "{capped}");
    assert!(!capped.contains("[global]"), "{capped}");

    assert!(render_playbook_index(Some("billing"), &[], &[], &[]).is_none());
}

#[test]
fn pack_playbook_items_prefers_full_steps_and_compacts_only_on_overflow() {
    let full = "[PLAYBOOK: Deploy Billing | ACTIVE | workspace: billing]\nIntent: Ship billing safely\n1. Build: cargo build --release --locked --bin billing\n   verify: cargo test --locked\n2. Migrate: sqlx migrate run --database-url $DATABASE_URL\n   verify: sqlx migrate info\n3. Restart: systemctl restart billing\n   verify: curl -sf http://127.0.0.1:8080/healthz";
    let item = superaligned::aclp::ContextItem::with_id("pb-deploy".to_owned(), full.to_owned());

    let fit_budget = superaligned_worker::curator::estimate_tokens(full) + 10;
    let kept_full = pack_playbook_items(vec![item.clone()], fit_budget, 4096);
    assert_eq!(kept_full.len(), 1);
    assert_eq!(kept_full[0].content, full);
    assert!(!kept_full[0].content.contains("Steps abbreviated:"));

    let compact = superaligned_worker::playbooks::compact_playbook("pb-deploy", full);
    let compact_budget = superaligned_worker::curator::estimate_tokens(&compact) + 2;
    assert!(compact_budget < superaligned_worker::curator::estimate_tokens(full));
    let kept_compact = pack_playbook_items(vec![item], compact_budget, 4096);
    assert_eq!(kept_compact.len(), 1);
    assert!(kept_compact[0].content.contains("Steps abbreviated:"));
    assert!(!kept_compact[0].content.contains("cargo build --release"));
}

#[test]
fn playbook_index_lists_decisions_shares_the_token_cap_and_skips_empty() {
    let long = "Use Postgres advisory locks for job leasing instead of Redis because the queue already lives in Postgres and ops wants one store";
    let decisions = [
        ("dec_1", long),
        ("dec_2", "Ship the worker as a single static binary"),
        ("dec_1", "duplicate id"),
        ("dec_3", "Route worktrees by git common dir"),
        ("dec_4", "A fourth decision that must not appear"),
    ];
    let only = render_playbook_index(Some("billing"), &[], &[], &decisions)
        .unwrap_or_else(|| panic!("no index"));
    assert!(only.contains("Decisions for `billing`:"), "{only}");
    assert!(!only.contains("Playbooks for"), "{only}");
    assert!(!only.contains("`playbook_report`"), "{only}");
    assert!(
        only.contains("- dec_2: Ship the worker as a single static binary\n"),
        "{only}"
    );
    assert!(
        only.contains("- dec_3: Route worktrees by git common dir\n"),
        "{only}"
    );
    assert!(
        !only.contains("dec_4") && !only.contains("duplicate id"),
        "{only}"
    );
    let first = only
        .lines()
        .find(|l| l.starts_with("- dec_1: "))
        .unwrap_or_else(|| panic!("{only}"));
    assert!(first.ends_with('…'), "{first}");
    assert_eq!(first.trim_start_matches("- dec_1: ").chars().count(), 80);
    assert_eq!(
        only.lines().filter(|l| l.starts_with("- dec_")).count(),
        PLAYBOOK_INDEX_MAX_DECISIONS
    );
    assert!(only.contains("`get`"), "{only}");

    let many: Vec<Value> = (0..40)
        .map(|i| json!({"id": format!("pb{i}"), "name": format!("Playbook number {i} with a moderately long name")}))
        .collect();
    let both = render_playbook_index(Some("billing"), &many[..1], &many[1..], &decisions)
        .unwrap_or_else(|| panic!("no index"));
    assert!(
        superaligned_worker::curator::estimate_tokens(&both) <= PLAYBOOK_INDEX_MAX_TOKENS,
        "{both}"
    );
    assert!(both.contains("- pb0: Playbook number 0 with"), "{both}");
    assert!(both.contains("- dec_1: "), "{both}");
    assert!(both.contains("more\n"), "{both}");
    assert!(
        both.contains("`playbook_report`") && both.contains("`get`"),
        "{both}"
    );
    assert!(both.ends_with("</superaligned-memory>"), "{both}");

    assert!(render_playbook_index(None, &[], &[], &[("", "x"), ("d", " ")]).is_none());
}

fn index_cfg(url: String, dir: PathBuf) -> WorkerConfig {
    WorkerConfig {
        server_url: url,
        token: aclp_hooks::cloud::Bearer::None,
        provider: InferenceProvider::Passthrough,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::from([("/work/billing".to_owned(), "superaligned".to_owned())]),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: None,
        allow_dm_in_groups: false,
        capture_subagents: false,
        capture_tools: Vec::new(),
        state_dir: dir,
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
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: true,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig::default(),
    }
}

async fn session_start_index(
    recall_delay: Duration,
    playbook_index: bool,
) -> (String, Duration, Vec<String>) {
    let recalls: Arc<Mutex<Vec<String>>> = Arc::default();
    let engine_router = Router::new()
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(|Path(graph): Path<String>, axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
                let items = if graph == DEFAULT_GRAPH && !q.unwrap_or_default().contains("workspace=") {
                    vec![json!({"id": "pb_d", "name": "Ship A Release", "lifecycle": "active"})]
                } else {
                    Vec::new()
                };
                Json(json!({"graph": graph, "enabled": true, "playbooks": items}))
            }),
        )
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                move |State(log): State<Arc<Mutex<Vec<String>>>>, Path(graph): Path<String>| async move {
                    if let Ok(mut g) = log.lock() {
                        g.push(graph.clone());
                    }
                    tokio::time::sleep(recall_delay).await;
                    let memories = if graph == DEFAULT_GRAPH {
                        json!([
                            {"id": "dec_route", "content": "Route worktrees to the repo graph by git common dir", "category": "decision"},
                            {"id": "pref_tabs", "content": "Prefers tabs over spaces", "category": "preference"}
                        ])
                    } else {
                        json!([])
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
        .with_state(Arc::clone(&recalls));
    let eng_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let eng_addr = eng_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(eng_listener, engine_router).await;
    });
    let dir = tmp_dir("session-index");
    let mut cfg = index_cfg(format!("http://{eng_addr}"), dir.clone());
    cfg.playbook_index = playbook_index;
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
    let started = std::time::Instant::now();
    let body: Value = http
        .post(format!("http://{aclp_addr}/aclp/hooks/claude-code"))
        .json(&json!({
            "hook_event_name": "SessionStart",
            "session_id": "cc-session-index",
            "cwd": "/work/billing"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook: {e}"))
        .json()
        .await
        .unwrap_or_default();
    let elapsed = started.elapsed();
    let ctx = body
        .pointer("/hookSpecificOutput/additionalContext")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
    let graphs = recalls.lock().map(|g| g.clone()).unwrap_or_default();
    (ctx, elapsed, graphs)
}

#[tokio::test]
async fn claude_code_session_start_indexes_default_graph_playbooks_and_decisions() {
    let (ctx, _, graphs) = session_start_index(Duration::ZERO, true).await;
    assert_eq!(ctx.matches("<superaligned-memory>").count(), 1, "{ctx}");
    assert!(ctx.contains("Playbooks for `billing` and global:"), "{ctx}");
    assert!(ctx.contains("- pb_d: Ship A Release [global]\n"), "{ctx}");
    assert!(ctx.contains("Decisions for `billing`:"), "{ctx}");
    assert!(
        ctx.contains("- dec_route: Route worktrees to the repo graph by git common dir\n"),
        "{ctx}"
    );
    assert!(
        !ctx.contains("pref_tabs") && !ctx.contains("tabs over spaces"),
        "{ctx}"
    );
    assert!(
        superaligned_worker::curator::estimate_tokens(&ctx) <= PLAYBOOK_INDEX_MAX_TOKENS,
        "{ctx}"
    );
    let mut graphs = graphs;
    graphs.sort();
    assert_eq!(
        graphs,
        vec![DEFAULT_GRAPH.to_owned(), "superaligned".to_owned()]
    );
}

#[tokio::test]
async fn slow_recall_keeps_session_start_index_playbooks_within_timeout() {
    let (ctx, elapsed, _) = session_start_index(Duration::from_secs(30), true).await;
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert!(ctx.contains("- pb_d: Ship A Release [global]\n"), "{ctx}");
    assert!(!ctx.contains("Decisions for"), "{ctx}");
}

#[tokio::test]
async fn disabled_playbook_index_sends_no_session_start_index_or_recall() {
    let (ctx, _, graphs) = session_start_index(Duration::ZERO, false).await;
    assert!(
        !ctx.contains("Ship A Release") && !ctx.contains("dec_route"),
        "{ctx}"
    );
    assert!(graphs.is_empty(), "{graphs:?}");
}

#[tokio::test]
async fn aclp_session_start_delivers_workspace_rules_and_playbooks_across_harnesses() {
    let dir = tmp_dir("aclp-session-start-ws");
    let home = dir.join("home");
    let repo = home.join("repos").join("billing");
    let wt = home.join("repos").join(".wt").join("END-6180");
    let wt_git = repo.join(".git").join("worktrees").join("END-6180");
    std::fs::create_dir_all(&wt_git).unwrap_or_else(|e| panic!("mkdir wt_git: {e}"));
    std::fs::create_dir_all(&wt).unwrap_or_else(|e| panic!("mkdir wt: {e}"));
    std::fs::write(wt_git.join("commondir"), "../..\n")
        .unwrap_or_else(|e| panic!("write commondir: {e}"));
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display()))
        .unwrap_or_else(|e| panic!("write .git: {e}"));

    let engine_router = Router::new()
        .route(
            "/v1/internal/graphs/{graph}/playbooks",
            get(
                |Path(graph): Path<String>, axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
                    let qs = q.unwrap_or_default();
                    let items = if graph == DEFAULT_GRAPH && qs.contains("workspace=billing") {
                        vec![json!({"id": "pb_b", "name": "Deploy Billing", "lifecycle": "active"})]
                    } else if graph == DEFAULT_GRAPH && !qs.contains("workspace=") {
                        vec![json!({"id": "pb_g", "name": "Ship A Release", "lifecycle": "active"})]
                    } else {
                        Vec::new()
                    };
                    Json(json!({"graph": graph, "enabled": true, "playbooks": items}))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/query",
            post(|Path(graph): Path<String>, Json(body): Json<Value>| async move {
                let kind = body["type"].as_str().unwrap_or_default();
                let ws = body["where"]["workspace"].as_str().unwrap_or_default();
                let nodes = if graph == DEFAULT_GRAPH && kind == "principle" && ws == "billing" {
                    vec![json!({
                        "id": "rule_b",
                        "type": "principle",
                        "content": "Always run billing migration dry-run first.",
                        "properties": {
                            "status": "active",
                            "origin": "explicit",
                            "workspace": "billing",
                            "importance": {"score": 0.9},
                            "observedAt": "2026-11-10T10:00:00.000Z"
                        }
                    })]
                } else if graph == DEFAULT_GRAPH && kind == "principle" && ws.is_empty() {
                    vec![json!({
                        "id": "rule_g",
                        "type": "principle",
                        "content": "Keep global commits concise.",
                        "properties": {
                            "status": "active",
                            "origin": "explicit",
                            "importance": {"score": 0.8},
                            "observedAt": "2026-11-09T10:00:00.000Z"
                        }
                    })]
                } else {
                    Vec::new()
                };
                Json(json!({"graph": graph, "revision": 1, "nodes": nodes, "has_more": false}))
            }),
        )
        .route(
            "/v1/graphs/{graph}/recalls",
            post(|Json(_body): Json<Value>| async move {
                Json(json!({
                    "context": "",
                    "truncated": false,
                    "includedMemories": [],
                    "omitted": [],
                    "settings": {},
                    "memories": []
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

    let mut cfg = index_cfg(format!("http://{eng_addr}"), dir.join("state"));
    cfg.session_rules = true;
    cfg.playbook_index = true;
    let aclp_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind aclp: {e}"));
    let aclp_addr = aclp_listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let serve_task = tokio::spawn(superaligned_worker::serve(cfg, aclp_listener, async {
        let _ = stop_rx.await;
    }));

    let env = aclp_hooks::HookEnv::with_paths(&home, &home);
    aclp_hooks::add_server(
        &env,
        aclp_hooks::ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: format!("http://{aclp_addr}/aclp"),
            harnesses: aclp_hooks::HarnessScope::All,
            events: superaligned_worker::install::EVENTS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            requests: superaligned_worker::install::REQUESTS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            auth: aclp_hooks::ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("add server: {e}"));

    let wt_str = wt.to_string_lossy().into_owned();
    for (harness, event, payload, pointer) in [
        (
            "antigravity",
            "SessionStart",
            json!({"conversationId": "ag-fresh", "workspacePaths": [wt_str]}),
            "/injectSteps/0/systemMessage/systemMessage",
        ),
        (
            "claude-code",
            "SessionStart",
            json!({"session_id": "cc-fresh", "cwd": wt_str}),
            "/hookSpecificOutput/additionalContext",
        ),
        (
            "codex",
            "SessionStart",
            json!({"session_id": "cx-fresh", "cwd": wt_str}),
            "/hookSpecificOutput/additionalContext",
        ),
    ] {
        let out = aclp_hooks::run::run_hook(
            harness,
            event,
            &payload.to_string(),
            aclp_hooks::run::RunOptions {
                env: Some(env.clone()),
                dispatch: aclp_hooks::run::DispatchOptions::default(),
            },
        )
        .await;
        assert_eq!(out.exit_code, 0, "{harness}: {:?}", out.stderr);
        let parsed: Value = serde_json::from_str(out.stdout.as_deref().unwrap_or_default())
            .unwrap_or_else(|e| panic!("{harness} invalid JSON: {e}"));
        let ctx = parsed
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            ctx.contains("Saved rules for `billing` and global ones. Follow them in this session:"),
            "{harness}: {ctx}"
        );
        assert!(
            ctx.contains("Always run billing migration dry-run first."),
            "{harness}: {ctx}"
        );
        assert!(
            ctx.contains("Playbooks for `billing` and global:"),
            "{harness}: {ctx}"
        );
        assert!(ctx.contains("- pb_b: Deploy Billing"), "{harness}: {ctx}");
        assert!(
            ctx.contains("- pb_g: Ship A Release [global]"),
            "{harness}: {ctx}"
        );
    }

    let oc_start = aclp_hooks::run::run_hook(
        "opencode",
        "session.started",
        &json!({"sessionID": "oc-fresh", "cwd": wt_str}).to_string(),
        aclp_hooks::run::RunOptions {
            env: Some(env.clone()),
            dispatch: aclp_hooks::run::DispatchOptions::default(),
        },
    )
    .await;
    assert_eq!(oc_start.exit_code, 0, "{:?}", oc_start.stderr);
    let oc_parsed: Value = serde_json::from_str(oc_start.stdout.as_deref().unwrap_or_default())
        .unwrap_or_else(|e| panic!("opencode invalid JSON: {e}"));
    let oc_ctx = oc_parsed["context"].as_str().unwrap_or_default();
    assert!(
        oc_ctx.contains("Saved rules for `billing` and global ones. Follow them in this session:"),
        "opencode: {oc_ctx}"
    );
    assert!(
        oc_ctx.contains("Always run billing migration dry-run first."),
        "opencode: {oc_ctx}"
    );
    assert!(
        oc_ctx.contains("Playbooks for `billing` and global:"),
        "opencode: {oc_ctx}"
    );
    assert!(
        oc_ctx.contains("- pb_b: Deploy Billing"),
        "opencode: {oc_ctx}"
    );
    assert!(
        oc_ctx.contains("- pb_g: Ship A Release [global]"),
        "opencode: {oc_ctx}"
    );

    let repos_parent = home.join("repos");
    let other_repo = repos_parent.join("other");
    std::fs::create_dir_all(other_repo.join(".git"))
        .unwrap_or_else(|e| panic!("mkdir other .git: {e}"));
    for (sid, generic_cwd, forbidden) in [
        ("cc-tmp", "/tmp".to_owned(), "`tmp`"),
        ("cc-home", home.to_string_lossy().into_owned(), "`home`"),
        (
            "cc-repos",
            repos_parent.to_string_lossy().into_owned(),
            "`repos`",
        ),
    ] {
        let generic_out = aclp_hooks::run::run_hook(
            "claude-code",
            "SessionStart",
            &json!({"session_id": sid, "cwd": generic_cwd}).to_string(),
            aclp_hooks::run::RunOptions {
                env: Some(env.clone()),
                dispatch: aclp_hooks::run::DispatchOptions::default(),
            },
        )
        .await;
        assert_eq!(generic_out.exit_code, 0, "{sid}: {:?}", generic_out.stderr);
        let generic_parsed: Value =
            serde_json::from_str(generic_out.stdout.as_deref().unwrap_or_default())
                .unwrap_or_else(|e| panic!("{sid} invalid JSON: {e}"));
        let generic_ctx = generic_parsed
            .pointer("/hookSpecificOutput/additionalContext")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            !generic_ctx.contains(forbidden),
            "generic {generic_cwd} leaked {forbidden}: {generic_ctx}"
        );
        assert!(
            generic_ctx.contains("Saved global rules."),
            "{sid}: {generic_ctx}"
        );
    }

    let _ = stop_tx.send(());
    let _ = serve_task.await;
    let _ = std::fs::remove_dir_all(&dir);
}
