//! The PostgreSQL vector lane: the shared vector scenario against
//! `PgVectors`, plus what is PostgreSQL's own (the mode choice, the tables
//! riding the main ladder, the version-6 upgrade, revision bumps). Depends on
//! the environment like `contract_pg_round_trip`;
//! `BFM_TEST_PG_VECTOR_MODE=native|portable` makes CI assert which image
//! it ran against.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bfm_engine::store::port::{StateStore, StorageLike, StoreError};
use bfm_engine::store::postgres::{
    Graphs, PostgresOptions, PostgresStore, open_postgres_storage, open_postgres_storage_backed,
};
use bfm_engine::store::postgres_vectors::{VectorMode, ensure_vector_schema};
use bfm_engine::store::schema::{
    CREATE_SCHEMA_VERSION_TABLE, CURRENT_VERSION, INSERT_SCHEMA_VERSION, VERSION_1_STATEMENTS,
    VERSION_2_STATEMENTS, VERSION_3_STATEMENTS, VERSION_4_STATEMENTS, VERSION_5_STATEMENTS,
    VERSION_6_STATEMENTS,
};
use bfm_engine::store::testing::seed_nodes;
use bfm_engine::store::vectors::{
    AnyVectorStore, Owner, ScoredRow, SpaceHeader, VectorError, VectorRow,
};
use bfm_tests::conformance::{self, ok, write_in};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

fn database_url() -> Option<String> {
    let url = bfm_engine::core::compat::env_var("BFM_TEST_DATABASE_URL");
    if url.is_none() {
        eprintln!("note: PostgreSQL vector lane skipped (set BFM_TEST_DATABASE_URL)");
    }
    url
}

fn schema() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("test_{nanos:x}{:x}", N.fetch_add(1, Ordering::SeqCst))
}

async fn admin(url: &str) -> Client {
    let mut cfg: Config = url.parse().unwrap_or_else(|err| panic!("{err}"));
    cfg.ssl_mode(SslMode::Disable);
    let (client, conn) = cfg
        .connect(NoTls)
        .await
        .unwrap_or_else(|err| panic!("admin connection: {err}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
}

async fn open(url: &str, schema: &str) -> PostgresStore {
    ok(
        open_postgres_storage(PostgresOptions {
            url: url.to_owned(),
            schema: Some(schema.to_owned()),
            cache: None,
            pool_max: None,
        })
        .await,
        "open",
    )
}

async fn vectors(store: &PostgresStore) -> AnyVectorStore {
    AnyVectorStore::Postgres(ok(ensure_vector_schema(store).await, "ensure"))
}

async fn finish(url: &str, schema: &str, store: PostgresStore) {
    let _ = store.close().await;
    let _ = admin(url)
        .await
        .batch_execute(&format!("drop schema if exists {schema} cascade"))
        .await;
}

fn expected_mode() -> Option<VectorMode> {
    match bfm_engine::core::compat::env_var("BFM_TEST_PG_VECTOR_MODE")?.as_str() {
        "native" => Some(VectorMode::Native),
        "portable" => Some(VectorMode::Portable),
        other => panic!("BFM_TEST_PG_VECTOR_MODE={other}"),
    }
}

fn header(id: &str, model: &str, dims: u32) -> SpaceHeader {
    SpaceHeader {
        id: id.to_owned(),
        model: model.to_owned(),
        dimensions: dims,
        revision: None,
    }
}

fn row(owner: Owner, space: &str, id: &str, v: &[f32]) -> VectorRow {
    VectorRow {
        owner,
        space_id: space.to_owned(),
        hash: None,
        memory_id: id.to_owned(),
        v: v.to_vec(),
    }
}

fn ranked(hits: &[ScoredRow]) -> Vec<(&str, i64)> {
    hits.iter()
        .map(|h| (h.memory_id.as_str(), (h.score * 1000.0).round() as i64))
        .collect()
}

async fn nearest(vecs: &AnyVectorStore, owner: Owner, space: &str, q: &[f32]) -> Vec<ScoredRow> {
    ok(vecs.search(owner, space, q, 10).await, "search")
}

async fn version_six(url: &str, schema: &str, mode: VectorMode) -> Client {
    let client = admin(url).await;
    let run = |sql: String| {
        let client = &client;
        async move {
            client
                .batch_execute(&sql)
                .await
                .unwrap_or_else(|err| panic!("{sql}: {err:?}"));
        }
    };
    run(format!(
        "create schema {schema}; set search_path to {schema}"
    ))
    .await;
    run(CREATE_SCHEMA_VERSION_TABLE.to_owned()).await;
    for statement in VERSION_1_STATEMENTS {
        run(statement.to_owned()).await;
    }
    let identity: String = client
        .query_one("select gen_random_uuid()::text", &[])
        .await
        .unwrap_or_else(|err| panic!("{err:?}"))
        .get(0);
    client
        .execute(INSERT_SCHEMA_VERSION, &[&identity])
        .await
        .unwrap_or_else(|err| panic!("{err:?}"));
    for statement in VERSION_2_STATEMENTS
        .iter()
        .chain(&VERSION_3_STATEMENTS)
        .chain(&VERSION_4_STATEMENTS)
        .chain(&VERSION_5_STATEMENTS)
        .chain(&VERSION_6_STATEMENTS)
    {
        run((*statement).to_owned()).await;
    }
    let ty = match mode {
        VectorMode::Native => {
            run("create extension if not exists vector schema public".to_owned()).await;
            "public.vector"
        }
        VectorMode::Portable => "real[]",
    };
    run(format!(
        "create table vector_schema_version (singleton boolean primary key default true check (singleton), \
         version integer not null, mode text not null, revision bigint not null default 0); \
         insert into vector_schema_version(version, mode) values (1, '{}'); \
         create table vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text); \
         create table vectors (namespace text not null, space_id text not null references vector_spaces, \
         hash text not null, memory_id text not null, embedding {ty} not null, primary key (namespace, space_id, hash)); \
         create index vectors_ns_space_id on vectors (namespace, space_id, memory_id)",
        mode.as_str()
    ))
    .await;
    client
}

#[tokio::test]
async fn vectors_conform_in_the_mode_the_database_allows() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = ok(ensure_vector_schema(&store).await, "ensure");
    eprintln!("mode={}", vecs.mode().as_str());
    if let Some(want) = expected_mode() {
        assert_eq!(vecs.mode(), want);
    }
    let state = store.state();
    let rev = ok(state.revision().await, "revision");
    conformance::vectors_upsert_search_and_forget_by_owner(
        &store.storage(),
        &AnyVectorStore::Postgres(vecs),
    )
    .await;
    assert_ne!(ok(state.revision().await, "revision"), rev);
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn the_vector_tables_ride_the_main_ladder_and_the_mode_is_chosen_once() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let first = ok(ensure_vector_schema(&store).await, "ensure").mode();
    let again = ok(ensure_vector_schema(&store).await, "ensure again").mode();
    assert_eq!(first, again);
    let a = admin(&url).await;
    let row = a
        .query_one(
            &format!(
                "select version, vector_mode, to_regclass('{s}.vector_schema_version') is null, \
                 (select count(*) from information_schema.tables where table_schema = '{s}' \
                 and table_name in ('vectors', 'vector_spaces')) from {s}.schema_version"
            ),
            &[],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(row.get::<_, i32>(0), CURRENT_VERSION);
    assert_eq!(row.get::<_, String>(1), first.as_str());
    assert!(row.get::<_, bool>(2), "the vector ladder is gone");
    assert_eq!(row.get::<_, i64>(3), 2, "the tables live in the schema");
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_portable_store_stays_portable_when_pgvector_appears() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    drop(version_six(&url, &s, VectorMode::Portable).await);
    let store = open(&url, &s).await;
    let vecs = ok(ensure_vector_schema(&store).await, "ensure");
    assert_eq!(vecs.mode(), VectorMode::Portable);
    conformance::vectors_upsert_search_and_forget_by_owner(
        &store.storage(),
        &AnyVectorStore::Postgres(vecs),
    )
    .await;
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn the_vector_revision_is_bumped_only_at_the_commit() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = Arc::new(vectors(&store).await);
    let a = admin(&url).await;
    let rev = || async {
        a.query_one(
            &format!("select vector_revision from {s}.schema_version"),
            &[],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"))
        .get::<_, i64>(0)
    };
    let r0 = rev().await;
    let probe = admin(&url).await;
    let lock_sql = format!("select vector_revision from {s}.schema_version for update nowait");
    let space = header("m@2", "m", 2);
    let free = ok(
        store
            .state()
            .with_lock_result("vectors-test", || {
                let vecs = Arc::clone(&vecs);
                let space = space.clone();
                async move {
                    for id in ["turn-1", "turn-2"] {
                        vecs.upsert(&space, vec![row(Owner::Turn, "m@2", id, &[1.0, 0.0])])
                            .await?;
                    }
                    Ok(probe.query(&lock_sql, &[]).await.is_ok())
                }
            })
            .await,
        "commit",
    );
    assert!(free, "the revision row must not be held before the commit");
    assert_eq!(rev().await, r0 + 1, "one bump per committing transaction");

    let rolled = store
        .state()
        .with_lock_result("vectors-test", || {
            let vecs = Arc::clone(&vecs);
            let space = space.clone();
            async move {
                vecs.upsert(&space, vec![row(Owner::Turn, "m@2", "turn-3", &[1.0, 0.0])])
                    .await?;
                Err::<(), _>(StoreError::message("rolled back"))
            }
        })
        .await;
    assert!(rolled.is_err());
    assert_eq!(rev().await, r0 + 1, "a rollback leaves the revision alone");
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_space_never_changes_once_created() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = vectors(&store).await;
    seed_nodes(&store.storage(), &["a", "b"]).await;
    let made = header("shared", "first-model", 2);
    ok(
        vecs.upsert(&made, vec![row(Owner::Node, "shared", "a", &[1.0, 0.0])])
            .await,
        "create",
    );

    for other in [
        header("shared", "first-model", 3),
        header("shared", "second-model", 2),
        SpaceHeader {
            revision: Some("r2".to_owned()),
            ..made.clone()
        },
    ] {
        let v = vec![1.0; other.dimensions as usize];
        let refused = vecs
            .upsert(&other, vec![row(Owner::Node, "shared", "b", &v)])
            .await;
        assert!(
            matches!(refused, Err(VectorError::Space(_))),
            "{other:?}: {refused:?}"
        );
    }
    assert_eq!(ok(vecs.space("shared").await, "space"), Some(made.clone()));
    assert_eq!(ok(vecs.count(Owner::Node, "shared").await, "count"), 1);

    ok(
        vecs.upsert(&made, vec![row(Owner::Node, "shared", "b", &[0.0, 1.0])])
            .await,
        "the same space takes more rows",
    );
    let next = header("second-model@2", "second-model", 2);
    ok(
        vecs.upsert(&next, vec![row(Owner::Node, &next.id, "b", &[1.0, 0.0])])
            .await,
        "a new model is a new space",
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, "shared", &[1.0, 0.0]).await),
        [("a", 1000), ("b", 0)]
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, &next.id, &[1.0, 0.0]).await),
        [("b", 1000)]
    );
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_vector_no_space_can_rank_is_refused_before_any_statement() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = vectors(&store).await;
    let space = header("m@2", "m", 2);
    ok(store.close().await, "close");

    for bad in [
        vec![f32::NAN, 1.0],
        vec![f32::INFINITY, 1.0],
        vec![f32::NEG_INFINITY, 1.0],
        vec![0.0, 0.0],
        vec![1.0],
        vec![1.0, 0.0, 0.0],
    ] {
        let refused = vecs
            .upsert(&space, vec![row(Owner::Turn, "m@2", "turn-1", &bad)])
            .await;
        assert!(
            matches!(refused, Err(VectorError::Invalid(_))),
            "{bad:?}: {refused:?}"
        );
    }
    let elsewhere = vecs
        .upsert(&space, vec![row(Owner::Turn, "n@2", "turn-1", &[1.0, 0.0])])
        .await;
    assert!(matches!(elsewhere, Err(VectorError::Invalid(_))));
    let sound = vecs
        .upsert(&space, vec![row(Owner::Turn, "m@2", "turn-1", &[1.0, 0.0])])
        .await;
    assert!(
        matches!(sound, Err(VectorError::Store(_))),
        "a sound vector reaches the closed store: {sound:?}"
    );
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_node_vector_needs_its_node_and_goes_with_it() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let vecs = vectors(&store).await;
    let storage = store.storage();
    let space = header("m@2", "m", 2);
    let kept = ok(
        storage.write_memory(write_in("kept", "default")).await,
        "write",
    );
    let gone = ok(
        storage.write_memory(write_in("gone", "default")).await,
        "write",
    );

    let orphan = vecs
        .upsert(
            &space,
            vec![
                row(Owner::Node, "m@2", "kept", &[1.0, 0.0]),
                row(Owner::Node, "m@2", "absent", &[1.0, 0.0]),
            ],
        )
        .await;
    assert!(matches!(orphan, Err(VectorError::NoNode(_))), "{orphan:?}");
    assert_eq!(ok(vecs.space("m@2").await, "space"), None);
    assert_eq!(
        ok(vecs.count(Owner::Node, "m@2").await, "count"),
        0,
        "a refused write stores no row of its batch"
    );

    ok(
        vecs.upsert(
            &space,
            vec![
                row(Owner::Node, "m@2", "kept", &[1.0, 0.0]),
                row(Owner::Node, "m@2", "gone", &[0.6, 0.8]),
                row(Owner::Turn, "m@2", "gone", &[0.0, 1.0]),
            ],
        )
        .await,
        "upsert",
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, "m@2", &[1.0, 0.0]).await),
        [("kept", 1000), ("gone", 600)]
    );

    ok(storage.remove_memory_file(Path::new(&gone)).await, "remove");
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, "m@2", &[1.0, 0.0]).await),
        [("kept", 1000)],
        "a removed node takes its vectors along"
    );
    assert_eq!(ok(vecs.count(Owner::Node, "m@2").await, "count"), 1);
    assert_eq!(
        ok(vecs.count(Owner::Turn, "m@2").await, "count"),
        1,
        "a turn is not the node that shares its id"
    );
    ok(storage.remove_memory_file(Path::new(&kept)).await, "remove");
    assert!(
        nearest(&vecs, Owner::Node, "m@2", &[1.0, 0.0])
            .await
            .is_empty()
    );
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn two_graphs_hold_one_space_id_at_different_widths() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let store = open(&url, &s).await;
    let graphs = Graphs::new(store.clone());
    let other = ok(graphs.create_graph("other", &[]).await, "create");
    let (here, there) = (vectors(&store).await, vectors(&other).await);
    seed_nodes(&store.storage(), &["n1"]).await;
    seed_nodes(&other.storage(), &["n1", "n2"]).await;

    let (narrow, wide) = (header("shared", "m", 2), header("shared", "big", 3));
    ok(
        here.upsert(&narrow, vec![row(Owner::Node, "shared", "n1", &[1.0, 0.0])])
            .await,
        "default",
    );
    ok(
        there
            .upsert(
                &wide,
                vec![
                    row(Owner::Node, "shared", "n1", &[0.0, 0.0, 1.0]),
                    row(Owner::Node, "shared", "n2", &[0.0, 1.0, 0.0]),
                ],
            )
            .await,
        "other",
    );
    assert_eq!(
        ok(here.space("shared").await, "space"),
        Some(narrow.clone())
    );
    assert_eq!(ok(there.space("shared").await, "space"), Some(wide.clone()));
    assert_eq!(
        ranked(&nearest(&here, Owner::Node, "shared", &[1.0, 0.0]).await),
        [("n1", 1000)]
    );
    assert_eq!(
        ranked(&nearest(&there, Owner::Node, "shared", &[0.0, 1.0, 0.0]).await),
        [("n2", 1000), ("n1", 0)]
    );
    let crossed = here
        .upsert(
            &wide,
            vec![row(Owner::Node, "shared", "n1", &[0.0, 0.0, 1.0])],
        )
        .await;
    assert!(matches!(crossed, Err(VectorError::Space(_))), "{crossed:?}");

    assert_eq!(graphs.drop_graph("other").await.ok(), Some(true));
    assert_eq!(
        ranked(&nearest(&here, Owner::Node, "shared", &[1.0, 0.0]).await),
        [("n1", 1000)],
        "dropping a graph leaves the other's vectors"
    );
    finish(&url, &s, store).await;
}

#[tokio::test]
async fn a_version_six_store_keeps_its_vectors_and_its_neighbours() {
    let Some(url) = database_url() else {
        return;
    };
    let s = schema();
    let mode = expected_mode().unwrap_or(VectorMode::Portable);
    let client = version_six(&url, &s, mode).await;
    let cast = match mode {
        VectorMode::Native => "::public.vector",
        VectorMode::Portable => "",
    };
    for id in ["mem-a", "mem-b", "mem-c"] {
        let fm = format!(
            r#"{{"id":"{id}","category":"fact","created":"2026-03-01T00:00:00.000Z","updated":"2026-03-01T00:00:00.000Z","source":"test","namespace":"default"}}"#
        );
        client
            .execute(
                "insert into memories(id, namespace, frontmatter, content) values ($1, 'default', $2::text::jsonb, $1)",
                &[&id, &fm],
            )
            .await
            .unwrap_or_else(|err| panic!("{id}: {err}"));
    }
    client
        .batch_execute(
            "insert into vector_spaces(space_id, model, dimensions, revision) values ('m@3', 'm', 3, null), ('old@2', 'old', 2, 'r1'); \
             update vector_schema_version set revision = 12",
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    for (ns, space, hash, id, v) in [
        ("default", "m@3", "h-a", "mem-a", "{1,0,0}"),
        ("default", "m@3", "h-b-before", "mem-b", "{0,0,1}"),
        ("default", "m@3", "h-b", "mem-b", "{0.8,0.6,0}"),
        ("default", "m@3", "h-c", "mem-c", "{0,1,0}"),
        ("default", "m@3", "h-gone", "mem-gone", "{1,0,0}"),
        ("default", "old@2", "h-a", "mem-a", "{0,1}"),
        ("sources:default", "m@3", "h-t1", "turn-1", "{1,0,0}"),
        ("sources:default", "m@3", "h-t2", "turn-2", "{0.6,0.8,0}"),
        ("janitor-entities:default", "m@3", "h-j", "mem-a", "{0,0,1}"),
    ] {
        client
            .execute(
                &format!(
                    "insert into vectors(namespace, space_id, hash, memory_id, embedding) values ($1, $2, $3, $4, $5::text::real[]{cast})"
                ),
                &[&ns, &space, &hash, &id, &v],
            )
            .await
            .unwrap_or_else(|err| panic!("{hash}: {err}"));
    }
    drop(client);

    struct NoopBackup;
    impl bfm_engine::store::upgrade::Backup for NoopBackup {
        fn take<'a>(
            &'a self,
            _old: &'a bfm_engine::store::upgrade::Old,
        ) -> bfm_engine::store::backup::BoxFut<'a, Result<String, StoreError>> {
            Box::pin(async { Ok("test-noop".to_owned()) })
        }
    }

    let store = ok(
        open_postgres_storage_backed(
            PostgresOptions {
                url: url.clone(),
                schema: Some(s.clone()),
                cache: None,
                pool_max: None,
            },
            &NoopBackup,
        )
        .await,
        "open",
    );
    let vecs = ok(ensure_vector_schema(&store).await, "ensure");
    assert_eq!(vecs.mode(), mode, "the store keeps the mode it had");
    let vecs = AnyVectorStore::Postgres(vecs);
    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((7, 7)))
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, "m@3", &[1.0, 0.0, 0.0]).await),
        [("mem-a", 1000), ("mem-b", 800), ("mem-c", 0)],
        "the same query finds the same neighbours"
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, "old@2", &[0.0, 1.0]).await),
        [("mem-a", 1000)]
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Turn, "m@3", &[1.0, 0.0, 0.0]).await),
        [("turn-1", 1000), ("turn-2", 600)],
        "a turn's vector is found by its turn"
    );
    assert_eq!(
        ok(vecs.layout().await, "layout"),
        [
            (Owner::Node, header("m@3", "m", 3)),
            (
                Owner::Node,
                SpaceHeader {
                    revision: Some("r1".to_owned()),
                    ..header("old@2", "old", 2)
                }
            ),
            (Owner::Turn, header("m@3", "m", 3)),
        ]
    );
    let held = ok(
        vecs.lookup(Owner::Node, "m@3", &["mem-b".to_owned()]).await,
        "lookup",
    );
    assert_eq!(
        held,
        [VectorRow {
            hash: Some("h-b".to_owned()),
            ..row(Owner::Node, "m@3", "mem-b", &[0.8, 0.6, 0.0])
        }],
        "a node keeps the vector written last and the hash it was made from"
    );
    let a = admin(&url).await;
    let left = a
        .query_one(
            &format!(
                "select (select count(*) from {s}.vectors), \
                 (select count(*) from {s}.vectors where turn_id in ('turn-1', 'turn-2') and node_id is null), \
                 (select count(*) from {s}.vector_spaces where distance = 'cosine'), \
                 (select count(*) from information_schema.columns where table_schema = '{s}' \
                 and table_name = 'vectors' and column_name in ('namespace', 'memory_id'))"
            ),
            &[],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert_eq!(
        (0..4).map(|i| left.get::<_, i64>(i)).collect::<Vec<_>>(),
        [6, 2, 2, 0],
        "rows without a node or a reader are dropped and the old keys are gone"
    );

    seed_nodes(&store.storage(), &["mem-d"]).await;
    ok(
        vecs.upsert(
            &header("m@3", "m", 3),
            vec![row(Owner::Node, "m@3", "mem-d", &[0.6, 0.0, 0.8])],
        )
        .await,
        "a migrated space takes new rows",
    );
    assert_eq!(
        ranked(&nearest(&vecs, Owner::Node, "m@3", &[1.0, 0.0, 0.0]).await),
        [
            ("mem-a", 1000),
            ("mem-b", 800),
            ("mem-d", 600),
            ("mem-c", 0)
        ]
    );
    finish(&url, &s, store).await;
}
