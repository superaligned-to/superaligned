#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use bfm::Client;
use bfm_worker::llm::{
    ExtractFuture, ExtractedAlias, ExtractedMemory, ExtractionInput, ExtractionPlan, Extractor,
};
use bfm_worker::processor::Processor;
use bfm_worker::queue::{BufferedTurn, Enqueued, NewItem, Status, WorkerStore};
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
    format!("{prefix}_{:x}_{}", nanos & 0xffff_ffff, COUNTER.fetch_add(1, Ordering::SeqCst))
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
struct RecordedCall {
    method: String,
    path: String,
    auth: Option<String>,
    on_behalf_of: Option<String>,
    body: Value,
}

#[derive(Clone, Default)]
struct MockState {
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    forbid_on_behalf_of: Arc<Mutex<Option<String>>>,
}

fn record(state: &MockState, method: &str, path: String, headers: &HeaderMap, body: Value) {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let on_behalf_of = headers
        .get("bfm-on-behalf-of")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if let Ok(mut guard) = state.calls.lock() {
        guard.push(RecordedCall {
            method: method.to_owned(),
            path,
            auth,
            on_behalf_of,
            body,
        });
    }
}

fn is_forbidden(state: &MockState, headers: &HeaderMap) -> bool {
    let obo = headers
        .get("bfm-on-behalf-of")
        .and_then(|v| v.to_str().ok());
    state
        .forbid_on_behalf_of
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .is_some_and(|bad| obo == Some(bad.as_str()))
}

async fn spawn_mock_engine() -> (String, MockState) {
    let state = MockState::default();
    let router = Router::new()
        .route(
            "/v1/graphs/{graph}/source-turns",
            post(
                |State(st): State<MockState>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    record(&st, "POST", format!("/v1/graphs/{graph}/source-turns"), &headers, body);
                    if is_forbidden(&st, &headers) {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "origin token revoked" })),
                        );
                    }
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
                                "at": "2026-11-27T00:00:00Z",
                                "text": "hello"
                            }
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/ontology",
            get(
                |State(st): State<MockState>,
                 Path(graph): Path<String>,
                 headers: HeaderMap| async move {
                    record(
                        &st,
                        "GET",
                        format!("/v1/graphs/{graph}/ontology"),
                        &headers,
                        Value::Null,
                    );
                    if is_forbidden(&st, &headers) {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "origin token revoked" })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "name": graph,
                            "node_types": [],
                            "edge_types": []
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/extraction/snapshot",
            get(
                |State(st): State<MockState>,
                 Path(graph): Path<String>,
                 headers: HeaderMap| async move {
                    record(
                        &st,
                        "GET",
                        format!("/v1/graphs/{graph}/extraction/snapshot"),
                        &headers,
                        Value::Null,
                    );
                    if is_forbidden(&st, &headers) {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "origin token revoked" })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "graph": graph,
                            "revision": 1,
                            "asOf": "2026-11-27T12:00:00Z",
                            "asOfMs": 1795694400000.0,
                            "corpus": [],
                            "entities": [],
                            "aliases": []
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/mutate",
            post(
                |State(st): State<MockState>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    record(&st, "POST", format!("/v1/graphs/{graph}/mutate"), &headers, body);
                    if is_forbidden(&st, &headers) {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(json!({ "error": "origin token revoked" })),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({
                            "revision": 2,
                            "idempotent_replay": false,
                            "results": [{
                                "kind": "written",
                                "id": "mem-1",
                                "superseded_ids": []
                            }]
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/nodes/{id}/recurrence",
            post(
                |State(st): State<MockState>,
                 Path((graph, id)): Path<(String, String)>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    record(
                        &st,
                        "POST",
                        format!("/v1/graphs/{graph}/nodes/{id}/recurrence"),
                        &headers,
                        body,
                    );
                    (
                        StatusCode::OK,
                        Json(json!({
                            "id": id,
                            "recurrence": {
                                "count": 2,
                                "firstSeen": "2026-11-26T00:00:00Z",
                                "lastSeen": "2026-11-27T00:00:00Z"
                            }
                        })),
                    )
                },
            ),
        )
        .route(
            "/v1/graphs/{graph}/aliases",
            post(
                |State(st): State<MockState>,
                 Path(graph): Path<String>,
                 headers: HeaderMap,
                 Json(body): Json<Value>| async move {
                    record(&st, "POST", format!("/v1/graphs/{graph}/aliases"), &headers, body);
                    (
                        StatusCode::OK,
                        Json(json!({
                            "graph": graph,
                            "committed": 1,
                            "entries": [{
                                "from": "k8s",
                                "to": "Kubernetes",
                                "verdict": "same",
                                "at": "2026-11-27T00:00:00Z",
                                "reason": "abbreviation"
                            }]
                        })),
                    )
                },
            ),
        )
        .with_state(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind mock server: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("mock local_addr: {e}"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), state)
}

struct RichExtractor;

impl Extractor for RichExtractor {
    fn extract<'a>(&'a self, input: &'a ExtractionInput) -> ExtractFuture<'a> {
        Box::pin(async move {
            Ok(ExtractionPlan {
                memories: vec![ExtractedMemory {
                    content: input.content.clone(),
                    category: "decision".to_owned(),
                    entity_ref: Some("deploy".to_owned()),
                    tags: vec!["ops".to_owned()],
                    valid_at: None,
                }],
                recurrences: vec!["node-existing-1".to_owned()],
                aliases: vec![ExtractedAlias {
                    from: "k8s".to_owned(),
                    to: "Kubernetes".to_owned(),
                    same: true,
                    reason: Some("abbreviation".to_owned()),
                }],
                ..ExtractionPlan::default()
            })
        })
    }
}

#[tokio::test]
async fn migrates_legacy_engine_queue_rows_into_worker_schema_without_loss() {
    let Some(url) = database_url() else {
        eprintln!("skipping: BFM_TEST_DATABASE_URL is not set");
        return;
    };
    let admin = admin_client(&url).await;
    let engine_schema = unique_schema("bfm_eng");
    let worker_schema = unique_schema("bfm_wrk");

    // Create a legacy engine schema with an ingest_queue table holding queued, claimed, failed, and done rows.
    admin
        .batch_execute(&format!(
            "create schema \"{engine_schema}\"; \
             create table \"{engine_schema}\".ingest_queue (\
                id bigint generated always as identity primary key, \
                source text not null, kind text not null, external_id text, at text not null, \
                session text, actor text, payload text not null, status text not null default 'queued', \
                attempts bigint not null default 0, claimed_by text, lease_until_ms bigint, \
                not_before_ms bigint not null default 0, last_error text, \
                created_ms bigint not null, updated_ms bigint not null\
             ); \
             insert into \"{engine_schema}\".ingest_queue(source, kind, external_id, at, session, payload, status, created_ms, updated_ms) values \
                ('observe', 'turn', 'ext-1', '2026-11-27T00:00:00Z', 's1', '{{\"content\":\"queued row\"}}', 'queued', 1000, 1000), \
                ('observe', 'turn', 'ext-2', '2026-11-27T00:00:01Z', 's1', '{{\"content\":\"claimed row\"}}', 'claimed', 1001, 1001), \
                ('observe', 'turn', 'ext-3', '2026-11-27T00:00:02Z', 's1', '{{\"content\":\"failed row\"}}', 'failed', 1002, 1002), \
                ('observe', 'turn', 'ext-4', '2026-11-27T00:00:03Z', 's1', '{{}}', 'done', 1003, 1003);"
        ))
        .await
        .unwrap_or_else(|e| panic!("seed legacy queue: {e}"));

    let mut store = WorkerStore::connect(&url, &worker_schema)
        .await
        .unwrap_or_else(|e| panic!("connect worker store: {e}"));
    let report = store
        .migrate_legacy(&engine_schema, "default")
        .await
        .unwrap_or_else(|e| panic!("migrate legacy: {e}"));
    assert_eq!(report.copied, 3);
    assert_eq!(report.drained, 3);

    // Second run is idempotent: 0 copied, 0 drained.
    let report2 = store
        .migrate_legacy(&engine_schema, "default")
        .await
        .unwrap_or_else(|e| panic!("migrate legacy second run: {e}"));
    assert_eq!(report2.copied, 0);
    assert_eq!(report2.drained, 0);

    // Worker schema holds 2 queued (queued + claimed reset to queued) and 1 failed.
    let st = store.stats().await.unwrap_or_else(|e| panic!("stats: {e}"));
    assert_eq!(st.queued, 2);
    assert_eq!(st.claimed, 0);
    assert_eq!(st.failed, 1);

    // Legacy table retains only the already-done row.
    let remaining: i64 = admin
        .query_one(
            &format!("select count(*) from \"{engine_schema}\".ingest_queue"),
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("count legacy: {e}"))
        .get(0);
    assert_eq!(remaining, 1);

    drop_schema(&admin, &engine_schema).await;
    drop_schema(&admin, &worker_schema).await;
}

#[tokio::test]
async fn worker_completes_ingestion_via_sdk_with_on_behalf_of_and_handles_forbidden() {
    let Some(url) = database_url() else {
        eprintln!("skipping: BFM_TEST_DATABASE_URL is not set");
        return;
    };
    let admin = admin_client(&url).await;
    let worker_schema = unique_schema("bfm_wrk_api");
    let store = WorkerStore::connect(&url, &worker_schema)
        .await
        .unwrap_or_else(|e| panic!("connect worker store: {e}"));

    let (base_url, mock) = spawn_mock_engine().await;
    let client = Client::builder(&base_url)
        .bearer("worker-non-admin-token")
        .build()
        .unwrap_or_else(|e| panic!("build sdk client: {e}"));
    let processor = Processor::new(
        client,
        Arc::new(RichExtractor),
        16,
        3,
        60_000,
        1_000,
    );

    // Enqueue one normal item on graph "work" with legacy access shape (containing grants that must NEVER be replayed)
    // and one item whose origin token is revoked (mock returns 403).
    if let Ok(mut guard) = mock.forbid_on_behalf_of.lock() {
        *guard = Some("tok-revoked".to_owned());
    }
    let enq = store
        .enqueue(
            &[
                NewItem {
                    graph: "work".to_owned(),
                    source: "observe".to_owned(),
                    kind: "turn".to_owned(),
                    external_id: Some("obs-100".to_owned()),
                    at: "2026-11-27T12:00:00Z".to_owned(),
                    session: Some("sess-1".to_owned()),
                    actor: None,
                    payload: json!({
                        "sessionKey": "sess-1",
                        "observationId": "obs-100",
                        "role": "user",
                        "content": "Move deploys to Friday",
                        "at": "2026-11-27T12:00:00Z",
                        "access": {
                            "tokenId": "tok-origin-ada",
                            "principal": "ada",
                            "grants": { "all": 31 }
                        }
                    })
                    .to_string(),
                },
                NewItem {
                    graph: "work".to_owned(),
                    source: "observe".to_owned(),
                    kind: "turn".to_owned(),
                    external_id: Some("obs-101".to_owned()),
                    at: "2026-11-27T12:00:01Z".to_owned(),
                    session: Some("sess-1".to_owned()),
                    actor: None,
                    payload: json!({
                        "sessionKey": "sess-1",
                        "observationId": "obs-101",
                        "role": "user",
                        "content": "Should be rejected by engine",
                        "at": "2026-11-27T12:00:01Z",
                        "origin": {
                            "token": "tok-revoked",
                            "principal": "bob"
                        }
                    })
                    .to_string(),
                },
            ],
            10_000,
        )
        .await
        .unwrap_or_else(|e| panic!("enqueue: {e}"));
    assert!(matches!(enq[0], Enqueued::Accepted(_)));
    assert!(matches!(enq[1], Enqueued::Accepted(_)));

    let summary = processor
        .drain_once(&store, 10_500)
        .await
        .unwrap_or_else(|e| panic!("drain_once: {e}"));
    assert_eq!(summary.claimed, 2);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.retried, 0);

    // Check recorded HTTP calls: worker used its own bearer token + BFM-On-Behalf-Of on every call.
    let calls = mock
        .calls
        .lock()
        .unwrap_or_else(|e| panic!("lock calls: {e}"))
        .clone();
    let ada_calls: Vec<&RecordedCall> = calls
        .iter()
        .filter(|c| c.on_behalf_of.as_deref() == Some("tok-origin-ada"))
        .collect();
    assert_eq!(ada_calls.len(), 6);
    assert_eq!(ada_calls[0].method, "POST");
    assert_eq!(ada_calls[0].path, "/v1/graphs/work/source-turns");
    assert_eq!(ada_calls[0].body["session_key"], "sess-1");
    assert_eq!(ada_calls[1].method, "GET");
    assert_eq!(ada_calls[1].path, "/v1/graphs/work/ontology");
    assert_eq!(ada_calls[2].method, "GET");
    assert_eq!(ada_calls[2].path, "/v1/graphs/work/extraction/snapshot");
    assert_eq!(ada_calls[3].method, "POST");
    assert_eq!(ada_calls[3].path, "/v1/graphs/work/mutate");
    assert_eq!(ada_calls[4].method, "POST");
    assert_eq!(ada_calls[4].path, "/v1/graphs/work/nodes/node-existing-1/recurrence");
    assert_eq!(ada_calls[5].method, "POST");
    assert_eq!(ada_calls[5].path, "/v1/graphs/work/aliases");
    for call in &ada_calls {
        assert_eq!(call.auth.as_deref(), Some("Bearer worker-non-admin-token"));
        assert_eq!(call.on_behalf_of.as_deref(), Some("tok-origin-ada"));
    }

    // Check worker-owned ingest_log recorded observed, extraction, and persist stages.
    let logs = store
        .list_logs(Some("work"), 20)
        .await
        .unwrap_or_else(|e| panic!("list_logs: {e}"));
    assert!(logs.iter().any(|l| l.stage == "observed" && l.observation_id == "obs-100"));
    assert!(logs.iter().any(|l| l.stage == "extraction" && l.observation_id == "obs-100"));
    assert!(logs.iter().any(|l| l.stage == "persist" && l.observation_id == "obs-100"));

    // Check signal_buffer push + flush through worker schema.
    let buffered_len = store
        .buffer_push(
            "work",
            "tok-origin-ada",
            "sess-buf",
            &BufferedTurn {
                observation_id: "obs-buf-1".to_owned(),
                role: "user".to_owned(),
                content: "Buffered turn content".to_owned(),
                at: "2026-11-27T12:05:00Z".to_owned(),
                origin_token: "tok-origin-ada".to_owned(),
                origin_principal: "ada".to_owned(),
            },
            20_000,
        )
        .await
        .unwrap_or_else(|e| panic!("buffer_push: {e}"));
    assert_eq!(buffered_len, 1);

    let flushed = processor
        .flush_signal_buffer(&store, 25_000, 10, 30_000)
        .await
        .unwrap_or_else(|e| panic!("flush_signal_buffer: {e}"));
    assert_eq!(flushed, 1);

    let st = store.stats().await.unwrap_or_else(|e| panic!("stats: {e}"));
    assert_eq!(st.done, 1);
    assert_eq!(st.failed, 1);
    assert_eq!(Status::parse("done"), Some(Status::Done));

    drop_schema(&admin, &worker_schema).await;
}
