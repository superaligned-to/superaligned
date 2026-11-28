use std::path::Path;
use std::sync::Arc;

use crate::core::types::{MemoryFrontmatter, MemoryWrite};

use super::{Graph, Graphs, PostgresOptions, PostgresStore, open_postgres_storage};
use crate::store::cache::{AnyCache, MemoryCache, MemoryCacheOptions};
use crate::store::ingest_queue::IngestQueueStore;
use crate::store::port::{StateStore, StorageLike};

const AT: &str = "2026-03-01T00:00:00.000Z";

fn target() -> Option<(String, String)> {
    let Some(url) = crate::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL graph test skipped: BFM_TEST_DATABASE_URL is unset");
        return None;
    };
    Some((url, format!("t_{}", uuid::Uuid::new_v4().simple())))
}

async fn open(url: &str, schema: &str, cache: Option<Arc<AnyCache>>) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        cache,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

fn write(id: &str, content: &str) -> MemoryWrite {
    MemoryWrite {
        frontmatter: MemoryFrontmatter::new(id, "fact", AT, AT, "test", "default"),
        content: content.to_owned(),
    }
}

async fn put(store: &PostgresStore, id: &str, content: &str) {
    store
        .storage()
        .write_memory(write(id, content))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

async fn content(store: &PostgresStore, id: &str) -> Option<String> {
    store
        .storage()
        .get_memory_by_id(id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .map(|f| f.content)
}

async fn count(store: &PostgresStore, sql: &str, arg: &str) -> i64 {
    store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .client()
        .query_one(sql, &[&arg])
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .get(0)
}

async fn run(store: &PostgresStore, sql: &str) {
    store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .client()
        .batch_execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

fn refusal<T>(res: Result<T, crate::store::port::StoreError>) -> String {
    match res {
        Ok(_) => panic!("expected a refusal"),
        Err(e) => e.to_string(),
    }
}

async fn finish(url: &str, schema: &str, store: PostgresStore) {
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(url, schema).await;
}

#[tokio::test]
async fn a_graph_is_created_listed_opened_and_dropped_with_its_schema() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema, None).await;
    let graphs = Graphs::new(store.clone());
    let named = |name: &str, ontology: Option<&[&str]>| Graph {
        name: name.to_owned(),
        ontology: ontology.map(|ids| ids.iter().map(|id| (*id).to_owned()).collect()),
        ontology_ref: crate::core::ontology::GraphOntology::Unset,
    };
    assert_eq!(store.graph(), "default");
    assert_eq!(
        graphs.list().await.unwrap_or_else(|e| panic!("{e}")),
        [named("default", None)]
    );

    let ontology = ["default".to_owned(), "coding".to_owned()];
    let research = graphs
        .create_graph("research", &ontology)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(research.graph(), "research");
    assert_eq!(research.schema(), format!("{schema}_g_research"));
    assert_eq!(
        research.storage().schema_version().await.ok(),
        Some(Some((7, 7))),
        "the graph ran its own ladder"
    );
    assert!(
        crate::store::postgres_vectors::ensure_vector_schema(&research)
            .await
            .is_ok(),
        "the graph keeps its own vectors"
    );
    assert_eq!(
        graphs.list().await.unwrap_or_else(|e| panic!("{e}")),
        [
            named("default", None),
            named("research", Some(&["default", "coding"]))
        ]
    );
    assert_eq!(
        refusal(graphs.create_graph("research", &ontology).await),
        "graph research already exists"
    );
    assert_eq!(
        refusal(graphs.create_graph("default", &ontology).await),
        "graph default already exists"
    );

    put(&research, "mem-1", "kept").await;
    let later = Graphs::new(store.clone());
    let reopened = later
        .open_graph("research")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("the catalog lists research"));
    assert_eq!(content(&reopened, "mem-1").await.as_deref(), Some("kept"));
    assert_eq!(reopened.identity(), research.identity());
    assert!(
        later
            .open_graph("absent")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_none()
    );
    reopened.close().await.unwrap_or_else(|e| panic!("{e}"));

    const SCHEMAS: &str = "select count(*) from pg_namespace where nspname = $1";
    assert_eq!(count(&store, SCHEMAS, research.schema()).await, 1);
    assert_eq!(
        refusal(graphs.drop_graph("default").await),
        "the default graph cannot be dropped"
    );
    assert_eq!(graphs.drop_graph("research").await.ok(), Some(true));
    assert_eq!(count(&store, SCHEMAS, research.schema()).await, 0);
    assert_eq!(
        graphs.list().await.unwrap_or_else(|e| panic!("{e}")),
        [named("default", None)]
    );
    assert!(
        research
            .storage()
            .get_memory_by_id("mem-1", None)
            .await
            .is_err()
    );
    assert_eq!(graphs.drop_graph("research").await.ok(), Some(false));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn an_invalid_graph_name_is_refused_before_any_statement() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema, None).await;
    let graphs = Graphs::new(store.clone());
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    let long = "a".repeat(64);
    for name in [
        "",
        "Research",
        "1st",
        "a-b",
        "a\"; drop schema x; --",
        &long,
    ] {
        assert_eq!(
            refusal(graphs.create_graph(name, &[]).await),
            "Invalid graph name",
            "{name:?}"
        );
        assert_eq!(
            refusal(graphs.open_graph(name).await),
            "Invalid graph name",
            "{name:?}"
        );
        assert_eq!(
            refusal(graphs.drop_graph(name).await),
            "Invalid graph name",
            "{name:?}"
        );
    }
    assert_eq!(
        refusal(graphs.create_graph("research", &[]).await),
        "Database storage operation failed",
        "a valid name reaches the closed store"
    );
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn two_graphs_keep_the_same_memory_id_apart_in_storage_and_in_the_row_cache() {
    let Some((url, schema)) = target() else {
        return;
    };
    let cache = Arc::new(AnyCache::Memory(MemoryCache::new(
        MemoryCacheOptions::default(),
    )));
    let store = open(&url, &schema, Some(Arc::clone(&cache))).await;
    let twin = Graphs::new(store.clone())
        .create_graph("twin", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(twin.identity(), store.identity());
    twin.close().await.unwrap_or_else(|e| panic!("{e}"));
    run(
        &store,
        &format!(
            "update {schema}_g_twin.schema_version set identity = '{}'",
            store.identity()
        ),
    )
    .await;
    let graphs = Graphs::new(store.clone());
    let twin = graphs
        .open_graph("twin")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("the catalog lists twin"));
    assert_eq!(twin.identity(), store.identity());

    put(&store, "same", "in default").await;
    put(&twin, "same", "in twin").await;
    put(&store, "only", "default only").await;
    for at in [schema.clone(), format!("{schema}_g_twin")] {
        run(
            &store,
            &format!("update {at}.nodes set revision_from = 7 where id = 'same'"),
        )
        .await;
    }
    for _ in 0..2 {
        assert_eq!(content(&store, "same").await.as_deref(), Some("in default"));
        assert_eq!(content(&twin, "same").await.as_deref(), Some("in twin"));
        assert_eq!(content(&twin, "only").await, None);
    }

    let file = twin
        .storage()
        .get_memory_by_id("same", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("twin holds the id"));
    twin.storage()
        .remove_memory_file(Path::new(&file.locator))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(content(&twin, "same").await, None);
    assert_eq!(content(&store, "same").await.as_deref(), Some("in default"));
    assert_eq!(
        twin.storage()
            .read_all_memories(None)
            .await
            .map(|all| all.len())
            .ok(),
        Some(0)
    );

    assert_eq!(graphs.drop_graph("twin").await.ok(), Some(true));
    finish(&url, &schema, store).await;
    cache.close().await;
}

#[tokio::test]
async fn each_graph_counts_its_own_revisions() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema, None).await;
    let graphs = Graphs::new(store.clone());
    let other = graphs
        .create_graph("other", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let revisions = |s: &PostgresStore| {
        let (storage, state) = (s.storage(), s.state());
        async move {
            (
                storage
                    .memory_revision()
                    .await
                    .unwrap_or_else(|e| panic!("{e}")),
                state.revision().await.unwrap_or_else(|e| panic!("{e}")),
            )
        }
    };
    put(&store, "mem-1", "one").await;
    put(&store, "mem-2", "two").await;
    let (default_before, other_before) = (revisions(&store).await, revisions(&other).await);
    assert_eq!(
        other_before,
        (
            Some(format!("{}:0", other.identity())),
            format!("{}:0", other.identity())
        )
    );
    assert_eq!(
        default_before.1,
        format!("{}:2", store.identity()),
        "the default graph counted its own two writes"
    );

    put(&other, "mem-1", "one").await;
    other
        .state()
        .write("state/sample.json", "{}")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(revisions(&store).await, default_before);
    assert_eq!(
        revisions(&other).await,
        (
            Some(format!("{}:1", other.identity())),
            format!("{}:2", other.identity())
        )
    );
    assert_eq!(
        store.state().read("state/sample.json").await.ok().flatten(),
        None
    );

    assert_eq!(graphs.drop_graph("other").await.ok(), Some(true));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_version_six_store_migrates_in_place_and_is_the_default_graph() {
    let Some((url, schema)) = target() else {
        return;
    };
    let (client, driver) = crate::store::tests_support::v6(&url, &schema).await;
    let fm = format!(
        r#"{{"id":"mem-1","type":"fact","created":"{AT}","updated":"{AT}","source":"test","namespace":"default"}}"#
    );
    client
        .batch_execute(&format!(
            "insert into memories(id, namespace, frontmatter, content) values ('mem-1', 'default', '{fm}', 'kept'); \
             insert into graph_nodes(id, namespace, indexable, importance, confidence) values ('mem-1', 'default', true, 0.4, 0.6); \
             insert into documents(key, body) values ('default/documents.json', convert_to('{{}}', 'UTF8')); \
             insert into ingest_queue(namespace, source, kind, external_id, at, payload, created_ms, updated_ms) values ('default', 'observe', 'turn', 'o1', '{AT}', '{{}}', 0, 0)"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let identity: String = client
        .query_one("select identity::text from schema_version", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    drop(client);
    let _ = driver.await;

    let store = crate::store::tests_support::upgraded(&url, &schema).await;
    assert_eq!(store.graph(), "default");
    assert_eq!(store.identity(), identity);
    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((7, 7)))
    );
    assert_eq!(
        count(
            &store,
            "select count(*) from information_schema.columns where table_schema = $1 and column_name = 'namespace' and table_name in ('memories', 'graph_nodes', 'ingest_queue')",
            &schema,
        )
        .await,
        0
    );
    assert_eq!(content(&store, "mem-1").await.as_deref(), Some("kept"));
    let facts = store
        .storage()
        .graph_facts(&["default".to_owned()])
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_default();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].namespace, "default");
    assert_eq!(
        store
            .state()
            .read("default/documents.json")
            .await
            .ok()
            .flatten()
            .as_deref(),
        Some("{}")
    );
    assert_eq!(store.state().stats().await.map(|s| s.queued).ok(), Some(1));

    let graphs = Graphs::new(store.clone());
    let default = |ontology: Option<&str>| {
        vec![Graph {
            name: "default".to_owned(),
            ontology: ontology.map(|id| vec![id.to_owned()]),
            ontology_ref: crate::core::ontology::GraphOntology::Unset,
        }]
    };
    assert_eq!(graphs.list().await.ok(), Some(default(None)));
    for ids in [["default".to_owned()], ["coding".to_owned()]] {
        graphs
            .record_default_ontology(&ids)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            graphs.list().await.ok(),
            Some(default(Some("default"))),
            "the first recorded ontology stays"
        );
    }
    finish(&url, &schema, store).await;
}
