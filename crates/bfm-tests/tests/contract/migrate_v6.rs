//! Proves that a v6 store (untyped entities, aliases, superseded memories,
//! co-occurring entities, counters, vectors) backs up automatically, migrates
//! to v7, imports aliases, materializes the graph, and produces identical
//! recall output on a golden query set.

use std::path::Path;
use std::sync::Arc;

use bfm_engine::core::entity_alias::{build_alias_table, parse_alias_entries};
use bfm_engine::core::graph::store::GraphStore;
use bfm_engine::core::namespaces::NAMESPACE;
use bfm_engine::core::search::port::SearchHit;
use bfm_engine::core::source::MapSource;
use bfm_engine::core::types::{MemoryFile, MemoryFrontmatter};
use bfm_engine::core::vocab::Vocabulary;
use bfm_engine::memory::recall::{
    RecallDeps, RecallRequest, RecallResult, cap_of, recall, seed_width,
};
use bfm_engine::memory::service::{RecallOverrides, graph_options_of, recall_settings};
use bfm_engine::service::backup::{list_snapshots, open_postgres_for};
use bfm_engine::service::config::{Config, parse_config};
use bfm_engine::service::embeddings::Embeddings;
use bfm_engine::service::entity_alias::{read_alias_log, read_alias_table_for_namespaces};
use bfm_engine::service::profile::{compile, default_profile};
use bfm_engine::service::service::{
    ArmedSearch, Clock, GraphServices, ServiceDeps, arm_one, snapshot,
};
use bfm_engine::store::backup::{FsSink, SharedSink};
use bfm_engine::store::port::{StateStore as _, StorageLike as _};
use bfm_engine::store::postgres::{Graphs, PostgresOptions};
use bfm_engine::store::postgres_vectors::ensure_vector_schema;
use bfm_engine::store::registry::{AnyStateStore, bind_state_store};
use bfm_engine::store::schema::{
    CREATE_SCHEMA_VERSION_TABLE, DEFAULT_GRAPH, INSERT_SCHEMA_VERSION, VERSION_1_STATEMENTS,
    VERSION_2_STATEMENTS, VERSION_3_STATEMENTS, VERSION_4_STATEMENTS, VERSION_5_STATEMENTS,
    VERSION_6_STATEMENTS,
};
use bfm_engine::store::vectors::AnyVectorStore;
use bfm_tests::recall_bench::{HashEmbeddings, hash_vector};
use serde_json::{Map, Value, json};

const AT: &str = "2026-06-15T03:00:00.000Z";
const MODEL: &str = "text-embedding-3-small";
const DIMS: i32 = 1536;
const NOW_MS: f64 = 1_781_492_400_000.0;

fn cfg_for(url: &str, data_dir: &Path, backup_dir: &Path) -> Config {
    let mut cfg = parse_config(
        &Value::Object(Map::new()),
        &bfm_engine::core::compat::Env::new(),
        "/home/x",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    cfg.storage_driver = bfm_engine::service::config::StorageDriver::Postgres;
    cfg.database_url = Some(url.to_owned());
    cfg.data_dir = data_dir.to_string_lossy().into_owned();
    cfg.backup_dir = Some(backup_dir.to_string_lossy().into_owned());
    cfg
}

async fn connect_schema(
    url: &str,
    schema: &str,
) -> (tokio_postgres::Client, tokio::task::JoinHandle<()>) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let task = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!("set search_path to {schema}, public"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    (client, task)
}

async fn create_v6_fixture(
    url: &str,
    schema: &str,
) -> (Vec<MemoryFile>, String, Vec<(String, Vec<f32>)>) {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let handle = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!(
            "create schema {schema}; set search_path to {schema}, public"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    client
        .batch_execute(CREATE_SCHEMA_VERSION_TABLE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for stmt in VERSION_1_STATEMENTS {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let identity = "00000000-0000-4000-8000-000000000006";
    client
        .execute(INSERT_SCHEMA_VERSION, &[&identity])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for stmt in VERSION_2_STATEMENTS
        .iter()
        .chain(&VERSION_3_STATEMENTS)
        .chain(&VERSION_4_STATEMENTS)
        .chain(&VERSION_5_STATEMENTS)
        .chain(&VERSION_6_STATEMENTS)
    {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    // Seed v6 memories: untyped entities, superseded memory, co-occurring
    // entities, and counters.
    let raw_memories = vec![
        (
            "mem-1",
            json!({
                "id": "mem-1",
                "namespace": "default",
                "category": "fact",
                "source": "test",
                "entityRef": "acme corp",
                "threadId": "thread-1",
                "created": AT,
                "updated": AT,
                "status": "active",
                "confidence": 0.9,
                "accessCount": 4,
                "lastAccessed": AT,
                "recurrence": {
                    "count": 2,
                    "firstSeen": AT,
                    "lastSeen": AT
                },
                "supersededBy": "mem-2"
            }),
            "Acme Corp used PostgreSQL 15 in production.",
        ),
        (
            "mem-2",
            json!({
                "id": "mem-2",
                "namespace": "default",
                "category": "fact",
                "source": "test",
                "entityRef": "Acme",
                "threadId": "thread-1",
                "created": AT,
                "updated": AT,
                "status": "active",
                "confidence": 0.95,
                "accessCount": 7,
                "lastAccessed": AT,
                "recurrence": {
                    "count": 3,
                    "firstSeen": AT,
                    "lastSeen": AT
                }
            }),
            "Acme upgraded its primary database to PostgreSQL 17.",
        ),
        (
            "mem-3",
            json!({
                "id": "mem-3",
                "namespace": "default",
                "category": "decision",
                "source": "test",
                "entityRef": "Beta Service",
                "threadId": "thread-1",
                "created": AT,
                "updated": AT,
                "status": "active",
                "confidence": 0.85,
                "accessCount": 1,
                "lastAccessed": AT,
                "recurrence": {
                    "count": 1,
                    "firstSeen": AT,
                    "lastSeen": AT
                }
            }),
            "Beta Service connects to Acme over private mTLS.",
        ),
    ];

    let mut files = Vec::new();
    let mut vecs = Vec::new();
    for (id, fm, content) in &raw_memories {
        client
            .execute(
                "insert into memories(id, namespace, frontmatter, content) values ($1, 'default', $2::text::jsonb, $3)",
                &[id, &fm.to_string(), content],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let entries = fm.as_object().cloned().unwrap_or_default();
        files.push(MemoryFile {
            locator: format!("postgres:{identity}:{id}"),
            frontmatter: MemoryFrontmatter::from_entries(entries),
            content: (*content).to_owned(),
        });
        let v: Vec<f32> = hash_vector(content, DIMS as usize)
            .into_iter()
            .map(|x| x as f32)
            .collect();
        vecs.push(((*id).to_owned(), v));
    }

    // Seed v6 aliases in stream_entries.
    let alias_log = concat!(
        r#"{"from":"acme corp","to":"Acme","verdict":"same","at":"2026-06-15T03:00:00.000Z","reason":"alias"}"#,
        "\n"
    );
    client
        .execute(
            "insert into stream_entries(key, body) values ('default/aliases.jsonl', convert_to($1, 'UTF8'))",
            &[&alias_log],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    // Seed v6 vectors (matching ensure_vector_schema for both native and portable).
    let has_vector = client
        .batch_execute("create extension if not exists vector schema public")
        .await
        .is_ok();
    let (mode, col_ty, cast) = if has_vector {
        ("native", "public.vector", "$4::real[]::public.vector")
    } else {
        ("portable", "real[]", "$4::real[]")
    };
    client
        .batch_execute(&format!(
            "create table if not exists vector_schema_version (singleton boolean primary key default true check (singleton), version integer not null, mode text not null, revision bigint not null default 0); \
             create table if not exists vector_spaces (space_id text primary key, model text not null, dimensions integer not null, revision text); \
             create table if not exists vectors (namespace text not null, space_id text not null references vector_spaces, hash text not null, memory_id text not null, embedding {col_ty} not null, primary key (namespace, space_id, hash)); \
             insert into vector_schema_version(singleton, version, mode) values (true, 1, '{mode}')"
        ))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let space_id = bfm_engine::service::embeddings::make_space(MODEL, f64::from(DIMS), None)
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    client
        .execute(
            "insert into vector_spaces(space_id, model, dimensions, revision) values ($1, $2, $3, null)",
            &[&space_id, &MODEL, &DIMS],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let insert_vec = format!(
        "insert into vectors(namespace, space_id, hash, memory_id, embedding) values ('default', $1, $2, $3, {cast})"
    );
    for (id, v) in &vecs {
        let hash = format!("h-{id}");
        client
            .execute(&insert_vec, &[&space_id, &hash, id, v])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    drop(client);
    let _ = handle.await;
    (files, alias_log.to_owned(), vecs)
}

async fn recall_v6_baseline(
    url: &str,
    schema: &str,
    vocab: &Vocabulary,
    files: &[MemoryFile],
    alias_log: &str,
    vecs: &[(String, Vec<f32>)],
    queries: &[&str],
) -> Vec<RecallResult> {
    let aliases = build_alias_table(&parse_alias_entries(alias_log));
    let mut snap = MapSource::new();
    for f in files {
        snap.push(f.clone());
    }
    let settings = recall_settings(&RecallOverrides::default());
    let limit = cap_of(settings.limit as i64);
    let namespaces = vec![NAMESPACE.to_owned()];
    let (client, task) = connect_schema(url, schema).await;
    let mode: String = client
        .query_one(
            "select mode from vector_schema_version where singleton",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    let space_id = bfm_engine::service::embeddings::make_space(MODEL, f64::from(DIMS), None)
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    let sw = seed_width(limit, settings.budget_tokens as i64).max(0) as usize;

    let mut out = Vec::new();
    for prompt in queries {
        let qv: Vec<f32> = hash_vector(prompt, DIMS as usize)
            .into_iter()
            .map(|x| x as f32)
            .collect();
        let mut hits: Vec<SearchHit> = if mode == "native" {
            let rows = client
                .query(
                    "select memory_id, (1 - (embedding operator(public.<=>) $1::real[]::public.vector))::float8 from vectors where namespace = 'default' and space_id = $2 order by embedding operator(public.<=>) $1::real[]::public.vector, memory_id limit $3",
                    &[&qv, &space_id, &(sw as i64)],
                )
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            rows.iter()
                .map(|r| SearchHit {
                    id: r.get(0),
                    score: r.get(1),
                })
                .collect()
        } else {
            let mut h: Vec<SearchHit> = vecs
                .iter()
                .map(|(id, v)| {
                    let dot: f64 = v
                        .iter()
                        .zip(qv.iter())
                        .map(|(a, b)| f64::from(*a) * f64::from(*b))
                        .sum();
                    let na: f64 = v
                        .iter()
                        .map(|a| f64::from(*a) * f64::from(*a))
                        .sum::<f64>()
                        .sqrt();
                    let nb: f64 = qv
                        .iter()
                        .map(|b| f64::from(*b) * f64::from(*b))
                        .sum::<f64>()
                        .sqrt();
                    SearchHit {
                        id: id.clone(),
                        score: if na > 0.0 && nb > 0.0 {
                            dot / (na * nb)
                        } else {
                            0.0
                        },
                    }
                })
                .collect();
            h.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.id.cmp(&b.id)));
            h.truncate(sw);
            h
        };
        let _ = &mut hits;

        let rreq = RecallRequest {
            prompt: (*prompt).to_owned(),
            namespace: NAMESPACE.to_owned(),
            namespaces: Some(namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let mut vec_hits = std::collections::HashMap::new();
        vec_hits.insert((*prompt).to_owned(), Ok(hits));
        let mut search = ArmedSearch::new(&snap, vec_hits);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), vocab);
        let view = store.view(&namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms: NOW_MS,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, None)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab,
        };
        out.push(recall(deps, &rreq, None).unwrap_or_else(|e| panic!("{}", e.message)));
    }
    drop(client);
    let _ = task.await;
    out
}

async fn recall_v7_migrated(
    vocab: &Vocabulary,
    data_dir: &Path,
    storage: &bfm_engine::store::postgres::PostgresStorage,
    queries: &[&str],
) -> Vec<RecallResult> {
    let emb_impl = HashEmbeddings::new(MODEL, DIMS as u32).unwrap_or_else(|e| panic!("{e}"));
    let emb: &dyn Embeddings = &emb_impl;
    let namespaces = vec![NAMESPACE.to_owned()];
    let snap = snapshot(storage, &namespaces)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let aliases = read_alias_table_for_namespaces(data_dir, &namespaces)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let settings = recall_settings(&RecallOverrides::default());
    let limit = cap_of(settings.limit as i64);

    let mut out = Vec::new();
    for prompt in queries {
        let vectors = arm_one(
            data_dir,
            Some(emb),
            prompt,
            seed_width(limit, settings.budget_tokens as i64),
            None,
        )
        .await;
        let rreq = RecallRequest {
            prompt: (*prompt).to_owned(),
            namespace: NAMESPACE.to_owned(),
            namespaces: Some(namespaces.clone()),
            as_of_ms: None,
            limit,
            budget_chars: (settings.budget_tokens * 4.0) as i64,
            budget_tokens: settings.budget_tokens as i64,
            trace: true,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
        };
        let mut search = ArmedSearch::new(&snap, vectors);
        let mut store = GraphStore::new(&snap, Some(aliases.clone()), vocab);
        let view = store.view(&namespaces);
        let deps = RecallDeps {
            source: &snap,
            search: &mut search,
            mmr_lambda: settings.mmr_lambda,
            now_ms: NOW_MS,
            graph: Some(&view),
            graph_options: Some(graph_options_of(&settings, None)),
            profile: None,
            aliases: Some(&aliases),
            entities: None,
            vocab,
        };
        out.push(recall(deps, &rreq, None).unwrap_or_else(|e| panic!("{}", e.message)));
    }
    out
}

#[tokio::test]
async fn v6_fixture_backs_up_migrates_and_matches_golden_recall() {
    let Some(url) = bfm_engine::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("note: PostgreSQL lane skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let schema = format!(
        "test_v6_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let tmp = bfm_tests::temp_dir("migrate-v6");
    let data_dir = tmp.path().join("data");
    let backup_dir = tmp.path().join("backups");
    std::fs::create_dir_all(&data_dir).unwrap_or_else(|e| panic!("{e}"));

    let (files, alias_log, vecs) = create_v6_fixture(&url, &schema).await;
    let vocab = compile(default_profile()).unwrap_or_else(|e| panic!("{e}"));

    // 1. Failing backup refuses the migration and leaves v6 intact.
    let bad_backup = tmp.path().join("not-a-dir");
    std::fs::write(&bad_backup, "blocker").unwrap_or_else(|e| panic!("{e}"));
    let bad_cfg = cfg_for(&url, &data_dir, &bad_backup);
    let err = open_postgres_for(
        &bad_cfg,
        PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: None,
            pool_max: None,
        },
    )
    .await
    .err()
    .unwrap_or_else(|| panic!("failed backup must refuse migration"))
    .to_string();
    assert!(err.contains("The backup failed:"), "{err}");
    assert!(err.contains("Nothing was changed"), "{err}");

    let (client, task) = connect_schema(&url, &schema).await;
    let ver: i32 = client
        .query_one("select version from schema_version", &[])
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    assert_eq!(ver, 6);
    drop(client);
    let _ = task.await;

    // 2. Baseline recall before migration.
    let cfg = cfg_for(&url, &data_dir, &backup_dir);
    let queries = ["Acme PostgreSQL", "Beta Service mTLS", "Acme"];
    let before =
        recall_v6_baseline(&url, &schema, &vocab, &files, &alias_log, &vecs, &queries).await;

    // 3. Automatic backup + SQL migration + alias import.
    let store = open_postgres_for(
        &cfg,
        PostgresOptions {
            url: url.clone(),
            schema: Some(schema.clone()),
            cache: None,
            pool_max: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));

    let sink: SharedSink = Arc::new(FsSink::new(backup_dir.clone()));
    let snaps = list_snapshots(&sink)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(snaps.len(), 1, "automatic backup snapshot must exist");

    let vectors = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _binding = bind_state_store(
        &data_dir,
        AnyStateStore::Postgres(store.state()),
        Some(AnyVectorStore::Postgres(vectors.clone())),
    );

    // Old alias log was renamed aside, never deleted.
    assert_eq!(
        store
            .state()
            .read("default/aliases.jsonl")
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        None
    );
    assert_eq!(
        store
            .state()
            .read("default/aliases.jsonl.imported")
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .as_deref(),
        Some(alias_log.as_str())
    );
    let imported = read_alias_log(&data_dir, NAMESPACE)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(imported.len(), 1);
    assert_eq!(imported[0].from, "acme corp");

    // 4. Materialize via GraphServices::get (same path as server boot).
    let storage = Arc::new(store.storage());
    let graphs = Arc::new(Graphs::new(store.clone()));
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::clone(&storage));
    deps.clock = Clock::system();
    let services = GraphServices::new(graphs, deps);
    let _svc = services
        .get(DEFAULT_GRAPH)
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    // Idempotent second materialize.
    assert!(
        !storage
            .materialize(&vocab)
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    );

    // Verify derived rows and completion mark in schema_version.
    let (client, task) = connect_schema(&url, &schema).await;
    let entity_nodes: i64 = client
        .query_one(
            "select count(*) from nodes where content is null and type <> 'alias' and revision_to is null",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .get(0);
    assert!(
        entity_nodes >= 2,
        "expected entity nodes, got {entity_nodes}"
    );
    for kind in ["about", "supersedes", "co_occurs"] {
        let n: i64 = client
            .query_one(
                "select count(*) from edges where type = $1 and revision_to is null",
                &[&kind],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"))
            .get(0);
        assert!(n >= 1, "expected at least 1 {kind} edge, got {n}");
    }
    let mark: (Option<i64>, Option<String>) = {
        let row = client
            .query_one(
                "select derived_revision, derived_ontology from schema_version where singleton",
                &[],
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        (row.get(0), row.get(1))
    };
    assert!(mark.0.is_some(), "derived_revision must be recorded");
    assert!(mark.1.is_some(), "derived_ontology must be recorded");
    drop(client);
    let _ = task.await;

    // Verify migrated memories match v6 memories (including counters and supersededBy).
    let mut got_files = storage
        .read_all_memories(None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    got_files.sort_by(|a, b| a.frontmatter.id().cmp(&b.frontmatter.id()));
    assert_eq!(got_files.len(), files.len());
    for (want, got) in files.iter().zip(got_files.iter()) {
        assert_eq!(got.locator, want.locator);
        assert_eq!(got.content, want.content);
        assert_eq!(
            got.frontmatter,
            want.frontmatter,
            "frontmatter differs for {:?}",
            want.frontmatter.id()
        );
    }

    // 5. Recall after migration equals baseline before migration.
    let after = recall_v7_migrated(&vocab, &data_dir, &storage, &queries).await;
    assert_eq!(after.len(), before.len());
    for (i, (b, a)) in before.iter().zip(after.iter()).enumerate() {
        assert_eq!(a.context, b.context, "query {i} context differs");
        assert_eq!(
            a.included_memories, b.included_memories,
            "query {i} included_memories differ"
        );
        assert_eq!(a.truncated, b.truncated, "query {i} truncated differs");
        assert_eq!(a.omitted, b.omitted, "query {i} omitted differs");
        assert_eq!(a.degraded, b.degraded, "query {i} degraded differs");
    }

    drop(_svc);
    drop(services);
    drop(_binding);
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let handle = tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!("drop schema {schema} cascade"))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    drop(client);
    let _ = handle.await;
}
