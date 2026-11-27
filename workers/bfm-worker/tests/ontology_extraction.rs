#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use bfm::Client;
use bfm_worker::config::HarnessKind;
use bfm_worker::connectors::{ConnectorRegistry, ConnectorUnit, Origin, SourceConnector};
use bfm_worker::llm::{Extractor, HarnessExtractor, OpenAiExtractor};
use bfm_worker::processor::Processor;
use bfm_worker::queue::{Enqueued, NewItem, QueueItem, WorkerStore};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_postgres::NoTls;

fn database_url() -> Option<String> {
    std::env::var("BFM_TEST_DATABASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn unique_schema(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{prefix}_{:x}_{}",
        nanos & 0xffff_ffff,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    )
}

async fn admin_client(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect admin postgres: {e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn drop_schema(client: &tokio_postgres::Client, schema: &str) {
    let _ = client
        .execute(&format!("drop schema if exists \"{schema}\" cascade"), &[])
        .await;
}

#[derive(Clone, Debug)]
struct EngineCall {
    method: String,
    path: String,
    on_behalf_of: Option<String>,
    body: Value,
}

#[derive(Clone, Default)]
struct MultiOntologyEngine {
    ontologies: Arc<Mutex<BTreeMap<String, Value>>>,
    calls: Arc<Mutex<Vec<EngineCall>>>,
}

impl MultiOntologyEngine {
    fn set_ontology(&self, graph: &str, doc: Value) {
        if let Ok(mut guard) = self.ontologies.lock() {
            guard.insert(graph.to_owned(), doc);
        }
    }

    fn record(&self, method: &str, path: String, headers: &HeaderMap, body: Value) {
        let on_behalf_of = headers
            .get("bfm-on-behalf-of")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(EngineCall {
                method: method.to_owned(),
                path,
                on_behalf_of,
                body,
            });
        }
    }
}

async fn spawn_engine(state: MultiOntologyEngine) -> String {
    let router = Router::new()
        .route(
            "/v1/graphs/{graph}/source-turns",
            post(
                |State(st): State<MultiOntologyEngine>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    st.record(
                        "POST",
                        format!("/v1/graphs/{graph}/source-turns"),
                        &headers,
                        body,
                    );
                    (
                        StatusCode::OK,
                        Json(json!({
                            "graph": graph,
                            "stored": true,
                            "duplicate": false,
                            "filtered": false,
                            "turn": {
                                "id": "turn-1",
                                "namespace": graph,
                                "sessionKey": "s1",
                                "pos": 1,
                                "role": "user",
                                "at": "2026-11-27T12:00:00Z",
                                "text": "ok"
                            }
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/ontology",
            get(
                |State(st): State<MultiOntologyEngine>,
                 Path(graph): Path<String>,
                 headers: HeaderMap| async move {
                    st.record(
                        "GET",
                        format!("/v1/graphs/{graph}/ontology"),
                        &headers,
                        Value::Null,
                    );
                    let doc = st
                        .ontologies
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&graph).cloned())
                        .unwrap_or_else(|| {
                            json!({
                                "name": graph,
                                "node_types": [],
                                "edge_types": []
                            })
                        });
                    (StatusCode::OK, Json(doc))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/extraction/snapshot",
            get(
                |State(st): State<MultiOntologyEngine>,
                 Path(graph): Path<String>,
                 headers: HeaderMap| async move {
                    st.record(
                        "GET",
                        format!("/v1/graphs/{graph}/extraction/snapshot"),
                        &headers,
                        Value::Null,
                    );
                    (
                        StatusCode::OK,
                        Json(json!({
                            "graph": graph,
                            "revision": 4,
                            "asOf": "2026-11-27T12:00:00Z",
                            "asOfMs": 1795694400000.0,
                            "corpus": [],
                            "entities": [
                                {
                                    "id": "svc-existing-1",
                                    "slug": "payments-api",
                                    "subtype": "service",
                                    "importance": 0.8,
                                    "degree": 2
                                }
                            ],
                            "aliases": []
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/mutate",
            post(
                |State(st): State<MultiOntologyEngine>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    st.record("POST", format!("/v1/graphs/{graph}/mutate"), &headers, body);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "revision": 5,
                            "idempotent_replay": false,
                            "results": []
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/aliases",
            post(
                |State(st): State<MultiOntologyEngine>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    st.record("POST", format!("/v1/graphs/{graph}/aliases"), &headers, body);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "graph": graph,
                            "committed": 1,
                            "entries": []
                        })),
                    )
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind mock engine: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("engine local_addr: {e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

#[derive(Clone, Default)]
struct MockLlmState {
    requests: Arc<Mutex<Vec<Value>>>,
}

/// Spawns a mock OpenAI `/v1/chat/completions` server that inspects the dynamically
/// generated ontology tool schema in each request and returns ontology-conforming
/// extractions via `tool_calls` (for `incident`/`service`/`affects`) or `content`
/// (for `project`/`milestone`/`blocks`).
async fn spawn_mock_llm() -> (String, MockLlmState) {
    let state = MockLlmState::default();
    let router = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(st): State<MockLlmState>, Json(body): Json<Value>| async move {
                    if let Ok(mut guard) = st.requests.lock() {
                        guard.push(body.clone());
                    }
                    let node_enum: Vec<String> = body
                        .pointer("/tools/0/function/parameters/properties/nodes/items/properties/type/enum")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();

                    if node_enum.iter().any(|t| t == "incident") {
                        let args = json!({
                            "nodes": [
                                {
                                    "ref_id": "inc-1",
                                    "type": "incident",
                                    "properties": {
                                        "title": "Payments 503 outage",
                                        "severity": "P1"
                                    }
                                },
                                {
                                    "ref_id": "svc-1",
                                    "type": "service",
                                    "properties": {
                                        "name": "payments-api",
                                        "tier": 1
                                    }
                                }
                            ],
                            "edges": [
                                {
                                    "type": "affects",
                                    "from": "inc-1",
                                    "to": "svc-1",
                                    "properties": { "impact": "degraded" }
                                }
                            ],
                            "updates": [
                                {
                                    "id": "svc-existing-1",
                                    "type": "service",
                                    "properties": { "name": "payments-api", "tier": 1 }
                                }
                            ],
                            "close_nodes": ["inc-old-0"],
                            "aliases": [
                                {
                                    "from": "payments-svc",
                                    "to": "payments-api",
                                    "same": true,
                                    "reason": "short service alias"
                                }
                            ]
                        });
                        return (
                            StatusCode::OK,
                            Json(json!({
                                "choices": [{
                                    "message": {
                                        "role": "assistant",
                                        "tool_calls": [{
                                            "id": "call_1",
                                            "type": "function",
                                            "function": {
                                                "name": "commit_extraction",
                                                "arguments": args.to_string()
                                            }
                                        }]
                                    }
                                }]
                            })),
                        );
                    }

                    // Second custom ontology: project / milestone / blocks
                    let content = json!({
                        "nodes": [
                            {
                                "ref_id": "proj-1",
                                "type": "project",
                                "properties": { "name": "v2-launch" }
                            },
                            {
                                "ref_id": "ms-1",
                                "type": "milestone",
                                "properties": { "title": "GA cutover" }
                            }
                        ],
                        "edges": [
                            {
                                "type": "blocks",
                                "from": "proj-1",
                                "to": "ms-1"
                            }
                        ]
                    });
                    (
                        StatusCode::OK,
                        Json(json!({
                            "choices": [{
                                "message": {
                                    "role": "assistant",
                                    "content": content.to_string()
                                }
                            }]
                        })),
                    )
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind mock llm: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("llm local_addr: {e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}/v1"), state)
}

fn incident_ontology_json() -> Value {
    json!({
        "name": "incident_ops",
        "node_types": [
            {
                "name": "incident",
                "description": "A production outage or degradation",
                "properties": [
                    { "name": "title", "value_type": "string", "required": true },
                    { "name": "severity", "value_type": "string", "required": true }
                ]
            },
            {
                "name": "service",
                "description": "A deployable service",
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "tier", "value_type": "integer", "required": false }
                ]
            }
        ],
        "edge_types": [
            {
                "name": "affects",
                "description": "Incident impacts a service",
                "domain": ["incident"],
                "range": ["service"],
                "properties": [
                    { "name": "impact", "value_type": "string", "required": false }
                ]
            }
        ]
    })
}

fn project_ontology_json() -> Value {
    json!({
        "name": "project_tracking",
        "node_types": [
            {
                "name": "project",
                "properties": [
                    { "name": "name", "value_type": "string", "required": true }
                ]
            },
            {
                "name": "milestone",
                "properties": [
                    { "name": "title", "value_type": "string", "required": true }
                ]
            }
        ],
        "edge_types": [
            {
                "name": "blocks",
                "domain": ["project"],
                "range": ["milestone"]
            }
        ]
    })
}

#[tokio::test]
async fn custom_non_memory_ontologies_ingest_transcripts_with_zero_code_changes() {
    let Some(url) = database_url() else {
        eprintln!("skipping: BFM_TEST_DATABASE_URL is not set");
        return;
    };
    let admin = admin_client(&url).await;
    let worker_schema = unique_schema("bfm_wrk_onto");
    let store = WorkerStore::connect(&url, &worker_schema)
        .await
        .unwrap_or_else(|e| panic!("connect worker store: {e}"));

    let engine_state = MultiOntologyEngine::default();
    engine_state.set_ontology("ops", incident_ontology_json());
    engine_state.set_ontology("roadmap", project_ontology_json());
    let engine_url = spawn_engine(engine_state.clone()).await;
    let (llm_url, llm_state) = spawn_mock_llm().await;

    let client = Client::builder(&engine_url)
        .bearer("worker-token")
        .build()
        .unwrap_or_else(|e| panic!("build client: {e}"));
    let extractor = OpenAiExtractor::new(&llm_url, "test-model", Some("sk-test".to_owned()))
        .unwrap_or_else(|e| panic!("build openai extractor: {e}"));

    let mut graph_instructions = BTreeMap::new();
    graph_instructions.insert(
        "ops".to_owned(),
        "Always record P0/P1 incidents and link affected services.".to_owned(),
    );
    graph_instructions.insert(
        "roadmap".to_owned(),
        "Capture projects, milestones, and blocking edges.".to_owned(),
    );

    let processor = Processor::new(client, Arc::new(extractor), 16, 3, 60_000, 1_000)
        .with_graph_instructions(graph_instructions);

    // Enqueue:
    // 1. Multi-turn session transcript targeting custom "ops" (incident/service/affects) graph
    // 2. Single turn targeting custom "roadmap" (project/milestone/blocks) graph
    // 3. Multi-paragraph document import targeting "ops" graph
    let enq = store
        .enqueue(
            &[
                NewItem {
                    graph: "ops".to_owned(),
                    source: "session".to_owned(),
                    kind: "session".to_owned(),
                    external_id: Some("bridge-1".to_owned()),
                    at: "2026-11-27T12:00:00Z".to_owned(),
                    session: Some("inc-bridge".to_owned()),
                    actor: Some("tok-sre".to_owned()),
                    payload: json!({
                        "sessionKey": "inc-bridge",
                        "origin": { "token": "tok-sre", "principal": "sre" },
                        "turns": [
                            { "role": "user", "content": "payments-svc is throwing 503s — opening P1 incident" }
                        ]
                    })
                    .to_string(),
                },
                NewItem {
                    graph: "roadmap".to_owned(),
                    source: "observe".to_owned(),
                    kind: "turn".to_owned(),
                    external_id: Some("pm-1".to_owned()),
                    at: "2026-11-27T12:01:00Z".to_owned(),
                    session: Some("planning".to_owned()),
                    actor: Some("tok-pm".to_owned()),
                    payload: json!({
                        "sessionKey": "planning",
                        "observationId": "pm-1",
                        "role": "user",
                        "content": "v2-launch blocks the GA cutover milestone",
                        "at": "2026-11-27T12:01:00Z",
                        "origin": { "token": "tok-pm", "principal": "pm" }
                    })
                    .to_string(),
                },
                NewItem {
                    graph: "ops".to_owned(),
                    source: "document".to_owned(),
                    kind: "document".to_owned(),
                    external_id: Some("runbook-1".to_owned()),
                    at: "2026-11-27T12:02:00Z".to_owned(),
                    session: None,
                    actor: Some("tok-sre".to_owned()),
                    payload: json!({
                        "title": "Payments Failover",
                        "path": "runbooks/payments.md",
                        "maxChunkChars": 45,
                        "content": "Payments API is tier 1.\n\nEscalation opens a P1 incident."
                    })
                    .to_string(),
                },
            ],
            10_000,
        )
        .await
        .unwrap_or_else(|e| panic!("enqueue: {e}"));
    assert!(enq.iter().all(|e| matches!(e, Enqueued::Accepted(_))));

    let summary = processor
        .drain_once(&store, 10_500)
        .await
        .unwrap_or_else(|e| panic!("drain_once: {e}"));
    assert_eq!(summary.claimed, 3);
    assert_eq!(summary.completed, 3);
    assert_eq!(summary.failed, 0);

    // 1. Verify LLM received dynamically generated ontology tool schemas and per-graph instructions.
    let llm_reqs = llm_state
        .requests
        .lock()
        .unwrap_or_else(|e| panic!("lock llm reqs: {e}"))
        .clone();
    // 1 turn from ops session + 1 turn from roadmap + 2 chunks from ops document = 4 LLM calls
    assert_eq!(llm_reqs.len(), 4);

    let ops_req = &llm_reqs[0];
    let ops_sys = ops_req
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(ops_sys.contains("incident_ops"));
    assert!(ops_sys.contains("Always record P0/P1 incidents and link affected services."));
    assert!(ops_sys.contains("- affects ([incident] -> [service])"));
    assert_eq!(
        ops_req.pointer("/tools/0/function/parameters/properties/nodes/items/properties/type/enum"),
        Some(&json!(["incident", "service"]))
    );
    assert_eq!(
        ops_req.pointer("/tools/0/function/parameters/properties/edges/items/properties/type/enum"),
        Some(&json!(["affects"]))
    );

    let roadmap_req = &llm_reqs[1];
    let roadmap_sys = roadmap_req
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(roadmap_sys.contains("project_tracking"));
    assert!(roadmap_sys.contains("Capture projects, milestones, and blocking edges."));
    assert_eq!(
        roadmap_req
            .pointer("/tools/0/function/parameters/properties/nodes/items/properties/type/enum"),
        Some(&json!(["project", "milestone"]))
    );
    assert_eq!(
        roadmap_req
            .pointer("/tools/0/function/parameters/properties/edges/items/properties/type/enum"),
        Some(&json!(["blocks"]))
    );

    // 2. Verify engine received atomic mutate batches (add_node, set_node, close_node, add_edge)
    //    and alias commits, with BFM-On-Behalf-Of preserved.
    let calls = engine_state
        .calls
        .lock()
        .unwrap_or_else(|e| panic!("lock engine calls: {e}"))
        .clone();

    let ops_mutate = calls
        .iter()
        .find(|c| c.method == "POST" && c.path == "/v1/graphs/ops/mutate")
        .unwrap_or_else(|| panic!("expected POST /v1/graphs/ops/mutate"));
    assert!(calls
        .iter()
        .any(|c| c.method == "GET" && c.path == "/v1/graphs/ops/ontology"));
    assert_eq!(ops_mutate.on_behalf_of.as_deref(), Some("tok-sre"));
    let ops_arr = ops_mutate.body["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("operations array"));
    assert!(ops_arr.iter().any(|op| op["op"] == "add_node" && op["type"] == "incident"));
    assert!(ops_arr.iter().any(|op| op["op"] == "add_node" && op["type"] == "service"));
    assert!(ops_arr.iter().any(|op| op["op"] == "set_node" && op["id"] == "svc-existing-1"));
    assert!(ops_arr.iter().any(|op| op["op"] == "close_node" && op["id"] == "inc-old-0"));
    assert!(ops_arr.iter().any(|op| {
        op["op"] == "add_edge"
            && op["type"] == "affects"
            && op["from"] == "inc-1"
            && op["to"] == "svc-1"
    }));

    let ops_aliases = calls
        .iter()
        .find(|c| c.path == "/v1/graphs/ops/aliases")
        .unwrap_or_else(|| panic!("expected POST /v1/graphs/ops/aliases"));
    assert_eq!(ops_aliases.body["entries"][0]["from"], "payments-svc");
    assert_eq!(ops_aliases.body["entries"][0]["to"], "payments-api");
    assert_eq!(ops_aliases.body["entries"][0]["verdict"], "same");

    let roadmap_mutate = calls
        .iter()
        .find(|c| c.path == "/v1/graphs/roadmap/mutate")
        .unwrap_or_else(|| panic!("expected POST /v1/graphs/roadmap/mutate"));
    assert_eq!(roadmap_mutate.on_behalf_of.as_deref(), Some("tok-pm"));
    let rm_ops = roadmap_mutate.body["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("roadmap operations array"));
    assert!(rm_ops.iter().any(|op| op["op"] == "add_node" && op["type"] == "project"));
    assert!(rm_ops.iter().any(|op| op["op"] == "add_node" && op["type"] == "milestone"));
    assert!(rm_ops.iter().any(|op| op["op"] == "add_edge" && op["type"] == "blocks"));

    // 3. Document import chunks must NOT call /source-turns, and must attach document provenance.
    let source_turn_calls = calls
        .iter()
        .filter(|c| c.path.ends_with("/source-turns"))
        .count();
    assert_eq!(source_turn_calls, 2); // only the ops session turn + roadmap turn
    let doc_mutates: Vec<&EngineCall> = calls
        .iter()
        .filter(|c| {
            c.path == "/v1/graphs/ops/mutate"
                && c.body["operations"]
                    .as_array()
                    .is_some_and(|arr| {
                        arr.iter()
                            .any(|op| op.pointer("/provenance/source") == Some(&json!("document")))
                    })
        })
        .collect();
    assert_eq!(doc_mutates.len(), 2);

    drop_schema(&admin, &worker_schema).await;
}

struct WebhookConnector;

impl SourceConnector for WebhookConnector {
    fn name(&self) -> &'static str {
        "custom-webhook"
    }

    fn supports(&self, source: &str, kind: &str) -> bool {
        source == "pagerduty" && kind == "alert"
    }

    fn decode(&self, item: &QueueItem) -> Result<Vec<ConnectorUnit>, String> {
        let v: Value =
            serde_json::from_str(&item.payload).map_err(|e| format!("bad webhook json: {e}"))?;
        let mut provenance = BTreeMap::new();
        provenance.insert("source".to_owned(), json!("pagerduty"));
        Ok(vec![ConnectorUnit {
            session_key: "pagerduty".to_owned(),
            observation_id: item
                .external_id
                .clone()
                .unwrap_or_else(|| format!("pd-{}", item.id)),
            role: "system".to_owned(),
            content: v["summary"].as_str().unwrap_or_default().to_owned(),
            at: item.at.clone(),
            origin: Origin {
                principal: "pagerduty".to_owned(),
                token: item.actor.clone().unwrap_or_default(),
            },
            record_source_turn: false,
            buffer_only: false,
            document_ref: None,
            provenance,
        }])
    }
}

#[tokio::test]
async fn custom_pluggable_connector_works_without_processor_changes() {
    let Some(url) = database_url() else {
        eprintln!("skipping: BFM_TEST_DATABASE_URL is not set");
        return;
    };
    let admin = admin_client(&url).await;
    let worker_schema = unique_schema("bfm_wrk_conn");
    let store = WorkerStore::connect(&url, &worker_schema)
        .await
        .unwrap_or_else(|e| panic!("connect worker store: {e}"));

    let engine_state = MultiOntologyEngine::default();
    engine_state.set_ontology("ops", incident_ontology_json());
    let engine_url = spawn_engine(engine_state.clone()).await;

    let mut registry = ConnectorRegistry::with_defaults();
    registry.register_first(Arc::new(WebhookConnector));

    let client = Client::builder(&engine_url)
        .build()
        .unwrap_or_else(|e| panic!("build client: {e}"));
    let processor = Processor::new(
        client,
        Arc::new(bfm_worker::llm::PassthroughExtractor),
        8,
        3,
        60_000,
        1_000,
    )
    .with_connectors(registry);

    let _ = store
        .enqueue(
            &[NewItem {
                graph: "ops".to_owned(),
                source: "pagerduty".to_owned(),
                kind: "alert".to_owned(),
                external_id: Some("pd-alert-9".to_owned()),
                at: "2026-11-27T13:00:00Z".to_owned(),
                session: None,
                actor: None,
                payload: json!({ "summary": "High error rate on payments-api" }).to_string(),
            }],
            20_000,
        )
        .await
        .unwrap_or_else(|e| panic!("enqueue: {e}"));

    let summary = processor
        .drain_once(&store, 20_100)
        .await
        .unwrap_or_else(|e| panic!("drain_once: {e}"));
    assert_eq!(summary.completed, 1);

    let calls = engine_state
        .calls
        .lock()
        .unwrap_or_else(|e| panic!("lock calls: {e}"))
        .clone();
    let mutate = calls
        .iter()
        .find(|c| c.path == "/v1/graphs/ops/mutate")
        .unwrap_or_else(|| panic!("expected mutate call"));
    // PassthroughExtractor respects the custom ontology and emits an `incident` node with pagerduty provenance.
    assert_eq!(mutate.body["operations"][0]["op"], "add_node");
    assert_eq!(mutate.body["operations"][0]["type"], "incident");
    assert_eq!(
        mutate.body["operations"][0]["provenance"]["source"],
        "pagerduty"
    );

    drop_schema(&admin, &worker_schema).await;
}

#[cfg(unix)]
#[tokio::test]
async fn harness_extractor_passes_dynamic_ontology_schema_to_cli() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!(
        "bfm_worker_harness_test_{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let script_path = dir.join("fake-claude.sh");
    let args_out = dir.join("captured_args.txt");

    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' \"$@\" > \"{}\"\n\
         cat >/dev/null\n\
         printf '%s\\n' '{{\"is_error\":false,\"result\":\"\",\"structured_output\":{{\"nodes\":[{{\"ref_id\":\"i1\",\"type\":\"incident\",\"properties\":{{\"title\":\"DB failover\",\"severity\":\"P0\"}}}}],\"edges\":[]}}}}'\n",
        args_out.display()
    );
    std::fs::write(&script_path, script).unwrap_or_else(|e| panic!("write script: {e}"));
    let mut perms = std::fs::metadata(&script_path)
        .unwrap_or_else(|e| panic!("stat script: {e}"))
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap_or_else(|e| panic!("chmod: {e}"));

    let extractor = HarnessExtractor::new(
        HarnessKind::ClaudeCode,
        Some("sonnet".to_owned()),
        Some(script_path.display().to_string()),
    );

    let doc: bfm::graphs::OntologyDocument = serde_json::from_value(incident_ontology_json())
        .unwrap_or_else(|e| panic!("ontology doc: {e}"));
    let snapshot: bfm::graphs::ExtractionSnapshotResponse = serde_json::from_value(json!({
        "graph": "ops",
        "revision": 1,
        "asOf": "2026-11-27T12:00:00Z",
        "asOfMs": 1795694400000.0,
        "corpus": [],
        "entities": [],
        "aliases": []
    }))
    .unwrap_or_else(|e| panic!("snapshot: {e}"));

    let plan = extractor
        .extract(&bfm_worker::llm::ExtractionInput {
            graph: "ops".to_owned(),
            source: "agent-session".to_owned(),
            session_key: "s1".to_owned(),
            role: "user".to_owned(),
            content: "Primary DB failed over — P0 incident".to_owned(),
            at: "2026-11-27T12:00:00Z".to_owned(),
            document_ref: None,
            ontology: bfm_worker::ontology::OntologySpec::from_document(&doc),
            instructions: Some("Extract P0 incidents.".to_owned()),
            snapshot,
        })
        .await
        .unwrap_or_else(|e| panic!("harness extract: {e}"));

    assert_eq!(plan.nodes.len(), 1);
    assert_eq!(plan.nodes[0].node_type, "incident");
    assert_eq!(plan.nodes[0].properties.get("severity"), Some(&json!("P0")));

    let captured = std::fs::read_to_string(&args_out).unwrap_or_else(|e| panic!("read args: {e}"));
    assert!(captured.contains("--json-schema"));
    assert!(captured.contains("\"incident\""));
    assert!(captured.contains("\"affects\""));
    assert!(captured.contains("--model"));
    assert!(captured.contains("sonnet"));

    let _ = std::fs::remove_dir_all(&dir);
}
