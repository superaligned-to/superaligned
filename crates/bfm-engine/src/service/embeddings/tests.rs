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
use crate::core::types::{MemoryStatus, SupersessionCause};
use crate::memory::service::{RecallIn, RecallOverrides, recall};
use crate::service::config::parse_config;
use crate::service::embeddings::EmbeddingRuntime;
use crate::service::embeddings::indexer::DEFAULT_BACKFILL_BATCH_SIZE;
use crate::service::service::{
    ApplyRequest, BatchOp, BatchOpResult, BatchRetractOp, BatchUpdateLifecycleOp, BatchWriteOp,
    GraphServices, MemoryService, ServiceDeps, WriteCondition,
};
use crate::store::port::{MemoryEmbeddingRow, StorageLike};
use crate::store::postgres::{Graphs, PostgresOptions, open_postgres_storage};
use crate::store::schema::{BASELINE_STATEMENTS, CREATE_SCHEMA_VERSION_TABLE, CURRENT_VERSION};
use crate::store::testing::temp_dir;

struct MockEmbedder {
    addr: SocketAddr,
    mode: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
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
        let calls = Arc::new(AtomicUsize::new(0));
        let mode_bg = Arc::clone(&mode);
        let calls_bg = Arc::clone(&calls);

        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let mode = Arc::clone(&mode_bg);
                let calls = Arc::clone(&calls_bg);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let mode = Arc::clone(&mode);
                        let calls = Arc::clone(&calls);
                        async move {
                            calls.fetch_add(1, Ordering::Relaxed);
                            let current = mode.load(Ordering::Relaxed);
                            if current == 1 {
                                let resp = Response::builder()
                                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                                    .body(Full::new(Bytes::from_static(b"embedder down")))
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
            calls,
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

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl Drop for MockEmbedder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn semantic_vector(text: &str) -> Vec<f32> {
    let lower = text.to_lowercase();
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
    let Some(url) = crate::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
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
                operations: vec![BatchOp::Write(write_m1)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: mem_id, .. } = outcome.results[0].clone() else {
        panic!("expected written result");
    };

    let pending = storage
        .list_pending_embeddings("embeddinggemma", 16)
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
        .load_memory_embeddings("embeddinggemma")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(loaded_same.len(), 1);
    let loaded_other = storage
        .load_memory_embeddings("other-model")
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
        .load_memory_embeddings("embeddinggemma")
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

    let status = svc.embeddings().status_for("default", svc.storage()).await;
    assert!(status.enabled && status.ready);
    assert_eq!(status.embedded, 2);
    assert_eq!(status.pending, 0);
    assert_eq!(status.dims, 4);
    assert!(status.ram_bytes > 0);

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
            .embeddings()
            .index_for("default")
            .read()
            .unwrap_or_else(|e| panic!("{e}"))
            .is_empty(),
        "retired and retracted memories must be removed from VectorIndex"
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
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        embedder.calls(),
        calls_before,
        "empty VectorIndex after eviction must not call embed_query"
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
                operations: vec![BatchOp::UpdateLifecycle(BatchUpdateLifecycleOp {
                    target_id: arch_id,
                    status: Some(MemoryStatus::Archived),
                    ..Default::default()
                })],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        svc_reader
            .embeddings()
            .index_for("default")
            .read()
            .unwrap_or_else(|e| panic!("{e}"))
            .is_empty()
    );
    assert_eq!(
        svc_reader
            .embeddings()
            .ensure_loaded("default", svc_reader.storage())
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        0
    );
}

#[tokio::test]
async fn drop_graph_clears_vector_index_across_recreate() {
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
    assert!(services.embeddings().has_graph_index(&gname));

    assert!(
        services
            .drop_graph(&gname)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );
    assert!(!services.embeddings().has_graph_index(&gname));

    services
        .create_graph(&gname, CreateGraphOntology::None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let recreated = services.get(&gname).await.unwrap_or_else(|e| panic!("{e}"));
    let loaded = services
        .embeddings()
        .ensure_loaded(&gname, recreated.storage())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(loaded, 0);
    assert!(
        services
            .embeddings()
            .index_for(&gname)
            .read()
            .unwrap_or_else(|e| panic!("{e}"))
            .is_empty()
    );
}
