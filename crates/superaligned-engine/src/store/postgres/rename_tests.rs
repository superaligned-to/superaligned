use crate::core::types::{MemoryFrontmatter, MemoryWrite};
use crate::store::port::StorageLike;
use crate::store::tests_support::connect;

use super::{Graphs, PostgresOptions, PostgresStore, open_postgres_storage};

const AT: &str = "2026-03-01T00:00:00.000Z";

struct Scratch {
    admin: String,
    name: String,
    url: String,
}

impl Scratch {
    async fn new() -> Option<Self> {
        let Some(admin) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
            eprintln!("schema rename test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
            return None;
        };
        let name = format!("t_rename_{}", uuid::Uuid::new_v4().simple());
        let (client, driver) = connect(&admin).await;
        client
            .batch_execute(&format!("create database {name}"))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        drop(client);
        let _ = driver.await;
        let mut url = url::Url::parse(&admin).unwrap_or_else(|e| panic!("{e}"));
        url.set_path(&format!("/{name}"));
        Some(Self {
            admin,
            name,
            url: url.to_string(),
        })
    }

    async fn open(&self, schema: Option<&str>) -> Result<PostgresStore, String> {
        open_postgres_storage(PostgresOptions {
            url: self.url.clone(),
            schema: schema.map(str::to_owned),
            pool_max: None,
            index: crate::store::port::EmbeddingIndex::Scan,
        })
        .await
        .map_err(|e| e.to_string())
    }

    async fn exec(&self, sql: &str) {
        let (client, driver) = connect(&self.url).await;
        client
            .batch_execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        drop(client);
        let _ = driver.await;
    }

    async fn schemas(&self) -> Vec<String> {
        let (client, driver) = connect(&self.url).await;
        let names = client
            .query(
                "select nspname::text from pg_namespace where nspname like 'bfm%' or nspname like 'memory%' or nspname = 'superaligned' order by 1",
                &[],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .iter()
            .map(|row| row.get(0))
            .collect();
        drop(client);
        let _ = driver.await;
        names
    }

    async fn drop(self) {
        let (client, driver) = connect(&self.admin).await;
        let _ = client
            .batch_execute(&format!(
                "drop database if exists {} with (force)",
                self.name
            ))
            .await;
        drop(client);
        let _ = driver.await;
    }
}

async fn put(store: &PostgresStore, id: &str, content: &str) {
    store
        .storage()
        .write_memory(MemoryWrite {
            frontmatter: MemoryFrontmatter::new(id, "fact", AT, AT, "test", "default"),
            content: content.to_owned(),
        })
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

async fn legacy_layout(db: &Scratch) -> String {
    let legacy = db.open(Some("bfm")).await.unwrap_or_else(|e| panic!("{e}"));
    put(&legacy, "mem-default", "kept in default").await;
    let graphs = Graphs::new(legacy.clone());
    let research = graphs
        .create_graph("research")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    put(&research, "mem-research", "kept in research").await;
    let identity = legacy.identity().to_owned();
    research.close().await.unwrap_or_else(|e| panic!("{e}"));
    legacy.close().await.unwrap_or_else(|e| panic!("{e}"));
    identity
}

#[tokio::test]
async fn the_default_schema_is_memory() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    let fresh = db.open(None).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(fresh.schema(), "memory");
    fresh.close().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(db.schemas().await, ["memory"]);
    db.drop().await;
}

#[tokio::test]
async fn a_legacy_deployment_is_renamed_with_its_graphs_and_data() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    let identity = legacy_layout(&db).await;
    assert_eq!(db.schemas().await, ["bfm", "bfm_g_research"]);

    let store = db.open(None).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(db.schemas().await, ["memory", "memory_g_research"]);
    assert_eq!(store.schema(), "memory");
    assert_eq!(store.identity(), identity);
    assert_eq!(
        content(&store, "mem-default").await.as_deref(),
        Some("kept in default")
    );
    let graphs = Graphs::new(store.clone());
    let research = graphs
        .open_graph("research")
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("research survives the rename"));
    assert_eq!(research.schema(), "memory_g_research");
    assert_eq!(
        content(&research, "mem-research").await.as_deref(),
        Some("kept in research")
    );
    research.close().await.unwrap_or_else(|e| panic!("{e}"));
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    let again = db.open(None).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(again.identity(), identity);
    again.close().await.unwrap_or_else(|e| panic!("{e}"));
    db.drop().await;
}

#[tokio::test]
async fn an_unrelated_superaligned_schema_is_left_alone() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    let identity = legacy_layout(&db).await;
    db.exec("create schema superaligned; create table superaligned.agents (id int); insert into superaligned.agents values (3); create table superaligned.schema_migrations (version int)")
        .await;
    assert_eq!(
        db.schemas().await,
        ["bfm", "bfm_g_research", "superaligned"]
    );

    let store = db.open(None).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(store.identity(), identity);
    assert_eq!(
        content(&store, "mem-default").await.as_deref(),
        Some("kept in default")
    );
    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        db.schemas().await,
        ["memory", "memory_g_research", "superaligned"]
    );
    let (client, driver) = connect(&db.url).await;
    let rows = client
        .query("select id from superaligned.agents", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let tables: i64 = client
        .query_one(
            "select count(*) from pg_tables where schemaname = 'superaligned'",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    drop(client);
    let _ = driver.await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, i32>(0), 3);
    assert_eq!(tables, 2);
    db.drop().await;
}

#[tokio::test]
async fn a_graph_too_long_for_the_new_prefix_refuses_and_changes_nothing() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    legacy_layout(&db).await;
    let long = "g".repeat(55);
    db.exec(&format!(
        "create schema bfm_g_{long}; create table bfm_g_{long}.marker (id int); insert into bfm_g_{long}.marker values (1)"
    ))
    .await;
    let before = db.schemas().await;

    let err = db.open(None).await.err().unwrap_or_default();
    assert!(err.contains(&format!("graph \"{long}\"")), "{err}");
    assert!(err.contains("63 bytes"), "{err}");
    assert!(err.contains("export the graph"), "{err}");
    assert!(err.contains("at most 54 bytes"), "{err}");
    assert_eq!(db.schemas().await, before);

    let legacy = db.open(Some("bfm")).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        content(&legacy, "mem-default").await.as_deref(),
        Some("kept in default")
    );
    legacy.close().await.unwrap_or_else(|e| panic!("{e}"));
    db.drop().await;
}

#[tokio::test]
async fn both_schemas_present_refuses_and_changes_nothing() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    legacy_layout(&db).await;
    db.exec("create schema memory; create table memory.marker (id int); insert into memory.marker values (7)")
        .await;
    let before = db.schemas().await;
    assert_eq!(before, ["bfm", "bfm_g_research", "memory"]);

    let err = db.open(None).await.err().unwrap_or_default();
    assert!(err.contains("both exist"), "{err}");
    assert_eq!(db.schemas().await, before);

    let legacy = db.open(Some("bfm")).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        content(&legacy, "mem-default").await.as_deref(),
        Some("kept in default")
    );
    legacy.close().await.unwrap_or_else(|e| panic!("{e}"));
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_opens_rename_once_and_all_see_the_result() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    let identity = legacy_layout(&db).await;

    let tasks: Vec<_> = (0..6)
        .map(|_| {
            let url = db.url.clone();
            tokio::spawn(async move {
                open_postgres_storage(PostgresOptions {
                    url,
                    schema: None,
                    pool_max: None,
                    index: crate::store::port::EmbeddingIndex::Scan,
                })
                .await
                .map_err(|e| e.to_string())
            })
        })
        .collect();
    let mut opened = Vec::new();
    for task in tasks {
        opened.push(task.await.unwrap_or_else(|e| panic!("{e}")));
    }
    for store in opened {
        let store = store.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(store.schema(), "memory");
        assert_eq!(store.identity(), identity);
        assert_eq!(
            content(&store, "mem-default").await.as_deref(),
            Some("kept in default")
        );
        store.close().await.unwrap_or_else(|e| panic!("{e}"));
    }
    assert_eq!(db.schemas().await, ["memory", "memory_g_research"]);
    db.drop().await;
}

#[tokio::test]
async fn a_role_that_does_not_own_the_legacy_schema_gets_both_ways_out() {
    let Some(db) = Scratch::new().await else {
        return;
    };
    legacy_layout(&db).await;
    let role = format!("t_rename_app_{}", uuid::Uuid::new_v4().simple());
    db.exec(&format!(
        "create role {role} login password 'app'; grant create on database {} to {role}; grant usage, create on schema bfm, bfm_g_research to {role}",
        db.name
    ))
    .await;
    let before = db.schemas().await;
    let mut url = url::Url::parse(&db.url).unwrap_or_else(|e| panic!("{e}"));
    let _ = url.set_username(&role);
    let _ = url.set_password(Some("app"));

    let err = open_postgres_storage(PostgresOptions {
        url: url.to_string(),
        schema: None,
        pool_max: None,
        index: crate::store::port::EmbeddingIndex::Scan,
    })
    .await
    .err()
    .map(|e| e.to_string())
    .unwrap_or_default();
    assert!(
        err.contains("cannot rename PostgreSQL schema \"bfm\""),
        "{err}"
    );
    assert!(err.contains("alter schema bfm owner to"), "{err}");
    assert!(err.contains("?schema=bfm"), "{err}");
    assert_eq!(db.schemas().await, before);

    let admin = db.admin.clone();
    db.drop().await;
    let (client, driver) = connect(&admin).await;
    let _ = client
        .batch_execute(&format!("drop role if exists {role}"))
        .await;
    drop(client);
    let _ = driver.await;
}
