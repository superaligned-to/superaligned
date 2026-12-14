use crate::core::graph::types::Node;
use crate::core::search::vector::{VectorHit, encode_f16_le, l2_normalize};
use serde_json::json;

use super::memory_tests::{count, fields, finish, memory, ok, open, target};
use super::vectors::{Scan, VectorSearch};
use super::{PostgresStorage, PostgresStore};
use crate::store::port::{MemoryEmbeddingRow, StorageLike};

const MODEL: &str = "test-embed";

fn unit(raw: &[f32]) -> Vec<f32> {
    l2_normalize(raw).unwrap_or_else(|| panic!("{raw:?} has no direction"))
}

async fn has_pgvector(store: &PostgresStore) -> bool {
    let available =
        "select count(*) from pg_available_extensions where name = 'vector' and $1 = ''";
    if count(store, available, "").await == 0 {
        return false;
    }
    let installed = "select count(*) from pg_extension where extname = 'vector' and $1 = ''";
    assert_eq!(
        count(store, installed, "").await,
        1,
        "pgvector is available but was not installed"
    );
    true
}

async fn embed_pending(storage: &PostgresStorage, vecs: &[(&str, [f32; 4])]) -> Vec<String> {
    let pending = ok(storage.list_pending_embeddings(MODEL, 100).await);
    let rows: Vec<MemoryEmbeddingRow> = pending
        .iter()
        .map(|p| {
            let raw = vecs
                .iter()
                .find(|(text, _)| p.content.contains(text))
                .map_or_else(|| panic!("no vector for {:?}", p.content), |(_, v)| *v);
            MemoryEmbeddingRow {
                node_id: p.node_id.clone(),
                content_hash: p.content_hash.clone(),
                model_id: MODEL.to_owned(),
                dims: 4,
                vec: encode_f16_le(&unit(&raw)).unwrap_or_else(|| panic!("encode")),
            }
        })
        .collect();
    ok(storage.upsert_memory_embeddings(&rows).await);
    pending.into_iter().map(|p| p.node_id).collect()
}

fn ids_of(hits: &[VectorHit]) -> Vec<&str> {
    hits.iter().map(|h| h.id.as_str()).collect()
}

async fn seed(storage: &PostgresStorage) -> Vec<String> {
    for (id, text) in [
        ("mem-fly", "Production runs on Fly.io"),
        ("mem-tar", "Release bundle is a tar.gz"),
        ("mem-pg", "Storage is PostgreSQL"),
    ] {
        ok(storage.write_memory(memory(id, json!({}), text)).await);
    }
    ok(storage
        .add_node(Node {
            kind: "repository".to_owned(),
            properties: fields(json!({ "name": "superaligned", "url": "https://example.test" })),
            ..Node::default()
        })
        .await);
    embed_pending(
        storage,
        &[
            ("Fly.io", [1.0, 0.1, 0.0, 0.0]),
            ("tar.gz", [0.0, 1.0, 0.1, 0.0]),
            ("PostgreSQL", [0.0, 0.0, 1.0, 0.1]),
            ("superaligned", [0.1, 0.0, 0.0, 1.0]),
        ],
    )
    .await
}

#[tokio::test]
async fn vector_search_ranks_memories_and_entities_from_postgres() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let ids = seed(&storage).await;
    let mems: Vec<String> = ids
        .iter()
        .filter(|id| id.starts_with("mem-"))
        .cloned()
        .collect();
    assert_eq!(mems.len(), 3);
    assert_eq!(ids.len(), 4);
    assert!(ok(storage.has_embeddings(MODEL).await));
    assert!(!ok(storage.has_embeddings("other-model").await));

    let q = unit(&[1.0, 0.0, 0.2, 0.0]);
    let near = ok(storage.nearest_embeddings(MODEL, &q, &mems, 2).await);
    assert_eq!(ids_of(&near), ["mem-fly", "mem-pg"]);
    assert!(near[0].cosine > 0.9);

    let scoped = ok(storage
        .nearest_embeddings(MODEL, &q, &["mem-tar".to_owned()], 5)
        .await);
    assert_eq!(ids_of(&scoped), ["mem-tar"]);

    let mut cos = ok(storage
        .embedding_cosines(MODEL, &q, &["mem-tar".to_owned(), "mem-fly".to_owned()])
        .await);
    cos.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(ids_of(&cos), ["mem-fly", "mem-tar"]);
    assert!(cos[0].cosine > cos[1].cosine);

    let ents = ok(storage
        .nearest_entity_embeddings(MODEL, &unit(&[0.0, 0.0, 0.0, 1.0]), 8)
        .await);
    assert_eq!(ents.len(), 1);
    assert_eq!(ents[0].kind, "repository");
    assert_eq!(ents[0].label, "superaligned");
    assert!(ents[0].cosine > 0.9);

    let loaded = ok(storage.load_embeddings(MODEL, &mems).await);
    assert_eq!(loaded.len(), 3);

    if has_pgvector(&store).await {
        let work = ok(store.backend().work_client().await);
        let exact = ok(Scan.nearest(work.client(), MODEL, &q, &mems, 3).await);
        drop(work);
        let approx = ok(storage.nearest_embeddings(MODEL, &q, &mems, 3).await);
        assert_eq!(ids_of(&exact), ids_of(&approx));
        for (e, a) in exact.iter().zip(&approx) {
            assert!((e.cosine - a.cosine).abs() < 1e-3, "{e:?} vs {a:?}");
        }
    }
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn pgvector_backfills_rows_without_a_halfvec_copy() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    if !has_pgvector(&store).await {
        finish(&url, &schema, store).await;
        return;
    }
    let storage = store.storage();
    seed(&storage).await;
    let unsynced = "select count(*) from memory_embeddings where emb is null and node_id <> $1";
    assert_eq!(count(&store, unsynced, "").await, 0);
    ok(ok(store.backend().work_client().await)
        .client()
        .batch_execute("update memory_embeddings set emb = null")
        .await
        .map_err(super::store_error));
    assert_eq!(count(&store, unsynced, "").await, 4);
    assert_eq!(ok(storage.sync_vector_column(100).await), 4);
    assert_eq!(count(&store, unsynced, "").await, 0);
    assert_eq!(ok(storage.sync_vector_column(100).await), 0);

    let indexes = "select count(*) from pg_indexes where tablename = 'memory_embeddings' and indexdef like '%hnsw%' and schemaname = current_schema() and $1 = ''";
    assert!(count(&store, indexes, "").await >= 1);
    finish(&url, &schema, store).await;
}
