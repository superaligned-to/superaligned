//! The service vector store: one script of upserts, lookups, searches,
//! forgets, a removed node and a space switch, with a pinned transcript;
//! vectors the caller computed itself; and the sidecar import.

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bfm_engine::core::compat::Env;
use bfm_engine::core::graph::types::Node;
use bfm_engine::service::config::parse_config;
use bfm_engine::service::embeddings::vector_store::{
    ScoredId, VectorStore, import_pg_sidecars, vector_store_for,
};
use bfm_engine::service::embeddings::{
    EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space,
};
use bfm_engine::service::http::TransportFuture;
use bfm_engine::service::service::{Fault, MemoryService, ServiceCode, ServiceDeps};
use bfm_engine::store::port::{StateStore as _, StorageLike as _};
use bfm_engine::store::postgres::{PostgresOptions, PostgresStorage, open_postgres_storage};
use bfm_engine::store::postgres_vectors::ensure_vector_schema;
use bfm_engine::store::testing::seed_nodes;
use bfm_engine::store::vectors::Owner;
use bfm_tests::temp_dir;
use tokio_postgres::NoTls;

const WANT: [&str; 15] = [
    "wrong width refused: true",
    "missing: [\"m2\", \"m7\"]",
    "vectors_for: [(\"m1\", [1.0, 0.0, 0.0])]",
    "nodes: m1=1.000000,m4=1.000000,m3=0.707107",
    "turns: turn-5=0.948683",
    "dims: err: refusing to search: the query vector has 2 dimensions and the space fixture-model@3 is 3",
    "zero limit: ",
    "forgot m2: m3=0.707107,m1=0.000000,m4=0.000000",
    "removed m3: m1=0.000000,m4=0.000000",
    "turns after: turn-5=0.316228",
    "reembed: true",
    "stale: err: refusing to search: stored vectors are fixture-model@3 and the configured space is fixture-model@3+r2. Re-embed the corpus, or point the config back at the previous model and dimensionality.",
    "stale turns: err: refusing to search: stored vectors are fixture-model@3 and the configured space is fixture-model@3+r2. Re-embed the corpus, or point the config back at the previous model and dimensionality.",
    "reembed after: false",
    "new space: m1=1.000000",
];

fn space(rev: Option<&str>) -> EmbeddingSpace {
    make_space("fixture-model", 3.0, rev).unwrap_or_else(|e| panic!("{e}"))
}

fn rows(items: &[(&str, &str, [f64; 3])]) -> Vec<(String, String, Vec<f64>)> {
    items
        .iter()
        .map(|(id, c, v)| ((*id).to_owned(), (*c).to_owned(), v.to_vec()))
        .collect()
}

fn hits(res: Result<Vec<ScoredId>, String>) -> String {
    match res {
        Ok(h) => h
            .iter()
            .map(|h| format!("{}={:.6}", h.id, h.score))
            .collect::<Vec<_>>()
            .join(","),
        Err(e) => format!("err: {e}"),
    }
}

async fn script(dir: &Path, storage: &PostgresStorage) -> Vec<String> {
    let base = space(None);
    let nodes = vector_store_for(dir, Owner::Node, &base);
    let turns = vector_store_for(dir, Owner::Turn, &base);
    let mut out = Vec::new();
    seed_nodes(storage, &["m1", "m2", "m3", "m4"]).await;
    nodes
        .upsert(&rows(&[
            ("m1", "alpha", [1.0, 0.0, 0.0]),
            ("m2", "beta", [0.0, 1.0, 0.0]),
            ("m3", "gamma", [0.5, 0.5, 0.0]),
            ("m4", "delta", [1.0, 0.0, 0.0]),
        ]))
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    turns
        .upsert(&rows(&[("turn-5", "epsilon", [0.75, 0.25, 0.0])]))
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    let wide = vec![("m1".to_owned(), "x".to_owned(), vec![1.0, 0.0])];
    out.push(format!(
        "wrong width refused: {}",
        nodes.upsert(&wide).await.is_err()
    ));

    let items = [
        ("m1".to_owned(), "alpha".to_owned()),
        ("m2".to_owned(), "beta, reworded".to_owned()),
        ("m7".to_owned(), "never".to_owned()),
    ];
    let mut missing: Vec<String> = nodes
        .missing(&items)
        .await
        .into_iter()
        .map(|m| m.0)
        .collect();
    missing.sort();
    out.push(format!("missing: {missing:?}"));
    let mut known: Vec<(String, Vec<f64>)> = nodes.vectors_for(&items).await.into_iter().collect();
    known.sort_by(|a, b| a.0.cmp(&b.0));
    out.push(format!("vectors_for: {known:?}"));

    out.push(format!(
        "nodes: {}",
        hits(nodes.search(&[1.0, 0.0, 0.0], 3).await)
    ));
    out.push(format!(
        "turns: {}",
        hits(turns.search(&[1.0, 0.0, 0.0], 10).await)
    ));
    out.push(format!(
        "dims: {}",
        hits(nodes.search(&[1.0, 0.0], 3).await)
    ));
    out.push(format!(
        "zero limit: {}",
        hits(nodes.search(&[1.0, 0.0, 0.0], 0).await)
    ));

    nodes.forget("m2").await;
    out.push(format!(
        "forgot m2: {}",
        hits(nodes.search(&[0.0, 1.0, 0.0], 10).await)
    ));

    let m3 = storage
        .get_memory_by_id("m3", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("m3 was seeded"));
    storage
        .remove_memory_file(Path::new(&m3.locator))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    out.push(format!(
        "removed m3: {}",
        hits(nodes.search(&[0.0, 1.0, 0.0], 10).await)
    ));
    out.push(format!(
        "turns after: {}",
        hits(turns.search(&[0.0, 1.0, 0.0], 10).await)
    ));

    let next = space(Some("r2"));
    let moved = VectorStore::open(dir, Owner::Node, &next);
    out.push(format!("reembed: {}", moved.needs_reembedding().await));
    out.push(format!(
        "stale: {}",
        hits(moved.search(&[1.0, 0.0, 0.0], 3).await)
    ));
    out.push(format!(
        "stale turns: {}",
        hits(
            VectorStore::open(dir, Owner::Turn, &next)
                .search(&[1.0, 0.0, 0.0], 3)
                .await
        )
    ));
    moved
        .upsert(&rows(&[("m1", "alpha", [0.0, 0.0, 1.0])]))
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    out.push(format!(
        "reembed after: {}",
        moved.needs_reembedding().await
    ));
    out.push(format!(
        "new space: {}",
        hits(moved.search(&[0.0, 0.0, 1.0], 3).await)
    ));
    out
}

#[tokio::test]
async fn the_vector_transcript_is_stable() {
    let dir = temp_dir("memory-vec-pg-");
    assert_eq!(script(dir.path(), &dir.storage()).await, WANT);
}

fn supplied(id: &str, model: &str, dims: u32) -> EmbeddingSpace {
    EmbeddingSpace {
        id: id.to_owned(),
        model: model.to_owned(),
        dimensions: dims,
        revision: None,
    }
}

fn code(res: Result<(), Fault>) -> Option<ServiceCode> {
    match res {
        Err(Fault::Service(err)) => Some(err.code),
        Ok(()) => None,
        Err(other) => panic!("{other}"),
    }
}

#[tokio::test]
async fn a_vector_the_caller_computed_is_stored_and_found_with_no_embedding_provider() {
    let dir = temp_dir("memory-vec-supplied-");
    let storage = dir.storage();
    let raw = serde_json::json!({
        "data_dir": dir.path(),
        "embedding_driver": "none",
        "vector_max_dimensions": 4,
    });
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let svc = MemoryService::open(ServiceDeps::new(cfg, Arc::new(storage.clone())))
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(svc.embeddings().is_none());

    seed_nodes(&storage, &["record"]).await;
    let entity = storage
        .add_node(Node {
            kind: "project".to_owned(),
            ..Node::default()
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .id;
    let access = bfm_engine::core::access::Access::full("test");
    let graph = bfm_engine::core::access::GraphName::default();
    let wp = || {
        access
            .permit::<bfm_engine::core::access::Write>(&graph)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    let rp = || {
        access
            .permit::<bfm_engine::core::access::Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    let space = supplied("app-space", "app-model", 3);
    svc.put_vector(wp(), "record", &space, &[1.0, 0.0, 0.0])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    svc.put_vector(wp(), &entity, &space, &[0.6, 0.8, 0.0])
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let found = svc
        .nearest(rp(), "app-space", &[1.0, 0.0, 0.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        hits(Ok(found)),
        format!("record=1.000000,{entity}=0.600000")
    );
    svc.put_vector(wp(), "record", &space, &[0.0, 1.0, 0.0])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let found = svc
        .nearest(rp(), "app-space", &[1.0, 0.0, 0.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        hits(Ok(found)),
        format!("{entity}=0.600000,record=0.000000"),
        "a second write replaces the node's vector in that space"
    );

    for bad in [
        vec![f64::NAN, 0.0, 0.0],
        vec![f64::INFINITY, 0.0, 0.0],
        vec![1e300, 0.0, 0.0],
        vec![0.0, 0.0, 0.0],
        vec![1.0, 0.0],
    ] {
        assert_eq!(
            code(svc.put_vector(wp(), "record", &space, &bad).await),
            Some(ServiceCode::BadRequest),
            "{bad:?}"
        );
    }
    let wide = supplied("wide-space", "app-model", 5);
    assert_eq!(
        code(svc.put_vector(wp(), "record", &wide, &[1.0; 5]).await),
        Some(ServiceCode::BadRequest),
        "a space over vector_max_dimensions"
    );
    assert_eq!(
        code(
            svc.put_vector(wp(), "absent", &space, &[1.0, 0.0, 0.0])
                .await
        ),
        Some(ServiceCode::NotFound)
    );
    for other in [
        supplied("app-space", "app-model", 2),
        supplied("app-space", "other-model", 3),
    ] {
        let v = vec![1.0; other.dimensions as usize];
        assert_eq!(
            code(svc.put_vector(wp(), "record", &other, &v).await),
            Some(ServiceCode::Conflict),
            "{other:?}"
        );
    }

    let unknown = svc.nearest(rp(), "wide-space", &[1.0; 5], 5).await;
    assert_eq!(
        unknown.err(),
        Some(Fault::not_found("no such vector space: wide-space"))
    );
    let short = svc.nearest(rp(), "app-space", &[1.0, 0.0], 5).await;
    assert_eq!(
        short.err(),
        Some(Fault::bad_request(
            "the query vector has 2 dimensions, not 3"
        ))
    );
    let found = svc
        .nearest(rp(), "app-space", &[1.0, 0.0, 0.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        hits(Ok(found)),
        format!("{entity}=0.600000,record=0.000000"),
        "a refused write changes nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_postgres_state_table_sidecar_moves_into_the_vector_tables() {
    let Some(url) = bfm_engine::core::compat::env_var("BFM_TEST_DATABASE_URL") else {
        eprintln!("note: PostgreSQL driver skipped (set BFM_TEST_DATABASE_URL)");
        return;
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let schema = format!("test_sidecar_{nanos:x}");
    let store = open_postgres_storage(PostgresOptions {
        url: url.clone(),
        schema: Some(schema.clone()),
        cache: None,
        pool_max: None,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let state = store.state();
    seed_nodes(&store.storage(), &["m1", "m2"]).await;
    let raw = |ids: [&str; 2]| {
        format!(
            concat!(
                r#"{{"version":2,"space":{{"id":"s1","model":"fixture-model","dimensions":3}}}}"#,
                "\n",
                r#"{{"hash":"h1","id":"{}","v":[1,0,0]}}"#,
                "\n",
                r#"{{"hash":"h2","id":"{}","v":[0,1,0]}}"#,
                "\n"
            ),
            ids[0], ids[1]
        )
    };
    let (nodes, turns, old) = (
        "default/vectors.jsonl",
        "sources~003adefault/vectors.jsonl",
        "team/vectors.jsonl",
    );
    for (key, ids) in [
        (nodes, ["m1", "m2"]),
        (turns, ["turn-1", "turn-2"]),
        (old, ["m1", "m2"]),
    ] {
        state
            .write(key, &raw(ids))
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
    let vecs = ensure_vector_schema(&store)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let n = import_pg_sidecars(&state, &vecs)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut counts = Vec::new();
    for owner in [Owner::Node, Owner::Turn] {
        counts.push(
            vecs.count(owner, "s1")
                .await
                .unwrap_or_else(|e| panic!("{e}")),
        );
    }
    let mut left = Vec::new();
    for key in [nodes, turns, old] {
        left.push(
            state
                .read(key)
                .await
                .unwrap_or_else(|e| panic!("{e}"))
                .is_some(),
        );
    }
    let again = import_pg_sidecars(&state, &vecs)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = store.close().await;
    if let Ok((client, conn)) = tokio_postgres::connect(&url, NoTls).await {
        tokio::spawn(conn);
        let _ = client
            .execute(&format!("drop schema if exists {schema} cascade"), &[])
            .await;
    }
    assert_eq!(
        (n, counts, left, again),
        (2, vec![2, 2], vec![false, false, true], 0)
    );
}

struct FixedSpaceEmbeddings {
    space: Option<EmbeddingSpace>,
}

impl Embeddings for FixedSpaceEmbeddings {
    fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
        self.space
            .clone()
            .ok_or_else(|| EmbeddingError::dimension_mismatch("unknown width"))
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        _opts: EmbedOpts,
    ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
        let vecs = texts.iter().map(|_| vec![1.0, 0.0, 0.0]).collect();
        Box::pin(async move { Ok(vecs) })
    }
}

#[tokio::test]
async fn put_vector_rejects_configured_embedding_space_id_but_allows_other_spaces() {
    let access = bfm_engine::core::access::Access::full("test");
    let graph = bfm_engine::core::access::GraphName::default();
    let wp = || {
        access
            .permit::<bfm_engine::core::access::Write>(&graph)
            .unwrap_or_else(|e| panic!("{e}"))
    };
    let rp = || {
        access
            .permit::<bfm_engine::core::access::Read>(&graph)
            .unwrap_or_else(|e| panic!("{e}"))
    };

    // (a) Configured embeddings with known space id.
    let dir = temp_dir("memory-vec-reject-known-");
    let storage = dir.storage();
    seed_nodes(&storage, &["record"]).await;
    let raw = serde_json::json!({
        "data_dir": dir.path(),
        "embedding_driver": "openai-compatible",
        "embedding_model": "cfg-model",
        "embedding_dimensions": 3,
        "vector_max_dimensions": 8,
    });
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
    deps.embeddings = Some(Arc::new(FixedSpaceEmbeddings {
        space: Some(make_space("cfg-model", 3.0, None).unwrap_or_else(|e| panic!("{e}"))),
    }));
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));

    let cfg_space = supplied("cfg-model@3", "cfg-model", 3);
    assert!(
        svc.put_vector(wp(), "record", &cfg_space, &[1.0, 0.0, 0.0])
            .await
            .is_err(),
        "put_vector must reject configured embedding space id"
    );

    let custom = supplied("client-space", "client-model", 3);
    svc.put_vector(wp(), "record", &custom, &[0.0, 1.0, 0.0])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let hits = svc
        .nearest(rp(), "client-space", &[0.0, 1.0, 0.0], 5)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "record");

    // (b) Configured non-none driver with unknown/unobserved width (dimensions unset, space() Err).
    let dir_u = temp_dir("memory-vec-reject-unobserved-");
    let storage_u = dir_u.storage();
    seed_nodes(&storage_u, &["record"]).await;
    let raw_u = serde_json::json!({
        "data_dir": dir_u.path(),
        "embedding_driver": "openai-compatible",
        "embedding_model": "cfg-model",
        "vector_max_dimensions": 8,
    });
    let cfg_u =
        parse_config(&raw_u, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let mut deps_u = ServiceDeps::new(cfg_u, Arc::new(storage_u));
    deps_u.embeddings = Some(Arc::new(FixedSpaceEmbeddings { space: None }));
    let svc_u = MemoryService::open(deps_u).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        svc_u
            .put_vector(wp(), "record", &cfg_space, &[1.0, 0.0, 0.0])
            .await
            .is_err(),
        "put_vector must reject configured model@width even before first embed"
    );
    svc_u
        .put_vector(wp(), "record", &custom, &[0.0, 1.0, 0.0])
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}
