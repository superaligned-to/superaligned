use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::core::access::{Access, Erase, GraphName, Lifecycle, Read, Write};
use crate::core::compat::Env;
use crate::core::ontology::CreateGraphOntology;
use crate::core::search::vector::encode_f16_le;
use crate::core::types::{MemoryFrontmatter, MemoryStatus, MemoryWrite, SupersessionCause};
use crate::memory::recall::RecallResult;
use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::service::config::{Config, parse_config};
use crate::service::embeddings::indexer::DEFAULT_BACKFILL_BATCH_SIZE;
use crate::service::embeddings::queries::MAX_QUERIES;
use crate::service::embeddings::{EmbeddingRuntime, QueryVectors};
use crate::service::service::{
    ApplyRequest, BatchOp, BatchOpResult, BatchRetractOp, BatchUpdateLifecycleOp, BatchWriteOp,
    GraphServices, MemoryService, ServiceDeps, WriteCondition,
};
use crate::store::port::{MemoryEmbeddingRow, StorageLike};
use crate::store::postgres::{Graphs, PostgresOptions, PostgresStorage, open_postgres_storage};
use crate::store::schema::{BASELINE_STATEMENTS, CREATE_SCHEMA_VERSION_TABLE, CURRENT_VERSION};
use crate::store::testing::temp_dir;

struct MockEmbedder {
    addr: SocketAddr,
    mode: Arc<AtomicUsize>,
    fail_remaining: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    open: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

struct OpenCall(Arc<AtomicUsize>);

impl OpenCall {
    fn new(open: &Arc<AtomicUsize>) -> Self {
        open.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(open))
    }
}

impl Drop for OpenCall {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl MockEmbedder {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind mock embedder: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("local addr: {e}"));
        let mode = Arc::new(AtomicUsize::new(0));
        let fail_remaining = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let mode_bg = Arc::clone(&mode);
        let fail_bg = Arc::clone(&fail_remaining);
        let calls_bg = Arc::clone(&calls);
        let open = Arc::new(AtomicUsize::new(0));
        let open_bg = Arc::clone(&open);

        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mode = Arc::clone(&mode_bg);
                let fail_remaining = Arc::clone(&fail_bg);
                let calls = Arc::clone(&calls_bg);
                let open = Arc::clone(&open_bg);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let mode = Arc::clone(&mode);
                        let fail_remaining = Arc::clone(&fail_remaining);
                        let calls = Arc::clone(&calls);
                        let open = OpenCall::new(&open);
                        async move {
                            let _open = open;
                            calls.fetch_add(1, Ordering::Relaxed);
                            let rem = fail_remaining.load(Ordering::Relaxed);
                            if rem > 0
                                && fail_remaining
                                    .compare_exchange(
                                        rem,
                                        rem - 1,
                                        Ordering::Relaxed,
                                        Ordering::Relaxed,
                                    )
                                    .is_ok()
                            {
                                let resp = Response::builder()
                                    .status(StatusCode::SERVICE_UNAVAILABLE)
                                    .body(Full::new(Bytes::from_static(b"temporary overload")))
                                    .unwrap_or_else(|e| panic!("{e}"));
                                return Ok::<_, Infallible>(resp);
                            }
                            let current = mode.load(Ordering::Relaxed);
                            if current == 1 {
                                let resp = Response::builder()
                                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                                    .body(Full::new(Bytes::from_static(b"embedder down")))
                                    .unwrap_or_else(|e| panic!("{e}"));
                                return Ok::<_, Infallible>(resp);
                            }
                            if current == 3 {
                                let resp = Response::builder()
                                    .status(StatusCode::BAD_REQUEST)
                                    .body(Full::new(Bytes::from_static(b"invalid model")))
                                    .unwrap_or_else(|e| panic!("{e}"));
                                return Ok::<_, Infallible>(resp);
                            }
                            if current == 2 {
                                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            }
                            let bytes = req
                                .into_body()
                                .collect()
                                .await
                                .map(|b| b.to_bytes())
                                .unwrap_or_default();
                            if current == 4 {
                                std::future::pending::<()>().await;
                            }
                            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                            let inputs: Vec<String> = body
                                .get("input")
                                .and_then(Value::as_array)
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect()
                                })
                                .unwrap_or_default();
                            let data: Vec<Value> = inputs
                                .iter()
                                .enumerate()
                                .map(|(idx, text)| {
                                    let vec = semantic_vector(text);
                                    json!({ "index": idx, "embedding": vec })
                                })
                                .collect();
                            let payload =
                                serde_json::to_vec(&json!({ "data": data })).unwrap_or_default();
                            let resp = Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from(payload)))
                                .unwrap_or_else(|e| panic!("{e}"));
                            Ok::<_, Infallible>(resp)
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        Self {
            addr,
            mode,
            fail_remaining,
            calls,
            open,
            task,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }

    fn set_ok(&self) {
        self.mode.store(0, Ordering::Relaxed);
    }

    fn set_error(&self) {
        self.mode.store(1, Ordering::Relaxed);
    }

    fn set_slow(&self) {
        self.mode.store(2, Ordering::Relaxed);
    }

    fn set_bad_request(&self) {
        self.mode.store(3, Ordering::Relaxed);
    }

    fn set_silent(&self) {
        self.mode.store(4, Ordering::Relaxed);
    }

    fn set_transient_failures(&self, count: usize) {
        self.fail_remaining.store(count, Ordering::Relaxed);
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    async fn until_open(&self, calls: usize) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while self.open.load(Ordering::Relaxed) != calls {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{} provider calls are open, not {calls}",
                self.open.load(Ordering::Relaxed)
            )
        });
    }
}

impl Drop for MockEmbedder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn semantic_vector(text: &str) -> Vec<f32> {
    let lower = text.to_lowercase();
    if lower.contains("paddle") && lower.contains("merchant of record") {
        return vec![1.0, 0.0, 0.0, 0.0];
    }
    if lower.contains("billing") && lower.contains("vat compliance") {
        return vec![0.569, 0.25, 0.783, 0.0];
    }
    if lower.contains("abbonamento") && lower.contains("iva") {
        return vec![0.531, 0.30, 0.792, 0.0];
    }
    if lower.contains("product heroes") {
        return vec![0.0, 1.0, 0.0, 0.0];
    }
    if lower.contains("knee hurts") && lower.contains("squatting") {
        return vec![0.25, 0.25, 0.0, 0.935];
    }
    if lower.contains("fly.io")
        || lower.contains("deployment target")
        || lower.contains("hosting platform")
        || lower.contains("ship production")
    {
        return vec![0.98, 0.10, 0.05, 0.0];
    }
    if lower.contains("compress") || lower.contains("archive command") {
        return vec![0.0, 0.0, 0.05, 0.99];
    }
    if lower.contains("tar.gz") && lower.contains("release bundle") {
        return vec![0.10, 0.98, 0.05, 0.0];
    }
    vec![0.0, 0.0, 0.99, 0.05]
}

#[tokio::test]
async fn schema_migrates_v13_to_v14_and_cascades_embeddings_on_erase() {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        return;
    };
    let schema = format!("test_v13_v14_{}", uuid::Uuid::new_v4().simple());
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect pg: {e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!(
            "create schema \"{schema}\"; set search_path to \"{schema}\";"
        ))
        .await
        .unwrap_or_else(|e| panic!("create v13 schema: {e}"));
    client
        .batch_execute(CREATE_SCHEMA_VERSION_TABLE)
        .await
        .unwrap_or_else(|e| panic!("schema_version: {e}"));
    for stmt in &BASELINE_STATEMENTS[..25] {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("baseline v13: {e}"));
    }
    let id_uuid = uuid::Uuid::new_v4().to_string();
    client
        .execute(
            "insert into schema_version(singleton, version, identity) values (true, 13, $1::text::uuid)",
            &[&id_uuid],
        )
        .await
        .unwrap_or_else(|e| panic!("insert v13: {e}"));

    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("migrate 13->14: {e}"));
    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((
            i64::from(CURRENT_VERSION),
            i64::from(CURRENT_VERSION)
        )))
    );

    let storage = Arc::new(store.storage());
    let cfg =
        parse_config(&json!({"database_url": url}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();
    let write_p = access
        .permit::<Write>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut write_m1 =
        BatchWriteOp::new("Production deploys run on Fly.io in Frankfurt.", "decision");
    write_m1.ref_id = Some("m1".to_owned());
    write_m1.workspace = Some("superaligned".to_owned());
    write_m1.condition = WriteCondition::Always;
    let outcome = svc
        .apply_batch(
            Some(write_p),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(write_m1)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: mem_id, .. } = outcome.results[0].clone() else {
        panic!("expected written result");
    };

    let pending = storage
        .list_pending_embeddings("embeddinggemma", None, 16)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].node_id, mem_id);

    let bytes = encode_f16_le(&[1.0, 0.0, 0.0, 0.0]).unwrap_or_default();
    let written = storage
        .upsert_memory_embeddings(&[MemoryEmbeddingRow {
            node_id: mem_id.clone(),
            content_hash: pending[0].content_hash.clone(),
            model_id: "embeddinggemma".to_owned(),
            dims: 4,
            vec: bytes,
        }])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(written, 1);

    let loaded_same = storage
        .load_embeddings("embeddinggemma", std::slice::from_ref(&mem_id))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(loaded_same.len(), 1);
    let loaded_other = storage
        .load_embeddings("other-model", std::slice::from_ref(&mem_id))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(loaded_other.is_empty());

    let stats_other = storage
        .embedding_stats("other-model")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(stats_other.total_live, 1);
    assert_eq!(stats_other.embedded_for_model, 0);
    assert_eq!(stats_other.pending_for_model, 1);
    assert_eq!(stats_other.stale_models, 1);

    let erase_p = access
        .permit::<Erase>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        svc.erase_node(erase_p, &mem_id)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );
    let after_erase = storage
        .load_embeddings("embeddinggemma", std::slice::from_ref(&mem_id))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(after_erase.is_empty());

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn hybrid_recall_recovers_paraphrases_rejects_lexical_traps_and_fails_open() {
    let dir = temp_dir("memory-hybrid-embeddings-");
    let embedder = MockEmbedder::start().await;
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": embedder.base_url(),
                "model": "mock-embed-v1",
                "timeout_ms": 100,
                "min_cosine": 0.45
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let write_p = access
        .permit::<Write>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut write_fly = BatchWriteOp::new(
        "Production services run on Fly.io in Frankfurt.",
        "decision",
    );
    write_fly.ref_id = Some("fly".to_owned());
    write_fly.workspace = Some("superaligned".to_owned());
    write_fly.condition = WriteCondition::Always;
    let mut write_tar = BatchWriteOp::new(
        "Release bundle ships as a signed tar.gz artifact on GitHub.",
        "fact",
    );
    write_tar.ref_id = Some("tar".to_owned());
    write_tar.workspace = Some("superaligned".to_owned());
    write_tar.condition = WriteCondition::Always;
    let outcome = svc
        .apply_batch(
            Some(write_p),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(write_fly), BatchOp::Write(write_tar)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(embedder.calls(), 0);
    let BatchOpResult::Written { id: fly_id, .. } = outcome.results[0].clone() else {
        panic!("expected written result");
    };

    let indexed = svc
        .embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(indexed, 2);

    let status = svc.embeddings().status_for(svc.storage()).await;
    assert!(status.enabled && status.ready);
    assert_eq!(status.embedded, 2);
    assert_eq!(status.pending, 0);
    assert_eq!(status.dims, 4);
    assert!(
        svc.storage()
            .has_embeddings(&svc.embeddings().model_identity())
            .await
            .unwrap_or(false)
    );

    let paraphrase = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "Which hosting platform do we ship production to?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(paraphrase.result.telemetry.vector_used);
    assert!(!paraphrase.result.telemetry.vector_degraded);
    assert!(
        paraphrase
            .result
            .included_memories
            .iter()
            .any(|m| m.id == fly_id),
        "paraphrase must recall Fly.io memory via vector lane"
    );

    let lexical_trap = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "How do I compress a folder into a tar.gz archive command in bash?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(lexical_trap.result.telemetry.vector_used);
    assert!(lexical_trap.result.telemetry.filtered_by_similarity >= 1);
    assert!(
        lexical_trap.result.included_memories.is_empty(),
        "semantic floor must reject off-topic tar.gz lexical trap"
    );

    embedder.set_error();
    let degraded_500 = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String("Fly.io Frankfurt".to_owned())),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!degraded_500.result.telemetry.vector_used);
    assert!(degraded_500.result.telemetry.vector_degraded);
    assert!(
        degraded_500
            .result
            .included_memories
            .iter()
            .any(|m| m.id == fly_id)
    );

    embedder.set_slow();
    let degraded_timeout = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String("Fly.io Frankfurt".to_owned())),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!degraded_timeout.result.telemetry.vector_used);
    assert!(degraded_timeout.result.telemetry.vector_degraded);
    assert!(
        degraded_timeout
            .result
            .included_memories
            .iter()
            .any(|m| m.id == fly_id)
    );

    embedder.set_ok();
    let cleared = svc
        .embeddings()
        .clear_graph("default", svc.storage())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cleared, 2);
}

#[tokio::test]
async fn external_backfill_invalidates_empty_cache_and_lifecycle_evicts_stale_vectors() {
    let dir = temp_dir("memory-embeddings-cache-");
    let embedder = MockEmbedder::start().await;
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": embedder.base_url(),
                "model": "mock-embed-v1",
                "timeout_ms": 200,
                "min_cosine": 0.45
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let svc_reader = MemoryService::open(ServiceDeps::new(cfg.clone(), Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let external_runtime = EmbeddingRuntime::new(cfg.embeddings.clone());
    let access = Access::full("local");
    let graph = GraphName::default();

    let mut write_fly = BatchWriteOp::new(
        "Production services run on Fly.io in Frankfurt.",
        "decision",
    );
    write_fly.workspace = Some("superaligned".to_owned());
    let mut write_other = BatchWriteOp::new("Release artifacts ship as tarballs.", "fact");
    write_other.workspace = Some("superaligned".to_owned());
    let applied = svc_reader
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(write_fly), BatchOp::Write(write_other)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: fly_id, .. } = applied.results[0].clone() else {
        panic!("expected written fly_id");
    };
    let BatchOpResult::Written { id: other_id, .. } = applied.results[1].clone() else {
        panic!("expected written other_id");
    };

    let before = recall(
        &svc_reader,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "Which hosting platform do we ship production to?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!before.result.telemetry.vector_used);
    assert!(before.result.telemetry.vector_degraded);

    let backfilled = external_runtime
        .backfill_once("default", svc_reader.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(backfilled, 2);

    let after = recall(
        &svc_reader,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "Which hosting platform do we ship production to?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(after.result.telemetry.vector_used);
    assert!(!after.result.telemetry.vector_degraded);
    assert!(
        after
            .result
            .included_memories
            .iter()
            .any(|m| m.id == fly_id),
        "reader service must reload embeddings added by external backfill"
    );

    svc_reader
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![
                    BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                        target_id: fly_id.clone(),
                        status: Some(MemoryStatus::Retired),
                        ..Default::default()
                    }),
                    BatchOp::Retract(BatchRetractOp::new(
                        other_id.clone(),
                        SupersessionCause::Direct,
                    )),
                ],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        svc_reader
            .storage()
            .load_embeddings(
                &svc_reader.embeddings().model_identity(),
                &[fly_id.clone(), other_id.clone()],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_empty(),
        "retired and retracted memories must not be searchable"
    );

    let calls_before = embedder.calls();
    let after_evict = recall(
        &svc_reader,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "Which hosting platform do we ship production to?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        embedder.calls(),
        calls_before,
        "a graph with no live vectors must not call embed_query"
    );
    assert!(after_evict.result.included_memories.is_empty());

    let mut archive_op = BatchWriteOp::new("Temporary archived note.", "fact");
    archive_op.workspace = Some("superaligned".to_owned());
    let archived_write = svc_reader
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(archive_op)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: arch_id, .. } = archived_write.results[0].clone() else {
        panic!("expected written arch_id");
    };
    assert_eq!(
        svc_reader
            .embeddings()
            .backfill_once("default", svc_reader.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        1
    );
    svc_reader
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                    target_id: arch_id.clone(),
                    status: Some(MemoryStatus::Archived),
                    ..Default::default()
                })],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let model = svc_reader.embeddings().model_identity();
    assert!(
        svc_reader
            .storage()
            .load_embeddings(&model, std::slice::from_ref(&arch_id))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_empty()
    );
    assert!(
        !svc_reader
            .storage()
            .has_embeddings(&model)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );
}

#[tokio::test]
async fn drop_graph_clears_vectors_across_recreate() {
    let dir = temp_dir("memory-embeddings-drop-");
    let embedder = MockEmbedder::start().await;
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": embedder.base_url(),
                "model": "mock-embed-v1",
                "timeout_ms": 200,
                "min_cosine": 0.45
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let services = GraphServices::new(
        Arc::clone(&graphs),
        ServiceDeps::new(cfg, Arc::new(dir.storage())),
    );
    let gname = format!("gd{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
    services
        .create_graph(&gname, CreateGraphOntology::None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let g_svc = services.get(&gname).await.unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let g_id = GraphName::parse(&gname).unwrap_or_else(|| panic!("valid graph"));

    let write_op = BatchWriteOp::new("Production services run on Fly.io in Frankfurt.", "fact");
    g_svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&g_id)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(write_op)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        services
            .embeddings()
            .backfill_once(&gname, g_svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        1
    );
    let model = services.embeddings().model_identity();
    assert!(
        g_svc
            .storage()
            .has_embeddings(&model)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );

    assert!(
        services
            .drop_graph(&gname)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );

    services
        .create_graph(&gname, CreateGraphOntology::None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let recreated = services.get(&gname).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(
        !recreated
            .storage()
            .has_embeddings(&model)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );
}

#[tokio::test]
async fn qwen3_zero_word_overlap_and_cross_lingual_recall_with_default_thresholds() {
    let dir = temp_dir("memory-qwen3-semantic-");
    let embedder = MockEmbedder::start().await;
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "ollama",
                "base_url": embedder.base_url(),
                "model": "qwen3-embedding:0.6b"
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.embeddings.effective_timeout_ms(), 20_000);
    assert!((cfg.embeddings.min_cosine - 0.48).abs() < 1e-9);

    let storage = Arc::new(dir.storage());
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let status_before = svc.embeddings().status_for(svc.storage()).await;
    assert_eq!(status_before.timeout_ms, 20_000);

    let mut write_paddle = BatchWriteOp::new(
        "We use Paddle as our Merchant of Record for SaaS checkout and recurring plans.",
        "decision",
    );
    write_paddle.workspace = Some("superaligned".to_owned());
    write_paddle.condition = WriteCondition::Always;
    let mut write_ph1 = BatchWriteOp::new(
        "Product Heroes nostro evento a Milano con ospiti e programma.",
        "fact",
    );
    write_ph1.workspace = Some("superaligned".to_owned());
    write_ph1.condition = WriteCondition::Always;
    let mut write_ph2 = BatchWriteOp::new(
        "Product Heroes posto riservato per il workshop di novembre.",
        "fact",
    );
    write_ph2.workspace = Some("superaligned".to_owned());
    write_ph2.condition = WriteCondition::Always;
    let mut write_ph3 = BatchWriteOp::new(
        "Product Heroes nostro gruppo locale organizza incontri mensili.",
        "fact",
    );
    write_ph3.workspace = Some("superaligned".to_owned());
    write_ph3.condition = WriteCondition::Always;

    let applied = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![
                    BatchOp::Write(write_paddle),
                    BatchOp::Write(write_ph1),
                    BatchOp::Write(write_ph2),
                    BatchOp::Write(write_ph3),
                ],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: paddle_id, .. } = applied.results[0].clone() else {
        panic!("expected written paddle_id");
    };

    let indexed = svc
        .embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(indexed, 4);

    let en = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "who handles our billing, subscriptions, and VAT compliance?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(en.result.telemetry.vector_used);
    assert_eq!(
        en.result.included_memories.first().map(|m| m.id.as_str()),
        Some(paddle_id.as_str()),
        "zero-word-overlap EN query must rank Paddle #1 at default min_relevance"
    );

    let it_default = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "chi vende il nostro abbonamento e versa l'IVA al posto nostro".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(it_default.result.telemetry.vector_used);
    assert_eq!(
        it_default
            .result
            .included_memories
            .first()
            .map(|m| m.id.as_str()),
        Some(paddle_id.as_str()),
        "cross-lingual IT query must rank Paddle #1 at default min_relevance"
    );

    let zero_overrides = RecallOverrides {
        min_relevance: Some(0.0),
        ..RecallOverrides::default()
    };
    let it_zero = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "chi vende il nostro abbonamento e versa l'IVA al posto nostro".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: zero_overrides,
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        it_zero
            .result
            .included_memories
            .first()
            .map(|m| m.id.as_str()),
        Some(paddle_id.as_str()),
        "cross-lingual IT query must still rank Paddle #1 at min_relevance=0"
    );

    let neg = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "the doctor said my knee hurts when squatting".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(neg.result.telemetry.vector_used);
    assert!(
        neg.result.included_memories.is_empty(),
        "negative query must still return zero memories at default min_relevance"
    );
}

#[tokio::test]
async fn query_embeddings_retry_transient_errors_and_fail_fast_on_client_error() {
    let dir = temp_dir("memory-embeddings-retry-");
    let embedder = MockEmbedder::start().await;
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": embedder.base_url(),
                "model": "mock-embed-v1",
                "timeout_ms": 2000,
                "min_cosine": 0.45
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let storage = Arc::new(dir.storage());
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::clone(&storage)))
        .unwrap_or_else(|e| panic!("{e}"));
    let access = Access::full("local");
    let graph = GraphName::default();

    let mut write_fly = BatchWriteOp::new(
        "Production services run on Fly.io in Frankfurt.",
        "decision",
    );
    write_fly.workspace = Some("superaligned".to_owned());
    let applied = svc
        .apply_batch(
            Some(
                access
                    .permit::<Write>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: None,
                operations: vec![BatchOp::Write(write_fly)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: fly_id, .. } = applied.results[0].clone() else {
        panic!("expected written fly_id");
    };
    assert_eq!(
        svc.embeddings()
            .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        1
    );

    let before_transient = embedder.calls();
    embedder.set_transient_failures(2);
    let recovered = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(
                "Which hosting platform do we ship production to?".to_owned(),
            )),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(recovered.result.telemetry.vector_used);
    assert!(!recovered.result.telemetry.vector_degraded);
    assert_eq!(embedder.calls() - before_transient, 3);
    assert!(
        recovered
            .result
            .included_memories
            .iter()
            .any(|m| m.id == fly_id)
    );

    let before_bad = embedder.calls();
    embedder.set_bad_request();
    let bad_req = recall(
        &svc,
        access
            .permit::<Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String("Fly.io Frankfurt".to_owned())),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!bad_req.result.telemetry.vector_used);
    assert!(bad_req.result.telemetry.vector_degraded);
    assert_eq!(
        embedder.calls() - before_bad,
        1,
        "non-retryable HTTP 400 must not retry"
    );
}

fn query_config(embedder: &MockEmbedder, database_url: &str, model: &str) -> Config {
    parse_config(
        &json!({
            "database_url": database_url,
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": embedder.base_url(),
                "model": model,
                "timeout_ms": 20000,
                "min_cosine": 0.45
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

fn query_runtime(embedder: &MockEmbedder, model: &str) -> Arc<EmbeddingRuntime> {
    let cfg = query_config(embedder, "postgres://unused/unused", model);
    Arc::new(EmbeddingRuntime::new(cfg.embeddings))
}

fn soon() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(20)
}

async fn until_called(embedder: &MockEmbedder, calls: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while embedder.calls() < calls {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the provider was called {} times", embedder.calls()));
}

#[tokio::test]
async fn identical_queries_share_one_provider_call_and_a_repeat_makes_none() {
    let embedder = MockEmbedder::start().await;
    let runtime = query_runtime(&embedder, "mock-embed-v1");
    let queries = QueryVectors::default();
    embedder.set_slow();
    let asked = futures_util::future::join_all(
        (0..10).map(|_| queries.embed(&runtime, "hosting platform", soon())),
    )
    .await;
    let direct = runtime
        .embed_query("hosting platform")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(embedder.calls(), 2);
    for answer in asked {
        assert_eq!(answer.as_deref(), Ok(direct.as_slice()));
    }
    let repeat = queries.embed(&runtime, "hosting platform", soon()).await;
    assert_eq!(repeat.as_deref(), Ok(direct.as_slice()));
    assert_eq!(embedder.calls(), 2);

    let _ = queries.embed(&runtime, "Hosting platform", soon()).await;
    assert_eq!(embedder.calls(), 3);
    let other_model = query_runtime(&embedder, "mock-embed-v2");
    let _ = queries
        .embed(&other_model, "hosting platform", soon())
        .await;
    assert_eq!(embedder.calls(), 4);
    let other_graph = QueryVectors::default();
    let _ = other_graph
        .embed(&runtime, "hosting platform", soon())
        .await;
    assert_eq!(embedder.calls(), 5);
}

#[tokio::test]
async fn a_failed_query_embedding_reaches_every_waiter_and_is_never_remembered() {
    let embedder = MockEmbedder::start().await;
    let runtime = query_runtime(&embedder, "mock-embed-v1");
    let queries = QueryVectors::default();
    embedder.set_bad_request();
    let (first, second) = tokio::join!(
        queries.embed(&runtime, "hosting platform", soon()),
        queries.embed(&runtime, "hosting platform", soon())
    );
    assert!(first.is_err_and(|e| e.contains("invalid model")));
    assert!(second.is_err_and(|e| e.contains("invalid model")));
    assert_eq!(embedder.calls(), 1);

    embedder.set_ok();
    assert!(
        queries
            .embed(&runtime, "hosting platform", soon())
            .await
            .is_ok()
    );
    assert_eq!(embedder.calls(), 2);
}

#[tokio::test]
async fn a_cancelled_first_caller_does_not_fail_the_others() {
    let embedder = MockEmbedder::start().await;
    let runtime = query_runtime(&embedder, "mock-embed-v1");
    let queries = Arc::new(QueryVectors::default());
    embedder.set_slow();
    let ask = || {
        let (queries, runtime) = (Arc::clone(&queries), Arc::clone(&runtime));
        tokio::spawn(async move { queries.embed(&runtime, "hosting platform", soon()).await })
    };
    let first = ask();
    until_called(&embedder, 1).await;
    let second = ask();
    tokio::task::yield_now().await;
    first.abort();
    assert!(first.await.is_err_and(|e| e.is_cancelled()));
    let answer = second.await.unwrap_or_else(|e| panic!("{e}"));
    assert!(answer.is_ok(), "{answer:?}");
    assert_eq!(embedder.calls(), 1);
}

#[tokio::test]
async fn a_provider_call_ends_when_its_last_waiter_gives_up() {
    let embedder = MockEmbedder::start().await;
    let runtime = query_runtime(&embedder, "mock-embed-v1");
    let queries = Arc::new(QueryVectors::default());
    embedder.set_silent();
    let ask = |text: String| {
        let (queries, runtime) = (Arc::clone(&queries), Arc::clone(&runtime));
        tokio::spawn(async move { queries.embed(&runtime, &text, soon()).await })
    };
    let alone: Vec<_> = (0..60).map(|i| ask(format!("query {i}"))).collect();
    let shared = ask("shared".to_owned());
    let last = ask("shared".to_owned());
    embedder.until_open(61).await;
    for waiter in alone.iter().chain([&shared]) {
        waiter.abort();
    }
    embedder.until_open(1).await;
    last.abort();
    assert!(last.await.is_err_and(|e| e.is_cancelled()));

    embedder.set_ok();
    let again = queries.embed(&runtime, "shared", soon()).await;
    assert!(again.is_ok(), "{again:?}");
    embedder.until_open(0).await;
    assert_eq!(embedder.calls(), 62);
}

#[tokio::test]
async fn the_least_recently_used_query_vector_is_dropped_first() {
    let embedder = MockEmbedder::start().await;
    let runtime = query_runtime(&embedder, "mock-embed-v1");
    let queries = QueryVectors::default();
    for i in 0..MAX_QUERIES {
        let _ = queries.embed(&runtime, &format!("query {i}"), soon()).await;
    }
    let _ = queries.embed(&runtime, "query 0", soon()).await;
    assert_eq!(embedder.calls(), MAX_QUERIES);
    let _ = queries.embed(&runtime, "one too many", soon()).await;
    let _ = queries.embed(&runtime, "query 0", soon()).await;
    assert_eq!(embedder.calls(), MAX_QUERIES + 1);
    let _ = queries.embed(&runtime, "query 1", soon()).await;
    assert_eq!(embedder.calls(), MAX_QUERIES + 2);
}

async fn write_fly<S: StorageLike + 'static>(svc: &MemoryService<S>) {
    let access = Access::full("local");
    let mut write = BatchWriteOp::new(
        "Production services run on Fly.io in Frankfurt.",
        "decision",
    );
    write.workspace = Some("superaligned".to_owned());
    svc.apply_batch(
        Some(
            access
                .permit::<Write>(&GraphName::default())
                .unwrap_or_else(|e| panic!("{e}")),
        ),
        None,
        &ApplyRequest {
            idempotency_key: None,
            session_key: None,
            agent: None,
            operations: vec![BatchOp::Write(write)],
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
}

async fn ask_hosting<S: StorageLike + 'static>(svc: &MemoryService<S>) -> RecallResult {
    ask(svc, "Which hosting platform do we ship production to?").await
}

async fn ask<S: StorageLike + 'static>(svc: &MemoryService<S>, prompt: &str) -> RecallResult {
    let access = Access::full("local");
    recall(
        svc,
        access
            .permit::<Read>(&GraphName::default())
            .unwrap_or_else(|e| panic!("{e}")),
        &RecallIn {
            prompt: Some(Value::String(prompt.to_owned())),
            workspace: Some("superaligned".to_owned()),
            with_memories: true,
            overrides: RecallOverrides::default(),
            session_key: None,
            as_of: None,
            principal: None,
            agent: None,
            agent_id: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"))
    .result
}

#[tokio::test]
async fn recall_asks_the_provider_once_per_text_and_never_for_a_graph_without_vectors() {
    let dir = temp_dir("memory-query-vectors-");
    let embedder = MockEmbedder::start().await;
    let cfg = query_config(&embedder, &dir.database_url(), "mock-embed-v1");
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::new(dir.storage())))
        .unwrap_or_else(|e| panic!("{e}"));
    write_fly(&svc).await;

    let without = ask_hosting(&svc).await;
    assert!(without.telemetry.vector_degraded);
    assert_eq!(embedder.calls(), 0);

    svc.embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(embedder.calls(), 1);
    let first = ask_hosting(&svc).await;
    assert!(first.telemetry.vector_used);
    assert_eq!(first.included_memories.len(), 1);
    assert_eq!(embedder.calls(), 2);
    let repeat = ask_hosting(&svc).await;
    assert!(repeat.telemetry.vector_used);
    assert_eq!(repeat.included_memories.len(), 1);
    assert_eq!(embedder.calls(), 2);

    svc.clear_embeddings()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    svc.embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(embedder.calls(), 3);
    assert!(ask_hosting(&svc).await.telemetry.vector_used);
    assert_eq!(embedder.calls(), 4);
}

#[tokio::test]
async fn recalls_given_up_leave_no_provider_call_open() {
    let dir = temp_dir("memory-query-given-up-");
    let embedder = MockEmbedder::start().await;
    let cfg = query_config(&embedder, &dir.database_url(), "mock-embed-v1");
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::new(dir.storage())))
        .unwrap_or_else(|e| panic!("{e}"));
    write_fly(&svc).await;
    svc.embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    embedder.set_silent();
    let svc = Arc::new(svc);
    let recalls: Vec<_> = (0..40)
        .map(|i| {
            let svc = Arc::clone(&svc);
            tokio::spawn(async move { ask(&svc, &format!("Which hosting platform {i}?")).await })
        })
        .collect();
    embedder.until_open(40).await;
    for recall in &recalls {
        recall.abort();
    }
    embedder.until_open(0).await;
    assert_eq!(embedder.calls(), 41);
}

#[tokio::test]
async fn recall_answers_from_words_while_the_provider_stays_silent_and_keeps_one_call() {
    let dir = temp_dir("memory-query-silent-");
    let embedder = MockEmbedder::start().await;
    let cfg = query_config(&embedder, &dir.database_url(), "mock-embed-v1");
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::new(dir.storage())))
        .unwrap_or_else(|e| panic!("{e}"));
    write_fly(&svc).await;
    svc.embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let at = "2026-03-01T00:00:02.000Z";
    let mut turn = MemoryFrontmatter::new("mem-turn", "fact", at, at, "s1", "default");
    turn.set("agent", "codex");
    turn.set("threadId", "s1");
    turn.set("observedAt", "2026-03-01T00:00:00.000Z");
    svc.storage()
        .write_memory(MemoryWrite {
            frontmatter: turn,
            content: "Is production on Fly.io in Frankfurt?".to_owned(),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    embedder.set_silent();
    let asked = std::time::Instant::now();
    let answers = futures_util::future::join_all(
        ["Fly.io Frankfurt", "production in Frankfurt"].map(|prompt| ask(&svc, prompt)),
    )
    .await;
    let took = asked.elapsed();
    assert!(took < std::time::Duration::from_secs(8), "{took:?}");
    for out in answers {
        assert!(out.telemetry.vector_degraded && !out.telemetry.vector_used);
        assert!(
            out.included_memories.iter().any(|m| m.id != "mem-turn"),
            "{:?}",
            out.included_memories
        );
    }
    embedder.until_open(1).await;
}

#[tokio::test]
async fn a_vector_that_comes_after_the_wait_serves_the_next_recall() {
    let embedder = MockEmbedder::start().await;
    let runtime = query_runtime(&embedder, "mock-embed-v1");
    let queries = QueryVectors::default();
    embedder.set_slow();
    let brief = std::time::Instant::now() + std::time::Duration::from_millis(50);
    let late = queries.embed(&runtime, "hosting platform", brief).await;
    assert!(late.is_err(), "{late:?}");
    let next = queries.embed(&runtime, "hosting platform", soon()).await;
    assert!(next.is_ok(), "{next:?}");
    assert_eq!(embedder.calls(), 1);
}

#[tokio::test]
async fn recall_checks_its_memories_while_the_provider_call_is_in_flight() {
    let dir = temp_dir("memory-query-overlap-");
    let embedder = MockEmbedder::start().await;
    let cfg = query_config(&embedder, &dir.database_url(), "mock-embed-v1");
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    let wall_ms = Arc::clone(&deps.clock.wall_ms);
    let calls = Arc::clone(&embedder.calls);
    let seen_while_checking = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&seen_while_checking);
    let runtime_thread = std::thread::current().id();
    deps.clock.wall_ms = Arc::new(move || {
        if std::thread::current().id() != runtime_thread {
            let waiting = std::time::Instant::now();
            while calls.load(Ordering::Relaxed) < 2 && waiting.elapsed().as_secs() < 5 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            seen.store(calls.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        wall_ms()
    });
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    write_fly(&svc).await;
    svc.embeddings()
        .backfill_once("default", svc.storage(), DEFAULT_BACKFILL_BATCH_SIZE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(embedder.calls(), 1);

    embedder.set_slow();
    let out = ask_hosting(&svc).await;
    assert!(out.telemetry.vector_used);
    assert_eq!(out.included_memories.len(), 1);
    assert_eq!(seen_while_checking.load(Ordering::Relaxed), 2);
}

#[tokio::test]
async fn recalls_at_once_check_their_memories_on_no_more_threads_than_cores() {
    let dir = temp_dir("memory-seeding-turns-");
    let cfg = parse_config(&json!({"database_url": dir.database_url()}), &Env::new())
        .unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    let wall_ms = Arc::clone(&deps.clock.wall_ms);
    let (running, most) = (AtomicUsize::new(0), Arc::new(AtomicUsize::new(0)));
    let seen = Arc::clone(&most);
    let runtime_thread = std::thread::current().id();
    deps.clock.wall_ms = Arc::new(move || {
        if std::thread::current().id() != runtime_thread {
            seen.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(50));
            running.fetch_sub(1, Ordering::SeqCst);
        }
        wall_ms()
    });
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));
    write_fly(&svc).await;
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let answers = futures_util::future::join_all((0..cores * 3).map(|_| ask_hosting(&svc))).await;
    assert_eq!(answers.len(), cores * 3);
    let most = most.load(Ordering::SeqCst);
    assert!((1..=cores).contains(&most), "{most} of {cores}");
}

fn embedding_cfg(url: String, embedder: &MockEmbedder) -> Config {
    parse_config(
        &json!({
            "database_url": url,
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": embedder.base_url(),
                "model": "mock-embed-v1",
                "timeout_ms": 200
            }
        }),
        &Env::new(),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

async fn save(storage: &PostgresStorage, graph: &str, id: &str) {
    let at = "2026-03-01T00:00:00.000Z";
    storage
        .write_memory(MemoryWrite {
            frontmatter: MemoryFrontmatter::new(id, "fact", at, at, "test", graph),
            content: format!("Note {id}"),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

async fn embed_all(runtime: &EmbeddingRuntime, storage: &PostgresStorage, batch: usize) -> usize {
    let mut done = 0;
    loop {
        match runtime.backfill_once("default", storage, batch).await {
            Ok(0) => return done,
            Ok(n) => done += n,
            Err(e) => panic!("{e}"),
        }
    }
}

async fn waiting(runtime: &EmbeddingRuntime, storage: &PostgresStorage) -> u64 {
    runtime.status_for(storage).await.pending
}

#[tokio::test]
async fn after_a_save_only_later_changes_are_searched_until_the_next_full_scan() {
    let dir = temp_dir("memory-embeddings-recent-");
    let embedder = MockEmbedder::start().await;
    let runtime = EmbeddingRuntime::new(embedding_cfg(dir.database_url(), &embedder).embeddings);
    let storage = dir.storage();
    for id in ["mem-1", "mem-2"] {
        save(&storage, "default", id).await;
    }
    assert_eq!(embed_all(&runtime, &storage, 32).await, 2);
    let scanned = std::time::Instant::now();

    let (other, driver) =
        crate::store::tests_support::connect(&crate::store::testing::database_url()).await;
    let schema = dir.schema();
    for sql in [
        format!(
            "insert into {schema}.node_ids(id) values ('mem-overlooked'); \
             insert into {schema}.nodes(id, revision_from, type, content) \
             values ('mem-overlooked', 1, 'fact', 'Behind the mark')"
        ),
        format!("begin; lock table {schema}.memory_embeddings in access exclusive mode"),
    ] {
        other
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let idle = runtime.backfill_once("default", &storage, 32);
    let idle = tokio::time::timeout(std::time::Duration::from_secs(4), idle)
        .await
        .unwrap_or_else(|_| panic!("an unchanged graph was scanned"));
    assert_eq!(idle, Ok(0));
    other
        .batch_execute("rollback")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(other);
    let _ = driver.await;

    save(&storage, "default", "mem-3").await;
    assert_eq!(embed_all(&runtime, &storage, 32).await, 1);
    if scanned.elapsed() < std::time::Duration::from_secs(5) {
        assert_eq!(waiting(&runtime, &storage).await, 1);
    }

    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert_eq!(embed_all(&runtime, &storage, 32).await, 1);
    assert_eq!(waiting(&runtime, &storage).await, 0);
}

#[tokio::test]
async fn no_memory_stays_without_a_vector_when_indexing_stops_or_another_engine_writes() {
    let dir = temp_dir("memory-embeddings-halfway-");
    let embedder = MockEmbedder::start().await;
    let cfg = embedding_cfg(dir.database_url(), &embedder).embeddings;
    let (first, second) = (
        EmbeddingRuntime::new(cfg.clone()),
        EmbeddingRuntime::new(cfg.clone()),
    );
    let storage = dir.storage();
    let mut saved = 0;
    for round in 0..3 {
        for _ in 0..5 {
            saved += 1;
            save(&storage, "default", &format!("mem-{saved}")).await;
        }
        assert_eq!(first.backfill_once("default", &storage, 2).await, Ok(2));
        embedder.set_error();
        assert!(first.backfill_once("default", &storage, 2).await.is_err());
        saved += 1;
        save(&storage, "default", &format!("mem-{saved}")).await;
        embedder.set_ok();
        assert_eq!(embed_all(&first, &storage, 2).await, 4, "round {round}");
        assert_eq!(waiting(&first, &storage).await, 0);
    }

    saved += 1;
    save(&storage, "default", &format!("mem-{saved}")).await;
    assert_eq!(embed_all(&second, &storage, 32).await, 1);
    assert_eq!(embed_all(&first, &storage, 32).await, 0);
    second
        .clear_graph("default", &storage)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(embed_all(&first, &storage, 32).await, saved);

    let mut other_model = cfg;
    other_model.model = "mock-embed-v2".to_owned();
    let deployed = EmbeddingRuntime::new(other_model);
    assert_eq!(embed_all(&deployed, &storage, 32).await, saved);
    assert_eq!(embed_all(&first, &storage, 32).await, saved);
    assert_eq!(embed_all(&deployed, &storage, 32).await, saved);
    assert_eq!(waiting(&deployed, &storage).await, 0);
}

#[tokio::test]
async fn a_save_wakes_the_indexer_for_its_own_graph_only() {
    let dir = temp_dir("memory-embeddings-wake-");
    let embedder = MockEmbedder::start().await;
    let cfg = embedding_cfg(dir.database_url(), &embedder);
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let services = Arc::new(GraphServices::new(
        Arc::clone(&graphs),
        ServiceDeps::new(cfg, Arc::new(dir.storage())),
    ));
    let mut open = Vec::new();
    for name in ["busy", "saved"] {
        services
            .create_graph(name, CreateGraphOntology::None)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let svc = services.get(name).await.unwrap_or_else(|e| panic!("{e}"));
        save(svc.storage(), name, "mem-1").await;
        open.push(svc);
    }
    let runtime = Arc::clone(services.embeddings());
    let embedded = async |svc: &MemoryService<PostgresStorage>, want: u64| {
        for _ in 0..200 {
            if runtime.status_for(svc.storage()).await.embedded == want {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    };
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let task = Arc::clone(&runtime).spawn_background_loop(Arc::clone(&services), stopped);
    for svc in &open {
        assert!(embedded(svc, 1).await);
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    let (other, driver) =
        crate::store::tests_support::connect(&crate::store::testing::database_url()).await;
    let busy = open[0].storage();
    save(busy, "busy", "mem-2").await;
    other
        .batch_execute(&format!(
            "begin; lock table {0}_g_busy.memory_embeddings, {0}_g_busy.embedding_revision in access exclusive mode",
            dir.schema()
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    save(open[1].storage(), "saved", "mem-2").await;
    open[1].reindex("saved");
    assert!(
        embedded(&open[1], 2).await,
        "a save waited for the indexing of another graph"
    );
    drop(other);
    let _ = driver.await;
    open[0].reindex("busy");
    assert!(embedded(&open[0], 2).await);
    let _ = stop.send(true);
    let _ = task.await;
    drop(open);
    for name in ["busy", "saved"] {
        assert_eq!(services.drop_graph(name).await.ok(), Some(true));
    }
}
