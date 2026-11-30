#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use bfm::Client;
use bfm_worker::buffer::Turn;
use bfm_worker::config::HarnessKind;
use bfm_worker::connectors::{Unit, document, session};
use bfm_worker::llm::{Extractor, HarnessExtractor, OpenAiExtractor};
use bfm_worker::processor::Processor;
use serde_json::{Value, json};
use tokio::net::TcpListener;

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
            "/v1/graphs/{graph}/search/lexical",
            post(
                |State(st): State<MultiOntologyEngine>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    st.record(
                        "POST",
                        format!("/v1/graphs/{graph}/search/lexical"),
                        &headers,
                        body,
                    );
                    (
                        StatusCode::OK,
                        Json(json!({
                            "graph": graph,
                            "revision": 4,
                            "hits": [{
                                "id": "svc-existing-1",
                                "type": "service",
                                "score": 1.0,
                                "node": {
                                    "id": "svc-existing-1",
                                    "type": "service",
                                    "properties": {"name": "payments-api"}
                                }
                            }],
                            "degraded": false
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
            },
            { "name": "turn", "extract": false },
            { "name": "alias", "extract": false }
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
            },
            { "name": "source" }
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

    let processor =
        Processor::new(client, Arc::new(extractor)).with_graph_instructions(graph_instructions);

    let turn = |id: &str, content: &str| Turn {
        id: id.to_owned(),
        role: "user".to_owned(),
        content: content.to_owned(),
        at: "2026-11-27T12:00:00Z".to_owned(),
        workspace: None,
    };
    let work: Vec<(&str, Unit)> = session::units(
        "inc-bridge",
        &[turn(
            "bridge-1",
            "payments-svc is throwing 503s — opening P1 incident",
        )],
    )
    .into_iter()
    .map(|u| ("ops", u))
    .chain(
        session::units(
            "planning",
            &[turn("pm-1", "v2-launch blocks the GA cutover milestone")],
        )
        .into_iter()
        .map(|u| ("roadmap", u)),
    )
    .chain(
        document::units(
            "runbooks/payments.md",
            "Payments API is tier 1.\n\nEscalation opens a P1 incident.",
            "2026-11-27T12:02:00Z",
            40,
        )
        .into_iter()
        .map(|u| ("ops", u)),
    )
    .collect();
    for (graph, unit) in &work {
        processor
            .write(graph, unit)
            .await
            .unwrap_or_else(|e| panic!("write {graph}: {e}"));
    }

    let llm_reqs = llm_state
        .requests
        .lock()
        .unwrap_or_else(|e| panic!("lock llm reqs: {e}"))
        .clone();
    assert_eq!(llm_reqs.len(), 4);

    let ops_req = &llm_reqs[0];
    let ops_sys = ops_req
        .pointer("/messages/0/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(ops_sys.contains("incident_ops"));
    assert!(ops_sys.contains("Always record P0/P1 incidents and link affected services."));
    assert!(ops_sys.contains("- affects ([incident] -> [service])"));
    assert!(ops_sys.contains("- svc-existing-1 (type: service): payments-api"));
    assert_eq!(
        ops_req.pointer("/tools/0/function/parameters/properties/nodes/items/properties/type/enum"),
        Some(&json!(["incident", "service"]))
    );
    assert_eq!(
        ops_req.pointer("/tools/0/function/parameters/properties/edges/items/properties/type/enum"),
        Some(&json!(["affects", "source"]))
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

    let calls = engine_state
        .calls
        .lock()
        .unwrap_or_else(|e| panic!("lock engine calls: {e}"))
        .clone();

    assert!(calls.iter().all(|c| c.on_behalf_of.is_none()));
    let ops_mutate = calls
        .iter()
        .find(|c| c.method == "POST" && c.path == "/v1/graphs/ops/mutate")
        .unwrap_or_else(|| panic!("expected POST /v1/graphs/ops/mutate"));
    assert!(
        calls
            .iter()
            .any(|c| c.method == "GET" && c.path == "/v1/graphs/ops/ontology")
    );
    let ops_arr = ops_mutate.body["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("operations array"));
    assert!(
        ops_arr
            .iter()
            .any(|op| op["op"] == "add_node" && op["type"] == "incident")
    );
    assert!(
        ops_arr
            .iter()
            .any(|op| op["op"] == "add_node" && op["type"] == "service")
    );
    assert!(
        ops_arr
            .iter()
            .any(|op| op["op"] == "set_node" && op["id"] == "svc-existing-1")
    );
    assert!(
        ops_arr
            .iter()
            .any(|op| op["op"] == "close_node" && op["id"] == "inc-old-0")
    );
    assert!(ops_arr.iter().any(|op| {
        op["op"] == "add_edge"
            && op["type"] == "affects"
            && op["from"] == "inc-1"
            && op["to"] == "svc-1"
    }));

    let alias = ops_arr
        .iter()
        .find(|op| op["op"] == "add_node" && op["type"] == "alias")
        .unwrap_or_else(|| panic!("expected an alias node"));
    assert_eq!(alias["properties"]["from"], "payments-svc");
    assert_eq!(alias["properties"]["to"], "payments-api");
    assert_eq!(alias["properties"]["verdict"], "same");
    let turn = ops_arr
        .iter()
        .find(|op| op["op"] == "add_node" && op["type"] == "turn")
        .unwrap_or_else(|| panic!("expected a turn node"));
    assert_eq!(turn["ref_id"], "turn");
    assert_eq!(turn["properties"]["session"], "inc-bridge");

    let roadmap_mutate = calls
        .iter()
        .find(|c| c.path == "/v1/graphs/roadmap/mutate")
        .unwrap_or_else(|| panic!("expected POST /v1/graphs/roadmap/mutate"));
    let rm_ops = roadmap_mutate.body["operations"]
        .as_array()
        .unwrap_or_else(|| panic!("roadmap operations array"));
    assert!(
        rm_ops
            .iter()
            .any(|op| op["op"] == "add_node" && op["type"] == "project")
    );
    assert!(
        rm_ops
            .iter()
            .any(|op| op["op"] == "add_node" && op["type"] == "milestone")
    );
    assert!(
        rm_ops
            .iter()
            .any(|op| op["op"] == "add_edge" && op["type"] == "blocks")
    );

    let turns = calls
        .iter()
        .filter(|c| c.path.ends_with("/mutate"))
        .flat_map(|c| c.body["operations"].as_array().cloned().unwrap_or_default())
        .filter(|op| op["type"] == "turn")
        .count();
    assert_eq!(turns, 1, "only the ops ontology declares turns");
    let doc_mutates: Vec<&EngineCall> = calls
        .iter()
        .filter(|c| {
            c.path == "/v1/graphs/ops/mutate"
                && c.body["operations"].as_array().is_some_and(|arr| {
                    arr.iter()
                        .any(|op| op.pointer("/provenance/source") == Some(&json!("document")))
                })
        })
        .collect();
    assert_eq!(doc_mutates.len(), 2);
}

#[tokio::test]
async fn a_hand_built_unit_goes_through_the_processor_unchanged() {
    let engine_state = MultiOntologyEngine::default();
    engine_state.set_ontology("ops", incident_ontology_json());
    let engine_url = spawn_engine(engine_state.clone()).await;
    let client = Client::builder(&engine_url)
        .build()
        .unwrap_or_else(|e| panic!("build client: {e}"));
    let processor = Processor::new(client, Arc::new(bfm_worker::llm::PassthroughExtractor));
    let unit = Unit {
        source: "pagerduty",
        session_key: "pagerduty".to_owned(),
        observation_id: "pd-alert-9".to_owned(),
        role: "system".to_owned(),
        content: "High error rate on payments-api".to_owned(),
        at: "2026-11-27T13:00:00Z".to_owned(),
        workspace: None,
        record_source_turn: false,
        document_ref: None,
        provenance: BTreeMap::from([("source".to_owned(), json!("pagerduty"))]),
    };
    processor
        .write("ops", &unit)
        .await
        .unwrap_or_else(|e| panic!("write: {e}"));

    let calls = engine_state
        .calls
        .lock()
        .unwrap_or_else(|e| panic!("lock calls: {e}"))
        .clone();
    let mutate = calls
        .iter()
        .find(|c| c.path == "/v1/graphs/ops/mutate")
        .unwrap_or_else(|| panic!("expected mutate call"));
    assert_eq!(mutate.body["operations"][0]["op"], "add_node");
    assert_eq!(mutate.body["operations"][0]["type"], "incident");
    assert_eq!(
        mutate.body["operations"][0]["provenance"]["source"],
        "pagerduty"
    );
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
            related: Vec::new(),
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
