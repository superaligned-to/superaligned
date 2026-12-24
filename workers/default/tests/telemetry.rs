#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use superaligned_worker::config::{
    CuratorConfig, DEFAULT_GRAPH, DEFAULT_INJECT_MAX_ITEMS, DEFAULT_INJECT_MAX_TOKENS,
    DEFAULT_LISTEN_ADDRESS, InferenceProvider, LearningConfig, WorkerConfig,
};
use superaligned_worker::telemetry::{
    PROMETHEUS_CONTENT_TYPE, WorkerTelemetryConfig, parse_traceparent,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[derive(Clone, Default)]
struct MockEngineState {
    recall_traceparents: Arc<Mutex<Vec<String>>>,
    apply_traceparents: Arc<Mutex<Vec<String>>>,
}

async fn mock_engine() -> (String, MockEngineState) {
    let state = MockEngineState::default();
    let app = Router::new()
        .route(
            "/v1/health",
            axum::routing::get(|| async { Json(json!({ "ok": true })) }),
        )
        .route(
            "/v1/graphs/{graph}/recalls",
            post(
                |State(st): State<MockEngineState>,
                 headers: HeaderMap,
                 Json(_body): Json<Value>| async move {
                    if let Some(tp) = headers.get("traceparent").and_then(|v| v.to_str().ok()) {
                        st.recall_traceparents
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(tp.to_owned());
                    }
                    Json(json!({
                        "context": "",
                        "truncated": false,
                        "includedMemories": [],
                        "omitted": [],
                        "settings": {},
                        "memories": [{
                            "id": "mem-1",
                            "content": "Use Postgres 18 in production."
                        }]
                    }))
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/apply",
            post(
                |State(st): State<MockEngineState>,
                 headers: HeaderMap,
                 Json(_body): Json<Value>| async move {
                    if let Some(tp) = headers.get("traceparent").and_then(|v| v.to_str().ok()) {
                        st.apply_traceparents
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(tp.to_owned());
                    }
                    Json(json!({
                        "revision": 2,
                        "idempotent_replay": false,
                        "results": []
                    }))
                },
            ),
        )
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind engine: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), state)
}

type CapturedOtlp = Arc<Mutex<Vec<(Option<String>, Value)>>>;

async fn mock_otlp() -> (String, CapturedOtlp) {
    let captured: CapturedOtlp = Arc::new(Mutex::new(Vec::new()));
    let app =
        Router::new()
            .route(
                "/v1/traces",
                post(
                    |State(cap): State<CapturedOtlp>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        let hdr = headers
                            .get("x-otlp-worker")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        cap.lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push((hdr, body));
                        (StatusCode::OK, Json(json!({})))
                    },
                ),
            )
            .with_state(Arc::clone(&captured));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind otlp: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), captured)
}

#[tokio::test(flavor = "multi_thread")]
async fn worker_propagates_traceparent_exports_otlp_and_serves_metrics() {
    let (engine_url, engine_state) = mock_engine().await;
    let (otlp_url, otlp_captured) = mock_otlp().await;

    let metrics_probe = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind metrics probe: {e}"));
    let metrics_addr = metrics_probe.local_addr().unwrap_or_else(|e| panic!("{e}"));
    drop(metrics_probe);

    let state_dir = std::env::temp_dir().join(format!(
        "superaligned-worker-tel-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let worker_token = "tok_worker_metrics_secret";
    let cfg = WorkerConfig {
        server_url: engine_url,
        token: aclp_hooks::cloud::Bearer::None,
        provider: InferenceProvider::Passthrough,
        default_graph: DEFAULT_GRAPH.to_owned(),
        workspace_graphs: BTreeMap::new(),
        agent_graphs: BTreeMap::new(),
        graph_instructions: BTreeMap::new(),
        aclp_listen_address: DEFAULT_LISTEN_ADDRESS.to_owned(),
        aclp_port: 0,
        aclp_token: Some(worker_token.to_owned()),
        allow_dm_in_groups: false,
        capture_tools: Vec::new(),
        state_dir: state_dir.clone(),
        idle_flush: Duration::from_millis(80),
        max_concurrency: None,
        inject_max_items: DEFAULT_INJECT_MAX_ITEMS,
        inject_max_tokens: DEFAULT_INJECT_MAX_TOKENS,
        inject_min_score: superaligned_worker::config::DEFAULT_INJECT_MIN_SCORE,
        inject_playbook_max_tokens: superaligned_worker::config::DEFAULT_INJECT_PLAYBOOK_MAX_TOKENS,
        mid_turn_injection: true,
        session_dedup: true,
        session_dedup_turns: 0,
        session_instructions: false,
        strict_workspace: true,
        include_playbooks: true,
        playbook_index: false,
        min_relevance: None,
        holdout_rate: 0.0,
        usefulness_signal: true,
        curator: CuratorConfig::default(),
        learning: LearningConfig {
            consolidation: false,
            ..LearningConfig::default()
        },
        telemetry: WorkerTelemetryConfig {
            metrics_address: Some(metrics_addr.to_string()),
            otlp_endpoint: Some(otlp_url),
            otlp_traces_endpoint: None,
            otlp_headers: vec![("x-otlp-worker".to_owned(), "worker-secret-hdr".to_owned())],
            service_name: "superaligned-worker-test".to_owned(),
            resource_attributes: vec![("deployment.environment".to_owned(), "test".to_owned())],
            sample_ratio: 1.0,
            sdk_disabled: false,
        },
    };

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind worker: {e}"));
    let worker_addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        superaligned_worker::serve(cfg, listener, async {
            let _ = stop_rx.await;
        })
        .await
    });

    let http = reqwest::Client::builder()
        .tls_backend_preconfigured(superaligned_worker::tls_config())
        .build()
        .unwrap_or_else(|e| panic!("build test http client: {e}"));
    let caller_trace_id = "0af7651916cd43dd8448eb211c80319c";
    let caller_tp = format!("00-{caller_trace_id}-b7ad6b7169203331-01");

    let hook_res = http
        .post(format!(
            "http://{worker_addr}/aclp/hooks/claude-code?event=UserPromptSubmit"
        ))
        .bearer_auth(worker_token)
        .header("traceparent", &caller_tp)
        .json(&json!({
            "session_id": "sess-tel-1",
            "prompt": "SENTINEL_WORKER_PROMPT_XYZ what database version do we run in production?"
        }))
        .send()
        .await
        .unwrap_or_else(|e| panic!("hook send: {e}"));
    assert_eq!(hook_res.status(), StatusCode::OK);
    let echoed_tp = hook_res
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let (echoed_tid, _, echoed_sampled) =
        parse_traceparent(&echoed_tp).unwrap_or_else(|| panic!("bad echoed tp: {echoed_tp}"));
    assert_eq!(echoed_tid, caller_trace_id);
    assert!(echoed_sampled);

    let recall_tps = engine_state
        .recall_traceparents
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert_eq!(recall_tps.len(), 1, "{recall_tps:?}");
    let (engine_recall_tid, _, _) =
        parse_traceparent(&recall_tps[0]).unwrap_or_else(|| panic!("bad engine tp"));
    assert_eq!(engine_recall_tid, caller_trace_id);

    for _ in 0..40 {
        if !engine_state
            .apply_traceparents
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let apply_tps = engine_state
        .apply_traceparents
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert!(
        !apply_tps.is_empty(),
        "expected flushed apply with traceparent"
    );
    let (apply_tid, _, _) =
        parse_traceparent(&apply_tps[0]).unwrap_or_else(|| panic!("bad apply tp"));

    let unauth_metrics = http
        .get(format!("http://{worker_addr}/metrics"))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(unauth_metrics.status(), StatusCode::UNAUTHORIZED);

    let auth_metrics = http
        .get(format!("http://{worker_addr}/metrics"))
        .bearer_auth(worker_token)
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(auth_metrics.status(), StatusCode::OK);
    assert_eq!(
        auth_metrics
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some(PROMETHEUS_CONTENT_TYPE)
    );
    let body = auth_metrics.text().await.unwrap_or_default();
    assert!(
        body.contains(
            "superaligned_worker_hooks_total{harness=\"claude-code\",event=\"UserPromptSubmit\",outcome=\"ok\"} 1"
        ),
        "{body}"
    );
    assert!(
        body.contains(
            "superaligned_worker_extractions_total{provider=\"passthrough\",outcome=\"ok\"} 1"
        ),
        "{body}"
    );

    let dedicated = http
        .get(format!("http://{metrics_addr}/metrics"))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(dedicated.status(), StatusCode::OK);
    assert!(
        dedicated
            .text()
            .await
            .unwrap_or_default()
            .contains("superaligned_worker_build_info")
    );
    let dedicated_404 = http
        .get(format!("http://{metrics_addr}/aclp"))
        .send()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(dedicated_404.status(), StatusCode::NOT_FOUND);

    let _ = stop_tx.send(());
    let serve_res = task.await.unwrap_or_else(|e| panic!("join worker: {e}"));
    assert!(serve_res.is_ok(), "{serve_res:?}");

    let batches = otlp_captured
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    assert!(
        !batches.is_empty(),
        "expected worker OTLP spans on shutdown"
    );
    assert!(
        batches
            .iter()
            .any(|(hdr, _)| hdr.as_deref() == Some("worker-secret-hdr")),
        "missing custom OTLP header"
    );

    let mut span_names = Vec::new();
    let mut saw_hook_trace = false;
    let mut saw_apply_trace = false;
    for (_, doc) in &batches {
        let raw = doc.to_string();
        assert!(!raw.contains("SENTINEL_WORKER_PROMPT_XYZ"), "{raw}");
        assert!(!raw.contains(worker_token), "{raw}");
        assert!(!raw.contains("worker-secret-hdr"), "{raw}");
        for span in doc["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(name) = span["name"].as_str() {
                span_names.push(name.to_owned());
            }
            if span["traceId"] == caller_trace_id {
                saw_hook_trace = true;
            }
            if span["traceId"] == apply_tid {
                saw_apply_trace = true;
            }
        }
    }
    assert!(saw_hook_trace, "missing hook trace_id");
    assert!(
        saw_apply_trace,
        "missing extraction trace_id matching engine apply"
    );
    for expected in ["worker.hook", "worker.extract", "worker.engine_write"] {
        assert!(
            span_names.iter().any(|n| n == expected),
            "missing `{expected}` in {span_names:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&state_dir);
}
