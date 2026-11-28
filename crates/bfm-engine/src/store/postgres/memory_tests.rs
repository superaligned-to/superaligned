use std::path::Path;

use crate::core::graph::types::{Edge, Node};
use crate::core::types::{MemoryFile, MemoryFrontmatter, MemoryWrite};
use serde_json::{Map, Value, json};

use super::{PostgresOptions, PostgresStorage, PostgresStore, open_postgres_storage};
use crate::store::port::{MemoryPatch, StateStore, StorageLike, StoreError};

pub(super) const AT: &str = "2026-03-01T00:00:00.000Z";
pub(super) const LATER: &str = "2026-03-02T00:00:00.000Z";

pub(super) fn target() -> Option<(String, String)> {
    let Some(url) = crate::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL node test skipped: BFM_TEST_DATABASE_URL is unset");
        return None;
    };
    Some((url, format!("t_{}", uuid::Uuid::new_v4().simple())))
}

pub(super) async fn open(url: &str, schema: &str) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

pub(super) async fn finish(url: &str, schema: &str, store: PostgresStore) {
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(url, schema).await;
}

pub(super) fn ok<T>(res: Result<T, StoreError>) -> T {
    res.unwrap_or_else(|e| panic!("{e}"))
}

pub(super) fn fields(val: Value) -> Map<String, Value> {
    match val {
        Value::Object(fields) => fields,
        other => panic!("{other} is not an object"),
    }
}

fn keys(fields: &Map<String, Value>) -> Vec<&str> {
    let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

pub(super) fn memory(id: &str, extra: Value, content: &str) -> MemoryWrite {
    let mut fm = MemoryFrontmatter::new(id, "fact", AT, AT, "test", "default");
    for (key, val) in fields(extra) {
        fm.set(key, val);
    }
    MemoryWrite {
        frontmatter: fm,
        content: content.to_owned(),
    }
}

pub(super) async fn count(store: &PostgresStore, sql: &str, id: &str) -> i64 {
    ok(store.backend().work_client().await)
        .client()
        .query_one(sql, &[&id])
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .get(0)
}

pub(super) async fn node_at(storage: &PostgresStorage, id: &str, rev: Option<i64>) -> Option<Node> {
    ok(storage.nodes_at(rev).await)
        .into_iter()
        .find(|node| node.id == id)
}

pub(super) async fn edges_of(storage: &PostgresStorage, from: &str, rev: Option<i64>) -> Vec<Edge> {
    ok(storage.edges_at(rev).await)
        .into_iter()
        .filter(|edge| edge.from == from)
        .collect()
}

pub(super) async fn stored(storage: &PostgresStorage, id: &str) -> MemoryFile {
    ok(storage.get_memory_by_id(id, None).await).unwrap_or_else(|| panic!("{id} is stored"))
}

#[tokio::test]
async fn a_memory_reads_at_each_revision_as_it_was_then() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let empty = ok(storage.revision().await);
    ok(storage
        .write_memory(memory("mem-1", json!({}), "first"))
        .await);
    let written = ok(storage.revision().await);
    assert_eq!(written, empty + 1);
    let mut patch = MemoryPatch::new();
    patch.set("tags", json!(["fresh"]));
    ok(storage.update_memory("mem-1", &patch, &[]).await);
    let patched = ok(storage.revision().await);
    ok(storage
        .write_memory(memory("mem-1", json!({}), "second"))
        .await);
    let rewritten = ok(storage.revision().await);
    ok(storage
        .write_memory(memory("mem-2", json!({}), "later"))
        .await);

    assert_eq!(node_at(&storage, "mem-1", Some(empty)).await, None);
    let first = node_at(&storage, "mem-1", Some(written))
        .await
        .unwrap_or_else(|| panic!("mem-1 at {written}"));
    assert_eq!(first.kind, "fact");
    assert_eq!(first.content.as_deref(), Some("first"));
    assert_eq!(first.properties.get("tags"), None);
    assert_eq!(first.provenance, fields(json!({ "source": "test" })));
    let second = node_at(&storage, "mem-1", Some(patched))
        .await
        .unwrap_or_else(|| panic!("mem-1 at {patched}"));
    assert_eq!(second.properties.get("tags"), Some(&json!(["fresh"])));
    assert_eq!(second.content.as_deref(), Some("first"));
    let third = node_at(&storage, "mem-1", None).await;
    assert_eq!(
        third.as_ref().and_then(|node| node.content.as_deref()),
        Some("second")
    );
    assert_eq!(node_at(&storage, "mem-1", Some(rewritten)).await, third);
    assert_eq!(node_at(&storage, "mem-2", Some(rewritten)).await, None);
    assert_eq!(
        count(
            &store,
            "select count(*) from nodes where id = $1 and revision_to is not null",
            "mem-1"
        )
        .await,
        2,
        "each write closed the version it replaced"
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from nodes where id = $1 and (revision_from < 0 or revision_to < 0)",
            "mem-1"
        )
        .await,
        0,
        "every version is stamped with the revision that committed it"
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_counter_moves_without_a_version_or_a_revision() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    ok(storage
        .write_memory(memory("mem-1", json!({}), "kept"))
        .await);
    let revision = ok(storage.revision().await);
    let state = ok(store.state().revision().await);
    let projection = ok(storage.memory_revision().await);
    let node = node_at(&storage, "mem-1", None).await;

    ok(storage.record_access("mem-1", AT).await);
    ok(storage
        .record_access_many(&["mem-1".to_owned(), "mem-1".to_owned()], LATER)
        .await);
    ok(storage.record_recurrence("mem-1", AT).await);
    ok(storage.record_recurrence("mem-1", LATER).await);
    ok(storage.record_access("absent", AT).await);
    ok(storage.record_recurrence("absent", AT).await);

    assert_eq!(ok(storage.revision().await), revision);
    assert_eq!(ok(store.state().revision().await), state);
    assert_eq!(ok(storage.memory_revision().await), projection);
    assert_eq!(node_at(&storage, "mem-1", None).await, node);
    assert_eq!(
        count(&store, "select count(*) from nodes where id = $1", "mem-1").await,
        1
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from node_counters where node_id <> $1",
            "mem-1"
        )
        .await,
        0,
        "an unknown id gets no counters"
    );
    let read = stored(&storage, "mem-1").await;
    assert_eq!(read.frontmatter.get("accessCount"), Some(&json!(3)));
    assert_eq!(read.frontmatter.get("lastAccessed"), Some(&json!(LATER)));
    assert_eq!(
        read.frontmatter.get("recurrence"),
        Some(&json!({ "count": 2, "firstSeen": AT, "lastSeen": LATER }))
    );

    let mut patch = MemoryPatch::new();
    patch.set("tags", json!(["fresh"]));
    let patched = ok(storage.update_memory("mem-1", &patch, &[]).await)
        .unwrap_or_else(|| panic!("mem-1 is stored"));
    assert_eq!(patched.frontmatter.get("accessCount"), Some(&json!(3)));
    assert_eq!(stored(&storage, "mem-1").await, patched);
    ok(storage
        .write_memory(memory("mem-1", json!({ "accessCount": 9 }), "rewritten"))
        .await);
    let rewritten = stored(&storage, "mem-1").await;
    assert_eq!(rewritten.frontmatter.get("accessCount"), Some(&json!(9)));
    assert_eq!(rewritten.frontmatter.get("recurrence"), None);
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn concurrent_writers_and_counter_bumps_on_one_record_lose_nothing() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    ok(storage
        .write_memory(memory("mem-1", json!({}), "kept"))
        .await);
    let written = ok(storage.revision().await);

    let mut tasks = Vec::new();
    for i in 0..12 {
        let storage = storage.clone();
        tasks.push(tokio::spawn(async move {
            if i % 2 == 1 {
                return storage.record_access("mem-1", AT).await.map(|()| true);
            }
            let mut patch = MemoryPatch::new();
            patch.set(format!("k{i}"), i);
            let patched = storage.update_memory("mem-1", &patch, &[]).await?;
            Ok(patched.is_some())
        }));
    }
    for task in tasks {
        assert!(
            ok(task.await.unwrap_or_else(|e| panic!("{e}"))),
            "a writer that waited still found the record"
        );
    }

    let read = stored(&storage, "mem-1").await;
    assert_eq!(read.frontmatter.get("accessCount"), Some(&json!(6)));
    for i in [0, 2, 4, 6, 8, 10] {
        assert_eq!(read.frontmatter.get(&format!("k{i}")), Some(&json!(i)));
    }
    assert_eq!(ok(storage.revision().await), written + 6);
    assert_eq!(
        count(&store, "select count(*) from nodes where id = $1", "mem-1").await,
        7
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from nodes where id = $1 and revision_to is null",
            "mem-1"
        )
        .await,
        1
    );
    let first = node_at(&storage, "mem-1", Some(written)).await;
    assert_eq!(
        first.map(|node| node.properties.len()),
        Some(3),
        "the first version reads as it was written"
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_version_six_store_serves_its_memories_unchanged_as_nodes() {
    let Some((url, schema)) = target() else {
        return;
    };
    let (client, driver) = crate::store::tests_support::v6(&url, &schema).await;
    let held = [
        (
            "mem-a",
            json!({
                "id": "mem-a", "namespace": "default", "category": "decision", "created": AT, "updated": AT,
                "source": "extraction", "sources": [{ "sessionKey": "s1", "observedAt": AT }],
                "valid_at": AT, "invalid_at": LATER, "status": "active", "entityRef": "project:orbit",
                "accessCount": 3, "lastAccessed": LATER,
                "recurrence": { "count": 2, "firstSeen": AT, "lastSeen": LATER },
                "links": [
                    { "kind": "supports", "targetId": "mem-b", "label": "because" },
                    { "kind": "supports", "targetId": "mem-b", "label": "because" },
                    { "kind": "elaborates", "targetId": "mem-missing" },
                    { "kind": "corrects", "targetId": "mem-a" },
                    "not a link",
                ],
            }),
            "the first",
        ),
        (
            "mem-b",
            json!({ "id": "mem-b", "namespace": "default", "category": "fact", "created": AT, "updated": AT, "source": "test" }),
            "the second",
        ),
        (
            "mem-c",
            json!({
                "id": "mem-c", "namespace": "default", "category": "", "valid_at": 5, "invalid_at": null,
                "accessCount": 2.5, "lastAccessed": 7, "recurrence": { "count": 1, "extra": true },
                "links": "none", "nested": { "source": null },
            }),
            "",
        ),
        (
            "mem-d",
            json!({ "id": "mem-d", "namespace": "default", "accessCount": 0, "recurrence": { "lastSeen": LATER } }),
            "the fourth",
        ),
    ];
    for (id, fm, content) in &held {
        client
            .execute(
                "insert into memories(id, namespace, frontmatter, content) values ($1, 'default', $2::text::jsonb, $3)",
                &[id, &fm.to_string(), content],
            )
            .await
            .unwrap_or_else(|e| panic!("{id}: {e}"));
    }
    client
        .batch_execute("update schema_version set revision = 41")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(client);
    let _ = driver.await;

    let store = crate::store::tests_support::upgraded(&url, &schema).await;
    let storage = store.storage();
    let want: Vec<(MemoryFrontmatter, String)> = held
        .iter()
        .map(|(_, fm, content)| {
            (
                MemoryFrontmatter::from_entries(fields(fm.clone())),
                (*content).to_owned(),
            )
        })
        .collect();
    let got: Vec<(MemoryFrontmatter, String)> =
        ok(storage.read_all_memories(Some("default")).await)
            .into_iter()
            .map(|file| (file.frontmatter, file.content))
            .collect();
    assert_eq!(got, want);
    assert_eq!(stored(&storage, "mem-a").await.frontmatter, want[0].0);
    assert_eq!(
        ok(storage.graph_facts(&["default".to_owned()]).await).map(|facts| facts.len()),
        Some(4)
    );

    assert_eq!(ok(storage.revision().await), 41);
    assert_eq!(ok(storage.nodes_at(Some(40)).await), []);
    assert_eq!(ok(storage.nodes_at(Some(41)).await).len(), 4);
    let first = node_at(&storage, "mem-a", Some(41))
        .await
        .unwrap_or_else(|| panic!("mem-a at the migration revision"));
    assert_eq!(first.kind, "decision");
    assert_eq!(first.content.as_deref(), Some("the first"));
    assert_eq!(first.valid_at.as_deref(), Some(AT));
    assert_eq!(first.invalid_at.as_deref(), Some(LATER));
    assert_eq!(keys(&first.provenance), ["source", "sources"]);
    assert_eq!(
        keys(&first.properties),
        [
            "created",
            "entityRef",
            "links",
            "namespace",
            "status",
            "updated"
        ]
    );
    let odd = node_at(&storage, "mem-c", None)
        .await
        .unwrap_or_else(|| panic!("mem-c"));
    assert_eq!(odd.kind, "");
    assert_eq!(odd.valid_at, None);
    assert_eq!(odd.properties.get("accessCount"), Some(&json!(2.5)));
    assert_eq!(
        count(
            &store,
            "select count(*) from node_counters where node_id <> $1",
            "mem-c"
        )
        .await,
        2
    );
    let links = ok(storage.edges_at(Some(41)).await);
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(
        (
            links[0].kind.as_str(),
            links[0].from.as_str(),
            links[0].to.as_str()
        ),
        ("supports", "mem-a", "mem-b")
    );
    assert_eq!(links[0].properties, fields(json!({ "label": "because" })));
    assert_eq!(
        count(
            &store,
            "select count(*) from information_schema.tables where table_schema = $1 and table_name = 'memories'",
            &schema
        )
        .await,
        0
    );

    let mut patch = MemoryPatch::new();
    patch.set("status", "archived");
    ok(storage.update_memory("mem-a", &patch, &[]).await);
    assert_eq!(ok(storage.revision().await), 42);
    assert_eq!(node_at(&storage, "mem-a", Some(41)).await, Some(first));
    assert_eq!(
        stored(&storage, "mem-a")
            .await
            .frontmatter
            .get("accessCount"),
        Some(&json!(3))
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_declared_link_is_an_edge_while_both_records_are_stored() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let links = json!({ "links": [
        { "kind": "supports", "targetId": "mem-2" },
        { "kind": "relation", "targetId": "mem-3", "label": "depends_on", "weight": 0.5 },
        { "kind": "supports", "targetId": "mem-1" },
    ] });
    ok(storage
        .write_memory(memory("mem-1", links.clone(), "one"))
        .await);
    let alone = ok(storage.revision().await);
    assert_eq!(edges_of(&storage, "mem-1", None).await, []);

    ok(storage
        .write_memory(memory("mem-2", json!({}), "two"))
        .await);
    let joined = ok(storage.revision().await);
    let first = edges_of(&storage, "mem-1", None).await;
    assert_eq!(first.len(), 1);
    assert_eq!(
        (first[0].kind.as_str(), first[0].to.as_str()),
        ("supports", "mem-2")
    );
    assert_eq!(first[0].provenance, fields(json!({ "field": "links" })));
    assert_eq!(edges_of(&storage, "mem-1", Some(alone)).await, []);

    ok(storage
        .write_memory(memory("mem-3", json!({}), "three"))
        .await);
    let both = edges_of(&storage, "mem-1", None).await;
    assert_eq!(both.len(), 2);
    let relation = both
        .iter()
        .find(|edge| edge.kind == "relation")
        .unwrap_or_else(|| panic!("{both:?}"));
    assert_eq!(
        relation.properties,
        fields(json!({ "label": "depends_on", "weight": 0.5 }))
    );

    let mut patch = MemoryPatch::new();
    patch.set("tags", json!(["same links"]));
    ok(storage.update_memory("mem-1", &patch, &[]).await);
    assert_eq!(edges_of(&storage, "mem-1", None).await, both);

    let mut patch = MemoryPatch::new();
    patch.set(
        "links",
        json!([{ "kind": "corrects", "targetId": "mem-3" }]),
    );
    ok(storage.update_memory("mem-1", &patch, &[]).await);
    let relinked = edges_of(&storage, "mem-1", None).await;
    assert_eq!(relinked.len(), 1);
    assert_eq!(
        (relinked[0].kind.as_str(), relinked[0].to.as_str()),
        ("corrects", "mem-3")
    );
    assert_eq!(edges_of(&storage, "mem-1", Some(joined)).await, first);

    let read = stored(&storage, "mem-1").await;
    assert_eq!(
        read.frontmatter.get("links"),
        Some(&json!([{ "kind": "corrects", "targetId": "mem-3" }]))
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn records_that_link_to_each_other_are_rewritten_at_once() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    for id in ["mem-1", "mem-2"] {
        ok(storage.write_memory(memory(id, json!({}), id)).await);
    }
    for round in 0..8 {
        let mut tasks = Vec::new();
        for (id, other) in [("mem-1", "mem-2"), ("mem-2", "mem-1")] {
            let storage = storage.clone();
            tasks.push(tokio::spawn(async move {
                let mut patch = MemoryPatch::new();
                patch.set(
                    "links",
                    json!([{ "kind": "supports", "targetId": other, "weight": round }]),
                );
                storage.update_memory(id, &patch, &[]).await
            }));
        }
        for task in tasks {
            ok(task.await.unwrap_or_else(|e| panic!("{e}")));
        }
    }
    for (id, other) in [("mem-1", "mem-2"), ("mem-2", "mem-1")] {
        let links = edges_of(&storage, id, None).await;
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0].to, other);
        assert_eq!(links[0].properties, fields(json!({ "weight": 7 })));
    }
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn forget_and_purge_leave_no_row_in_any_version() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    ok(storage
        .write_memory(memory("mem-1", json!({}), "the secret"))
        .await);
    let written = ok(storage.revision().await);
    ok(storage
        .write_memory(memory(
            "mem-2",
            json!({ "links": [{ "kind": "supports", "targetId": "mem-1" }] }),
            "cites it",
        ))
        .await);
    ok(storage
        .write_memory(memory(
            "mem-1",
            json!({ "links": [{ "kind": "elaborates", "targetId": "mem-2" }] }),
            "the secret, restated",
        ))
        .await);
    let mut patch = MemoryPatch::new();
    patch.set("links", json!([]));
    ok(storage.update_memory("mem-1", &patch, &[]).await);
    ok(storage.record_access("mem-1", AT).await);
    let rows = "select count(*) from nodes where id = $1";
    let edges = "select count(*) from edges where src = $1 or dst = $1";
    assert_eq!(count(&store, rows, "mem-1").await, 3);
    assert_eq!(count(&store, edges, "mem-1").await, 2);
    assert!(node_at(&storage, "mem-1", Some(written)).await.is_some());

    let mut patch = MemoryPatch::new();
    patch.set("status", "forgotten");
    patch.set("forgottenAt", LATER);
    ok(storage.update_memory("mem-1", &patch, &[]).await);
    let forgotten = ok(storage.revision().await);
    assert_eq!(
        count(&store, rows, "mem-1").await,
        1,
        "a forgotten record keeps only the row that says so"
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from edges where (src = $1 or dst = $1) and revision_to is not null",
            "mem-1"
        )
        .await,
        0
    );
    for rev in written..forgotten {
        assert_eq!(node_at(&storage, "mem-1", Some(rev)).await, None, "{rev}");
    }
    let kept = stored(&storage, "mem-1").await;
    assert_eq!(kept.frontmatter.get("status"), Some(&json!("forgotten")));
    assert_eq!(kept.frontmatter.get("accessCount"), Some(&json!(1)));

    ok(storage.remove_memory_file(Path::new(&kept.locator)).await);
    let purged = ok(storage.revision().await);
    assert_eq!(ok(storage.tombstone("mem-1").await), Some(purged));
    for table in [
        rows,
        edges,
        "select count(*) from node_counters where node_id = $1",
        "select count(*) from node_ids where id = $1",
        "select count(*) from graph_nodes where id = $1",
        "select count(*) from graph_edges where memory_id = $1",
    ] {
        assert_eq!(count(&store, table, "mem-1").await, 0, "{table}");
    }
    for rev in 0..=purged {
        assert_eq!(node_at(&storage, "mem-1", Some(rev)).await, None, "{rev}");
    }
    assert_eq!(ok(storage.get_memory_by_id("mem-1", None).await), None);
    assert_eq!(
        stored(&storage, "mem-2").await.frontmatter.get("links"),
        Some(&json!([{ "kind": "supports", "targetId": "mem-1" }]))
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn erase_removes_all_versions_vectors_across_spaces_and_derived_rows() {
    use crate::core::vocab::{CategoryDef, EdgeDef, EdgeRole, EntityDef, Vocabulary};
    use crate::store::postgres_vectors::ensure_vector_schema;
    use crate::store::vectors::{Owner, SpaceHeader, VectorRow};

    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let vocab = Vocabulary::new(
        vec![CategoryDef {
            name: "fact".to_owned(),
            base_importance: 0.4,
        }],
        "fact",
        vec![
            EntityDef {
                prefix: "person".to_owned(),
                actor: false,
                dashed: true,
            },
            EntityDef {
                prefix: "project".to_owned(),
                actor: false,
                dashed: true,
            },
        ],
        vec![
            EdgeDef {
                name: "about".to_owned(),
                weight: 0.5,
                timeless: true,
                role: EdgeRole::Mention,
            },
            EdgeDef {
                name: "supports".to_owned(),
                weight: 0.5,
                timeless: true,
                role: EdgeRole::Link,
            },
            EdgeDef {
                name: "co_occurs".to_owned(),
                weight: 0.5,
                timeless: true,
                role: EdgeRole::Thread,
            },
        ],
    )
    .unwrap_or_else(|err| panic!("{err}"));

    let storage = store.storage();
    ok(storage.materialize(&vocab).await);
    let vecs = ok(ensure_vector_schema(&store).await);
    let space_a = SpaceHeader {
        id: "space-a".to_owned(),
        model: "m-a".to_owned(),
        dimensions: 2,
        revision: None,
    };
    let space_b = SpaceHeader {
        id: "space-b".to_owned(),
        model: "m-b".to_owned(),
        dimensions: 2,
        revision: None,
    };

    ok(storage
        .write_memory(memory(
            "mem-1",
            json!({
                "entity": "person:ann",
                "relations": [{ "type": "leads", "target": "project:orbit" }]
            }),
            "ann leads orbit v1",
        ))
        .await);
    ok(storage
        .write_memory(memory(
            "mem-1",
            json!({
                "entity": "person:ann",
                "relations": [{ "type": "leads", "target": "project:orbit" }]
            }),
            "ann leads orbit v2",
        ))
        .await);
    ok(storage
        .write_memory(memory(
            "mem-2",
            json!({ "entity": "person:bob" }),
            "bob is kept",
        ))
        .await);
    ok(storage.record_access("mem-1", AT).await);

    vecs.upsert(
        &space_a,
        vec![
            VectorRow {
                owner: Owner::Node,
                space_id: "space-a".to_owned(),
                memory_id: "mem-1".to_owned(),
                hash: None,
                v: vec![1.0, 0.0],
            },
            VectorRow {
                owner: Owner::Node,
                space_id: "space-a".to_owned(),
                memory_id: "mem-2".to_owned(),
                hash: None,
                v: vec![0.6, 0.8],
            },
            VectorRow {
                owner: Owner::Turn,
                space_id: "space-a".to_owned(),
                memory_id: "mem-1".to_owned(),
                hash: None,
                v: vec![0.0, 1.0],
            },
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    vecs.upsert(
        &space_b,
        vec![
            VectorRow {
                owner: Owner::Node,
                space_id: "space-b".to_owned(),
                memory_id: "mem-1".to_owned(),
                hash: None,
                v: vec![1.0, 0.0],
            },
            VectorRow {
                owner: Owner::Node,
                space_id: "space-b".to_owned(),
                memory_id: "mem-2".to_owned(),
                hash: None,
                v: vec![0.6, 0.8],
            },
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let before_erase = ok(storage.revision().await);
    let file = stored(&storage, "mem-1").await;
    ok(storage.remove_memory_file(Path::new(&file.locator)).await);
    let erased_rev = ok(storage.revision().await);
    assert!(erased_rev > before_erase);
    assert_eq!(ok(storage.tombstone("mem-1").await), Some(erased_rev));
    assert!(!ok(storage.erase_node("mem-1").await));

    for table in [
        "select count(*) from nodes where id = $1",
        "select count(*) from edges where src = $1 or dst = $1 or properties->>'origin' = $1",
        "select count(*) from node_counters where node_id = $1",
        "select count(*) from node_ids where id = $1",
        "select count(*) from graph_nodes where id = $1",
        "select count(*) from graph_edges where memory_id = $1",
        "select count(*) from entity_relations where memory_id = $1",
        "select count(*) from vectors where node_id = $1",
    ] {
        assert_eq!(count(&store, table, "mem-1").await, 0, "{table}");
    }

    for space in ["space-a", "space-b"] {
        let hits = vecs
            .search(Owner::Node, space, &[1.0, 0.0], 10)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let hit_ids: Vec<&str> = hits.iter().map(|h| h.memory_id.as_str()).collect();
        assert_eq!(hit_ids, ["mem-2"], "space {space}");
    }
    assert_eq!(
        vecs.count(Owner::Turn, "space-a")
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        1
    );

    for rev in 0..=erased_rev {
        assert_eq!(node_at(&storage, "mem-1", Some(rev)).await, None, "{rev}");
        let edges = ok(storage.edges_at(Some(rev)).await);
        assert!(
            edges.iter().all(|e| {
                e.from != "mem-1"
                    && e.to != "mem-1"
                    && e.properties.get("origin").and_then(Value::as_str) != Some("mem-1")
            }),
            "rev {rev} still had edge for mem-1: {edges:?}"
        );
    }
    assert_eq!(ok(storage.get_memory_by_id("mem-1", None).await), None);
    assert_eq!(stored(&storage, "mem-2").await.content, "bob is kept");
    finish(&url, &schema, store).await;
}
