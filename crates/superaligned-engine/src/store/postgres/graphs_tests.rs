use crate::core::types::{MemoryFrontmatter, MemoryWrite};

use super::{Graph, Graphs, PostgresOptions, PostgresStore, open_postgres_storage};
use crate::store::port::StorageLike;

const AT: &str = "2026-03-01T00:00:00.000Z";

fn target() -> Option<(String, String)> {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL graph test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return None;
    };
    Some((url, format!("t_{}", uuid::Uuid::new_v4().simple())))
}

async fn open(url: &str, schema: &str) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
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
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());
    let named = |name: &str, is_default: bool| Graph {
        name: name.to_owned(),
        ontology_ref: crate::core::ontology::GraphOntology::Unset,
        is_default,
    };
    assert_eq!(store.graph(), "default");
    assert_eq!(
        graphs.list().await.unwrap_or_else(|e| panic!("{e}")),
        [named("default", true)]
    );

    let research = graphs
        .create_graph("research")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(research.graph(), "research");
    assert_eq!(research.schema(), format!("{schema}_g_research"));
    assert_eq!(
        research.storage().schema_version().await.ok(),
        Some(Some((
            i64::from(crate::store::schema::CURRENT_VERSION),
            i64::from(crate::store::schema::CURRENT_VERSION)
        ))),
        "the graph ran its own ladder"
    );
    assert_eq!(
        graphs.list().await.unwrap_or_else(|e| panic!("{e}")),
        [named("default", true), named("research", false)]
    );
    assert_eq!(
        refusal(graphs.create_graph("research").await),
        "graph research already exists"
    );
    assert_eq!(
        refusal(graphs.create_graph("default").await),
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
        [named("default", true)]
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
    let store = open(&url, &schema).await;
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
            refusal(graphs.create_graph(name).await),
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
        refusal(graphs.create_graph("research").await),
        "Database storage operation failed",
        "a valid name reaches the closed store"
    );
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn two_graphs_keep_the_same_memory_id_apart() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let twin = Graphs::new(store.clone())
        .create_graph("twin")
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

    assert!(
        twin.storage()
            .erase_node("same")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );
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
}

#[tokio::test]
async fn each_graph_counts_its_own_revisions() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());
    let other = graphs
        .create_graph("other")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let revisions = |s: &PostgresStore| {
        let storage = s.storage();
        async move {
            storage
                .memory_revision()
                .await
                .unwrap_or_else(|e| panic!("{e}"))
        }
    };
    put(&store, "mem-1", "one").await;
    put(&store, "mem-2", "two").await;
    let (default_before, other_before) = (revisions(&store).await, revisions(&other).await);
    assert_eq!(other_before, Some(format!("{}:0", other.identity())));
    assert_eq!(
        default_before,
        Some(format!("{}:2", store.identity())),
        "the default graph counted its own two writes"
    );

    put(&other, "mem-1", "one").await;
    assert_eq!(revisions(&store).await, default_before);
    assert_eq!(
        revisions(&other).await,
        Some(format!("{}:1", other.identity()))
    );

    assert_eq!(graphs.drop_graph("other").await.ok(), Some(true));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn set_graph_ontology_updates_existing_rows_and_reports_missing() {
    use crate::core::ontology::{GraphOntology, OntologyRef};

    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());
    graphs
        .create_graph("rebind_me")
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let pinned = GraphOntology::Pinned(OntologyRef {
        graph: "onto_v1".to_owned(),
        revision: 3,
    });
    assert_eq!(
        graphs.set_graph_ontology("rebind_me", &pinned).await.ok(),
        Some(true)
    );
    assert_eq!(
        graphs
            .get("rebind_me")
            .await
            .ok()
            .flatten()
            .map(|g| g.ontology_ref),
        Some(pinned)
    );
    assert_eq!(
        graphs
            .set_graph_ontology("rebind_me", &GraphOntology::None)
            .await
            .ok(),
        Some(true)
    );
    assert_eq!(
        graphs
            .get("rebind_me")
            .await
            .ok()
            .flatten()
            .map(|g| g.ontology_ref),
        Some(GraphOntology::None)
    );
    assert_eq!(
        graphs
            .set_graph_ontology("absent", &GraphOntology::None)
            .await
            .ok(),
        Some(false)
    );

    assert_eq!(graphs.drop_graph("rebind_me").await.ok(), Some(true));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn many_graphs_share_a_bounded_pool_without_exhaustion_or_leakage() {
    let Some((url, schema)) = target() else {
        return;
    };
    let pool_max = 4usize;
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        pool_max: Some(pool_max),
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let graphs = Graphs::new(store.clone());

    let mut opened = Vec::new();
    for idx in 0..25usize {
        let name = format!("u_{idx:02}");
        let g = graphs
            .create_graph(&name)
            .await
            .unwrap_or_else(|e| panic!("create {name}: {e}"));
        opened.push((idx, name, g));
    }

    let mut writers = tokio::task::JoinSet::new();
    for (idx, _name, g) in &opened {
        let idx = *idx;
        let g = g.clone();
        writers.spawn(async move {
            put(&g, "shared-id", &format!("tenant-secret-{idx}")).await;
        });
    }
    while let Some(res) = writers.join_next().await {
        res.unwrap_or_else(|e| panic!("writer join: {e}"));
    }

    let mut readers = tokio::task::JoinSet::new();
    for (idx, _name, g) in &opened {
        let idx = *idx;
        let g = g.clone();
        readers.spawn(async move {
            let got = content(&g, "shared-id").await;
            assert_eq!(
                got.as_deref(),
                Some(format!("tenant-secret-{idx}").as_str()),
                "graph {idx} saw wrong content"
            );
        });
    }
    while let Some(res) = readers.join_next().await {
        res.unwrap_or_else(|e| panic!("reader join: {e}"));
    }

    let live = store.backend().pool.live_connections();
    assert!(
        live <= pool_max,
        "shared pool opened {live} connections, exceeding pool_max {pool_max}"
    );

    for (_idx, name, _g) in opened {
        assert_eq!(graphs.drop_graph(&name).await.ok(), Some(true));
    }
    assert_eq!(
        graphs.list().await.unwrap_or_else(|e| panic!("{e}")).len(),
        1
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn graph_rename_movable_default_and_base_schema_deletion_preserve_data() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());

    put(&store, "mem-orig", "stored in original default").await;
    let work = graphs
        .create_graph("work")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    put(&work, "mem-work", "stored in work").await;

    let renamed_default = graphs
        .update_graph("default", Some("personal"), None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("personal missing"));
    assert_eq!(renamed_default.name, "personal");
    assert!(renamed_default.is_default);
    assert_eq!(
        graphs.default_graph_name().await.ok().as_deref(),
        Some("personal")
    );
    assert!(
        graphs
            .open_graph("default")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .is_none()
    );
    let personal = graphs
        .open_graph("personal")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("personal store missing"));
    assert_eq!(personal.graph(), "personal");
    assert_eq!(
        content(&personal, "mem-orig").await.as_deref(),
        Some("stored in original default")
    );

    assert_eq!(
        refusal(graphs.drop_graph("personal").await),
        "the default graph cannot be dropped"
    );
    assert_eq!(
        refusal(graphs.update_graph("personal", Some("work"), None).await),
        "graph work already exists"
    );
    assert_eq!(
        refusal(
            graphs
                .update_graph("personal", Some("Bad-Name"), None)
                .await
        ),
        "Invalid graph name"
    );
    assert!(
        refusal(graphs.update_graph("personal", None, Some(false)).await)
            .contains("cannot unset default graph")
    );

    let moved = graphs
        .update_graph("work", Some("company"), Some(true))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("company missing"));
    assert_eq!(moved.name, "company");
    assert!(moved.is_default);
    assert_eq!(
        graphs.default_graph_name().await.ok().as_deref(),
        Some("company")
    );
    assert_eq!(
        graphs
            .get("personal")
            .await
            .ok()
            .flatten()
            .map(|g| g.is_default),
        Some(false)
    );
    assert_eq!(
        refusal(graphs.drop_graph("company").await),
        "the default graph cannot be dropped"
    );

    assert_eq!(graphs.drop_graph("personal").await.ok(), Some(true));
    let recreated_work = graphs
        .create_graph("work")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    put(&recreated_work, "mem-new-work", "new work slot").await;
    assert_eq!(
        content(&recreated_work, "mem-new-work").await.as_deref(),
        Some("new work slot")
    );

    let company = graphs
        .open_graph("company")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("company store missing"));
    assert_eq!(
        content(&company, "mem-work").await.as_deref(),
        Some("stored in work")
    );

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    let reopened = open(&url, &schema).await;
    let reopened_graphs = Graphs::new(reopened.clone());
    assert_eq!(
        reopened_graphs.default_graph_name().await.ok().as_deref(),
        Some("company")
    );
    let listed: Vec<(String, bool)> = reopened_graphs
        .list()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .into_iter()
        .map(|g| (g.name, g.is_default))
        .collect();
    assert_eq!(
        listed,
        vec![("company".to_owned(), true), ("work".to_owned(), false)]
    );

    assert_eq!(reopened_graphs.drop_graph("work").await.ok(), Some(true));
    reopened.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
    crate::store::tests_support::drop_schema(&url, company.schema()).await;
}
