use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use superaligned_engine::core::access::{Access, GraphName, Read, Write};
use superaligned_engine::core::compat::Env;
use superaligned_engine::core::log;
use superaligned_engine::core::search::vector::encode_f16_le;
use superaligned_engine::memory::service::{RecallIn, RecallOverrides, recall};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::service::service::{
    ApplyRequest, BatchOp, BatchOpResult, BatchWriteOp, MemoryService, ServiceDeps, WriteCondition,
};
use superaligned_engine::store::port::MemoryEmbeddingRow;
use superaligned_engine::store::testing::temp_dir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn collect(line: &str) {
    LINES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(line.to_owned());
}

fn take_lines() -> Vec<String> {
    std::mem::take(&mut *LINES.lock().unwrap_or_else(|p| p.into_inner()))
}

#[tokio::test]
async fn query_embedding_timeout_fail_open_logs_warn_with_elapsed_ms() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind slow mock: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("local addr: {e}"));
    let server = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"data\":[]}")
                    .await;
            });
        }
    });

    let dir = temp_dir("memory-embeddings-warn-log-");
    let cfg = parse_config(
        &json!({
            "database_url": dir.database_url(),
            "embeddings": {
                "enabled": true,
                "mode": "openai",
                "base_url": format!("http://{addr}/v1"),
                "model": "mock-embed-v1",
                "timeout_ms": 60,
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

    let mut op = BatchWriteOp::new(
        "Production services run on Fly.io in Frankfurt.",
        "decision",
    );
    op.workspace = Some("superaligned".to_owned());
    op.condition = WriteCondition::Always;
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
                operations: vec![BatchOp::Write(op)],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let BatchOpResult::Written { id: mem_id, .. } = applied.results[0].clone() else {
        panic!("expected written result");
    };
    let pending = storage
        .list_pending_embeddings("mock-embed-v1", None, 8)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let bytes = encode_f16_le(&[1.0, 0.0, 0.0, 0.0]).unwrap_or_default();
    storage
        .upsert_memory_embeddings(&[MemoryEmbeddingRow {
            node_id: mem_id.clone(),
            content_hash: pending[0].content_hash.clone(),
            model_id: "mock-embed-v1".to_owned(),
            dims: 4,
            vec: bytes,
        }])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    log::set_level(log::Level::Info);
    log::set_sink(Some(collect));
    let _ = take_lines();

    let out = recall(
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

    log::set_sink(None);
    server.abort();

    assert!(!out.result.telemetry.vector_used);
    assert!(out.result.telemetry.vector_degraded);
    assert!(out.result.included_memories.iter().any(|m| m.id == mem_id));

    let lines = take_lines();
    let warn_entry = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| {
            v.get("level").and_then(Value::as_str) == Some("warn")
                && v.get("component").and_then(Value::as_str) == Some("embeddings")
        })
        .unwrap_or_else(|| panic!("expected embeddings warn log, got: {lines:?}"));
    assert!(
        warn_entry
            .get("elapsed_ms")
            .and_then(Value::as_f64)
            .is_some_and(|ms| ms >= 50.0),
        "{warn_entry}"
    );
    assert_eq!(
        warn_entry.get("timeout_ms").and_then(Value::as_u64),
        Some(60)
    );
    assert!(
        warn_entry
            .get("error")
            .and_then(Value::as_str)
            .is_some_and(|e| e.contains("timed out")),
        "{warn_entry}"
    );
}
