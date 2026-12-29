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

#[tokio::test]
async fn creating_sibling_named_default_does_not_install_catalog_tables_and_rename_closes_stale_handles()
 {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());

    let stale_default = graphs
        .open_graph("default")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("default open"));
    put(&stale_default, "mem-a", "original default data").await;

    let work = graphs
        .create_graph("work")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    graphs
        .update_graph("work", None, Some(true))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    graphs
        .update_graph("default", Some("personal"), None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    assert!(
        stale_default
            .storage()
            .get_memory_by_id("mem-a", None)
            .await
            .is_err(),
        "stale handle to renamed graph must be closed"
    );

    let sibling_default = graphs
        .create_graph("default")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(sibling_default.schema(), schema);
    put(&sibling_default, "mem-b", "sibling default data").await;
    assert_eq!(
        content(&sibling_default, "mem-b").await.as_deref(),
        Some("sibling default data")
    );

    let catalog_table = format!("\"{}\".graphs", sibling_default.schema());
    let has_catalog: Option<String> = store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .client()
        .query_one("select to_regclass($1)::text", &[&catalog_table])
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    assert_eq!(
        has_catalog, None,
        "sibling graph named default must not install catalog tables"
    );

    assert_eq!(graphs.drop_graph("default").await.ok(), Some(true));
    assert_eq!(graphs.drop_graph("personal").await.ok(), Some(true));
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
    crate::store::tests_support::drop_schema(&url, work.schema()).await;
}

#[tokio::test]
async fn rename_merges_overlapping_token_grants_and_rejects_metamodel_as_default() {
    use crate::core::ontology::GraphOntology;

    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());

    let onto = graphs
        .create_graph_with("onto_meta", &GraphOntology::Metamodel)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        refusal(graphs.update_graph("onto_meta", None, Some(true)).await)
            .contains("schema graph cannot be set as the default graph")
    );

    let alpha = graphs
        .create_graph("alpha")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    run(
        &store,
        "insert into users(id, kind, name) values ('u1', 'user', 'Ada');
         insert into tokens(id, hash, user_id) values ('t1', 'h1', 'u1');
         insert into token_grants(token_id, graph, scopes) values ('t1', 'alpha', 1), ('t1', 'beta', 2);",
    )
    .await;

    let renamed = graphs
        .update_graph("alpha", Some("beta"), None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("beta missing"));
    assert_eq!(renamed.name, "beta");

    let old_grants = count(
        &store,
        "select count(*) from token_grants where graph = $1",
        "alpha",
    )
    .await;
    assert_eq!(old_grants, 0);
    let merged_scopes: i16 = store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .client()
        .query_one(
            "select scopes from token_grants where token_id = 't1' and graph = 'beta'",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    assert_eq!(merged_scopes, 3);

    assert_eq!(graphs.drop_graph("beta").await.ok(), Some(true));
    assert_eq!(graphs.drop_graph("onto_meta").await.ok(), Some(true));
    drop((alpha, onto));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_rolled_back_transaction_leaves_its_connection_in_the_right_graph() {
    let Some((url, schema)) = target() else {
        return;
    };
    let here = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        pool_max: Some(1),
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let graphs = Graphs::new(here.clone());
    let there = graphs
        .create_graph("there")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for store in [&here, &there] {
        put(store, "mem-1", store.graph()).await;
    }
    let session = "select pg_backend_pid()::bigint where $1 = ''";
    let in_graph =
        "select count(*) from pg_namespace where nspname = current_schema() and nspname = $1";
    let pid = count(&here, session, "").await;

    for last_step in ["select 1", "select 1 / 0"] {
        for (last, store) in [(&here, &there), (&there, &here)] {
            assert_eq!(content(last, "mem-1").await.as_deref(), Some(last.graph()));
            let undone = store
                .backend()
                .transaction_result(|| async {
                    put(store, "mem-2", "undone").await;
                    let client = store.backend().active_client()?;
                    client
                        .execute(last_step, &[])
                        .await
                        .map_err(super::store_error)?;
                    Err::<(), _>(crate::store::port::StoreError::message("undo"))
                })
                .await;
            assert!(undone.is_err());
            for next in [store, last, store] {
                assert_eq!(count(next, in_graph, next.schema()).await, 1);
                assert_eq!(content(next, "mem-1").await.as_deref(), Some(next.graph()));
                assert_eq!(content(next, "mem-2").await, None);
            }
        }
    }
    assert_eq!(count(&here, session, "").await, pid);
    assert_eq!(graphs.drop_graph("there").await.ok(), Some(true));
    finish(&url, &schema, here).await;
}

#[tokio::test]
async fn a_statement_that_was_given_up_does_not_hold_up_the_next_one() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let backend = store.backend();
    let limit = std::time::Duration::from_millis(200);
    let sql = format!(
        "select repeat('x', 100000), pg_sleep(n * 20)::text \
from generate_series(0, 1) n where '{schema}' <> ''"
    );
    let client = async || {
        backend
            .work_client()
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    };
    let one = async || {
        let work = client().await;
        work.client()
            .query("select 1", &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    };
    one().await;
    let live = backend.pool.live_connections();
    one().await;
    assert_eq!(backend.pool.live_connections(), live);

    let work = client().await;
    let query = async {
        let work = work;
        work.client().query(&sql, &[]).await.map(|_| ())
    };
    assert!(tokio::time::timeout(limit, query).await.is_err());
    let mut seen = 0;
    let work = client().await;
    let stream = async {
        let work = work;
        super::vectors::Scan::stream(work.client(), &sql, &[], |_| seen += 1).await
    };
    assert!(tokio::time::timeout(limit, stream).await.is_err());
    assert_eq!(seen, 1);
    tokio::time::timeout(std::time::Duration::from_secs(1), one())
        .await
        .unwrap_or_else(|_| panic!("the next statement waited"));

    let running = "select count(*) from pg_stat_activity where state = 'active' \
and pid <> pg_backend_pid() and query like '%pg_sleep(n * 20)%' and strpos(query, $1) > 0";
    for _ in 0..25 {
        if count(&store, running, &schema).await == 0 {
            break;
        }
        tokio::time::sleep(limit).await;
    }
    assert_eq!(count(&store, running, &schema).await, 0);
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn opening_a_graph_does_not_hold_up_the_others() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = std::sync::Arc::new(Graphs::new(store.clone()));
    for name in ["slow", "ready"] {
        graphs
            .create_graph(name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    graphs.forget("slow").await;

    let (raw, driver) = crate::store::tests_support::connect(&url).await;
    raw.batch_execute(&format!(
        "begin; lock table {schema}_g_slow.schema_version in access exclusive mode"
    ))
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let start = || {
        let graphs = std::sync::Arc::clone(&graphs);
        tokio::spawn(async move { graphs.open_graph("slow").await })
    };
    let openers = [start(), start()];
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let ready = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        graphs.open_graph("ready"),
    )
    .await
    .unwrap_or_else(|_| panic!("the open graph waited for the other one"))
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(ready.is_some());
    assert!(openers.iter().all(|opener| !opener.is_finished()));

    let forgetting = std::sync::Arc::clone(&graphs);
    let forgetting = tokio::spawn(async move { forgetting.forget("slow").await });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    raw.batch_execute("rollback")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut opened = Vec::new();
    for opener in openers {
        let found = opener
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .unwrap_or_else(|e| panic!("{e}"));
        opened.push(found.unwrap_or_else(|| panic!("the graph exists")));
    }
    assert!(std::sync::Arc::ptr_eq(
        &opened[0].storage.backend,
        &opened[1].storage.backend
    ));
    forgetting.await.unwrap_or_else(|e| panic!("{e}"));
    let again = graphs
        .open_graph("slow")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("the graph exists"));
    assert!(!std::sync::Arc::ptr_eq(
        &opened[0].storage.backend,
        &again.storage.backend
    ));

    drop(raw);
    let _ = driver.await;
    for name in ["slow", "ready"] {
        assert_eq!(graphs.drop_graph(name).await.ok(), Some(true));
    }
    finish(&url, &schema, store).await;
}
