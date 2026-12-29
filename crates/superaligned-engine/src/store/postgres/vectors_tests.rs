use std::sync::Arc;

use crate::core::graph::types::Node;
use crate::core::search::vector::{VectorHit, encode_f16_le, l2_normalize};
use serde_json::json;

use super::held::Set;
use super::memory_tests::{count, fields, finish, memory, ok, open, target};
use super::vectors::{Scan, VectorBackend, VectorSearch};
use super::{PostgresStorage, PostgresStore};
use crate::store::port::{MemoryEmbeddingRow, MemoryPatch, StorageLike, StoreError};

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
    let pending = ok(storage.list_pending_embeddings(MODEL, None, 100).await);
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

async fn held(store: &PostgresStore) -> Arc<Set> {
    ok(store.backend().held_vectors(MODEL).await).unwrap_or_else(|| panic!("nothing is held"))
}

async fn same_as_a_scan(store: &PostgresStore, ids: &[String]) -> Arc<Set> {
    let set = held(store).await;
    let work = ok(store.backend().work_client().await);
    let client = work.client();
    for raw in [
        [1.0, 0.0, 0.2, 0.0],
        [0.0, 0.3, 1.0, 0.0],
        [0.1, 0.0, 0.0, 1.0],
    ] {
        let q = unit(&raw);
        let near = ok(Scan.nearest(client, MODEL, &q, ids, 10).await);
        assert_eq!(set.nearest(&q, ids, 10), near);
        let ents = ok(Scan.entities(client, MODEL, &q, 10).await);
        assert_eq!(set.entities(&q, 10), ents);
    }
    set
}

#[tokio::test]
async fn held_vectors_follow_every_change_of_any_engine_and_match_a_scan() {
    let Some((url, schema)) = target() else {
        return;
    };
    let writer = open(&url, &schema).await;
    let storage = writer.storage();
    let store = open(&url, &schema).await;
    let mut ids = seed(&storage).await;
    let first = same_as_a_scan(&store, &ids).await;
    assert!(Arc::ptr_eq(&first, &held(&store).await));
    same_as_a_scan(&writer, &ids).await;

    ok(storage
        .write_memory(memory("mem-new", json!({}), "Backups run at night"))
        .await);
    ids.extend(embed_pending(&storage, &[("Backups", [0.0, 0.4, 1.0, 0.0])]).await);
    let q = unit(&[0.0, 0.4, 1.0, 0.0]);
    let near = same_as_a_scan(&store, &ids).await.nearest(&q, &ids, 1);
    assert_eq!(ids_of(&near), ["mem-new"]);

    let turned = MemoryEmbeddingRow {
        node_id: "mem-new".to_owned(),
        content_hash: crate::core::content_hash::sha256_hex("Backups run at night"),
        model_id: MODEL.to_owned(),
        dims: 4,
        vec: encode_f16_le(&unit(&[1.0, 0.0, 0.0, 0.0])).unwrap_or_else(|| panic!("encode")),
    };
    ok(storage.upsert_memory_embeddings(&[turned]).await);
    let near = same_as_a_scan(&store, &ids).await.nearest(&q, &ids, 1);
    assert_eq!(ids_of(&near), ["mem-pg"]);

    let mut patch = MemoryPatch::new();
    patch.set("status", "archived");
    ok(storage.update_memory("mem-pg", &patch, &[]).await);
    let left = same_as_a_scan(&store, &ids).await.nearest(&q, &ids, 10);
    assert!(!ids_of(&left).contains(&"mem-pg"));

    ok(storage
        .add_node(Node {
            kind: "tool".to_owned(),
            properties: fields(json!({ "name": "ripgrep" })),
            ..Node::default()
        })
        .await);
    ids.extend(embed_pending(&storage, &[("ripgrep", [0.0, 0.0, 0.2, 1.0])]).await);
    let q = unit(&[0.0, 0.0, 0.2, 1.0]);
    let tool = same_as_a_scan(&store, &ids).await.entities(&q, 1);
    assert_eq!(tool[0].label, "ripgrep");

    assert!(ok(storage.erase_node(&tool[0].node_id).await));
    let left = same_as_a_scan(&store, &ids).await.entities(&q, 10);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].label, "superaligned");

    ok(storage.clear_memory_embeddings().await);
    for store in [&store, &writer] {
        assert!(held(store).await.nearest(&q, &ids, 10).is_empty());
        assert!(!ok(store.storage().has_embeddings(MODEL).await));
    }
    ok(writer.close().await);
    finish(&url, &schema, store).await;
}

async fn vectors_revision(store: &PostgresStore) -> i64 {
    ok(store.backend().embedding_stamp().await).vectors
}

#[tokio::test]
async fn every_committed_change_of_a_vector_raises_the_revision_once() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let mut last = vectors_revision(&store).await;
    let ids = seed(&storage).await;
    last += 1;
    assert_eq!(vectors_revision(&store).await, last);
    ok(storage
        .write_memory(memory("mem-plain", json!({}), "Not embedded"))
        .await);
    assert_eq!(vectors_revision(&store).await, last);

    let (old_engine, driver) = crate::store::tests_support::connect(&url).await;
    let table = format!("{schema}.memory_embeddings");
    let write = format!(
        "insert into {table} (node_id, content_hash, model_id, dims, vec) \
         select id, 'h', '{MODEL}', 4, '\\x0000000000000000' from {schema}.node_ids where id = 'mem-plain' \
         on conflict (node_id) do update set content_hash = excluded.content_hash"
    );
    for (sql, raised) in [
        (write.clone(), 1),
        (write.clone(), 1),
        (
            format!(
                "begin; {write}; {write}; delete from {table} where node_id = 'mem-plain'; commit"
            ),
            1,
        ),
        (format!("begin; {write}; rollback"), 0),
        (format!("delete from {table} where node_id = 'nobody'"), 0),
        (
            format!("delete from {schema}.node_ids where id = 'mem-plain'"),
            0,
        ),
        (
            format!("delete from {schema}.node_ids where id = 'mem-tar'"),
            1,
        ),
        (
            format!("update {table} set vec = vec where node_id = 'mem-fly'"),
            1,
        ),
    ] {
        old_engine
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        last += raised;
        assert_eq!(vectors_revision(&store).await, last, "{sql}");
    }

    assert!(ok(storage.erase_node(&ids[0]).await));
    assert_eq!(vectors_revision(&store).await, last + 1);
    ok(storage.clear_memory_embeddings().await);
    assert_eq!(vectors_revision(&store).await, last + 2);
    ok(storage.clear_memory_embeddings().await);
    assert_eq!(vectors_revision(&store).await, last + 2);
    old_engine
        .batch_execute(&format!("truncate table {schema}.node_ids cascade"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(vectors_revision(&store).await, last + 3);
    drop(old_engine);
    let _ = driver.await;
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn an_unchanged_graph_is_searched_without_reading_its_vectors_again() {
    let Some((url, schema)) = target() else {
        return;
    };
    let scanning = open(&url, &schema).await;
    let ids = seed(&scanning.storage()).await;
    let indexing = open(&url, &schema).await;
    let _ = indexing
        .backend()
        .pool
        .vectors
        .set(VectorBackend::pgvector("public".to_owned()));
    let q = unit(&[1.0, 0.0, 0.2, 0.0]);
    let held = !has_pgvector(&scanning).await;
    let near = ok(scanning
        .storage()
        .nearest_embeddings(MODEL, &q, &ids, 2)
        .await);
    for store in [&scanning, &indexing] {
        assert!(ok(store.storage().has_embeddings(MODEL).await));
    }

    let (other, driver) = crate::store::tests_support::connect(&url).await;
    other
        .batch_execute(&format!(
            "begin; lock table {schema}.memory_embeddings in access exclusive mode"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for store in [&scanning, &indexing] {
            assert!(ok(store.storage().has_embeddings(MODEL).await));
        }
        if held {
            let storage = scanning.storage();
            let again = storage.nearest_embeddings(MODEL, &q, &ids, 2).await;
            assert_eq!(ok(again), near);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the vectors were read again"));
    drop(other);
    let _ = driver.await;

    ok(scanning.storage().clear_memory_embeddings().await);
    for store in [&scanning, &indexing] {
        assert!(!ok(store.storage().has_embeddings(MODEL).await));
    }
    ok(indexing.close().await);
    finish(&url, &schema, scanning).await;
}

#[tokio::test]
async fn a_transaction_reads_its_own_vectors_and_holds_none() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let ids = seed(&storage).await;
    let before = held(&store).await;
    let undone: Result<(), StoreError> = store
        .backend()
        .transaction_result(|| async {
            let mut patch = MemoryPatch::new();
            patch.set("status", "archived");
            storage.update_memory("mem-fly", &patch, &[]).await?;
            assert!(store.backend().held_vectors(MODEL).await?.is_none());
            Err(StoreError::message("undo"))
        })
        .await;
    assert!(undone.is_err());
    assert!(Arc::ptr_eq(&before, &same_as_a_scan(&store, &ids).await));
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

    let indexes = "select count(*) from pg_index i join pg_class c on c.oid = i.indexrelid join pg_am a on a.oid = c.relam where i.indrelid = to_regclass('memory_embeddings') and a.amname = 'hnsw' and $1 = ''";
    assert!(count(&store, indexes, "").await >= 1);
    finish(&url, &schema, store).await;
}

fn turned(node_id: &str, text: &str, raw: &[f32]) -> MemoryEmbeddingRow {
    let vec = unit(raw);
    MemoryEmbeddingRow {
        node_id: node_id.to_owned(),
        content_hash: crate::core::content_hash::sha256_hex(text),
        model_id: MODEL.to_owned(),
        dims: vec.len(),
        vec: encode_f16_le(&vec).unwrap_or_else(|| panic!("encode")),
    }
}

async fn search_matches_a_scan(store: &PostgresStore, ids: &[String]) {
    let storage = store.storage();
    let work = ok(store.backend().work_client().await);
    for raw in [
        [1.0, 0.0, 0.2, 0.0],
        [0.0, 0.3, 1.0, 0.0],
        [0.1, 0.0, 0.0, 1.0],
    ] {
        let q = unit(&raw);
        let exact = ok(Scan.nearest(work.client(), MODEL, &q, ids, 10).await);
        let near = ok(storage.nearest_embeddings(MODEL, &q, ids, 10).await);
        assert_eq!(ids_of(&near), ids_of(&exact));
        for (e, a) in exact.iter().zip(&near) {
            assert!((e.cosine - a.cosine).abs() < 1e-3, "{e:?} vs {a:?}");
        }
        let exact = ok(Scan.entities(work.client(), MODEL, &q, 10).await);
        let near = ok(storage.nearest_entity_embeddings(MODEL, &q, 10).await);
        assert_eq!(near.len(), exact.len());
        for (e, a) in exact.iter().zip(&near) {
            assert_eq!(e.node_id, a.node_id);
            assert!((e.cosine - a.cosine).abs() < 1e-3, "{e:?} vs {a:?}");
        }
    }
}

#[tokio::test]
async fn pgvector_searches_the_new_vector_of_a_changed_memory() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    if !has_pgvector(&store).await {
        finish(&url, &schema, store).await;
        return;
    }
    let storage = store.storage();
    let ids = seed(&storage).await;
    search_matches_a_scan(&store, &ids).await;
    let row = turned(
        "mem-fly",
        "Production runs on Fly.io",
        &[0.0, 0.2, 0.9, 0.3],
    );
    ok(storage.upsert_memory_embeddings(&[row]).await);
    search_matches_a_scan(&store, &ids).await;
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn pgvector_search_leaves_out_a_memory_without_a_copy() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    if !has_pgvector(&store).await {
        finish(&url, &schema, store).await;
        return;
    }
    let storage = store.storage();
    let ids = seed(&storage).await;
    ok(ok(store.backend().work_client().await)
        .client()
        .batch_execute(
            "update memory_embeddings set emb = null where node_id not in ('mem-tar', 'mem-pg')",
        )
        .await
        .map_err(super::store_error));
    let q = unit(&[1.0, 0.0, 0.2, 0.0]);
    let near = ok(storage.nearest_embeddings(MODEL, &q, &ids, 10).await);
    assert_eq!(ids_of(&near), ["mem-pg", "mem-tar"]);
    let mut cos = ok(storage.embedding_cosines(MODEL, &q, &ids).await);
    cos.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(ids_of(&cos), ["mem-pg", "mem-tar"]);
    assert!(ok(storage.nearest_entity_embeddings(MODEL, &q, 10).await).is_empty());
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn pgvector_replaces_old_copies_that_an_earlier_engine_left() {
    let Some((url, schema)) = target() else {
        return;
    };
    let old = open(&url, &schema).await;
    if !has_pgvector(&old).await {
        finish(&url, &schema, old).await;
        return;
    }
    let ids = seed(&old.storage()).await;
    let digest = crate::core::content_hash::sha256_hex(&format!("{MODEL}\u{0}4"));
    ok(ok(old.backend().work_client().await)
        .client()
        .batch_execute(&format!(
            "alter table memory_embeddings drop column if exists emb_at; \
drop index memory_embeddings_hnsw_{}; \
update memory_embeddings set emb = '[0,0,0,1]' where node_id = 'mem-fly'; \
update memory_embeddings set emb = '[1,0]' where node_id = 'mem-tar'",
            &digest[..16]
        ))
        .await
        .map_err(super::store_error));
    ok(old.close().await);

    let store = open(&url, &schema).await;
    let storage = store.storage();
    let q = unit(&[1.0, 0.0, 0.2, 0.0]);
    let near = ok(storage.nearest_embeddings(MODEL, &q, &ids, 10).await);
    assert_eq!(near.len(), 3);
    let row = turned("mem-pg", "Storage is PostgreSQL", &[0.0, 1.0, 0.0, 0.0]);
    ok(storage.upsert_memory_embeddings(&[row]).await);
    let q = unit(&[0.0, 1.0, 0.0, 0.0]);
    let near = ok(storage.nearest_embeddings(MODEL, &q, &ids, 1).await);
    assert_eq!(ids_of(&near), ["mem-pg"]);
    assert!(near[0].cosine > 0.999, "{near:?}");
    while ok(storage.sync_vector_column(1).await) > 0 {}
    search_matches_a_scan(&store, &ids).await;
    ok(store.close().await);

    let store = open(&url, &schema).await;
    assert_eq!(ok(store.storage().sync_vector_column(100).await), 0);
    search_matches_a_scan(&store, &ids).await;
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn pgvector_takes_vectors_of_another_size_after_a_model_change() {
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
    let ids = ["mem-fly", "mem-tar", "mem-pg"].map(str::to_owned);
    let q = unit(&[0.6, 0.8]);
    for (id, text) in [
        ("mem-fly", "Production runs on Fly.io"),
        ("mem-tar", "Release bundle is a tar.gz"),
    ] {
        let row = MemoryEmbeddingRow {
            model_id: "other-model".to_owned(),
            ..turned(id, text, &[0.6, 0.8])
        };
        ok(storage.upsert_memory_embeddings(&[row]).await);
    }
    let near = ok(storage
        .nearest_embeddings("other-model", &q, &ids, 10)
        .await);
    assert_eq!(ids_of(&near), ["mem-fly", "mem-tar"]);
    let left = unit(&[1.0, 0.0, 0.2, 0.0]);
    let near = ok(storage.nearest_embeddings(MODEL, &left, &ids, 10).await);
    assert_eq!(ids_of(&near), ["mem-pg"]);
    finish(&url, &schema, store).await;
}
