//! The storage contract scenarios a backend lane runs.

use bfm_engine::core::types::{MemoryFrontmatter, MemoryWrite};
use bfm_engine::store::postgres::PostgresStorage;
use bfm_engine::store::testing::seed_nodes;
use bfm_engine::store::vectors::{AnyVectorStore, ScoredRow, SpaceHeader, VectorError, VectorRow};

pub fn ok<T, E: std::fmt::Display>(res: Result<T, E>, what: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{what}: {err}"),
    }
}

#[must_use]
pub fn memory(id: &str, ns: &str) -> MemoryFrontmatter {
    MemoryFrontmatter::new(
        id,
        "fact",
        "2026-03-01T00:00:00.000Z",
        "2026-03-01T00:00:00.000Z",
        "test",
        ns,
    )
}

#[must_use]
pub fn write_in(id: &str, ns: &str) -> MemoryWrite {
    MemoryWrite {
        frontmatter: memory(id, ns),
        content: "the staging cluster runs on port 3000".to_owned(),
    }
}

fn space(id: &str, dims: u32) -> SpaceHeader {
    SpaceHeader {
        id: id.to_owned(),
        model: "m".to_owned(),
        dimensions: dims,
        revision: None,
    }
}

fn vrow(space: &str, hash: &str, id: &str, v: &[f32]) -> VectorRow {
    VectorRow {
        space_id: space.to_owned(),
        hash: Some(hash.to_owned()),
        memory_id: id.to_owned(),
        v: v.to_vec(),
    }
}

fn ids(hits: &[ScoredRow]) -> Vec<&str> {
    hits.iter().map(|h| h.memory_id.as_str()).collect()
}

pub async fn vectors_upsert_search_and_forget(storage: &PostgresStorage, vecs: &AnyVectorStore) {
    seed_nodes(storage, &["w", "x", "y"]).await;
    let a = space("m@2", 2);
    let rev0 = ok(vecs.revision().await, "revision");
    ok(
        vecs.upsert(
            &a,
            vec![
                vrow("m@2", "h1", "x", &[1.0, 0.0]),
                vrow("m@2", "h2", "y", &[0.0, 1.0]),
                vrow("m@2", "h3", "w", &[1.0, 0.0]),
            ],
        )
        .await,
        "upsert",
    );
    assert_ne!(ok(vecs.revision().await, "revision"), rev0);

    let hits = ok(vecs.search("m@2", &[1.0, 0.0], 2).await, "search");
    assert_eq!(ids(&hits), ["w", "x"], "ties break on id");
    assert!((hits[0].score - 1.0).abs() < 1e-6, "{}", hits[0].score);
    let nodes = ok(vecs.search("m@2", &[1.0, 0.0], 10).await, "search");
    assert_eq!(ids(&nodes), ["w", "x", "y"]);
    assert!(nodes[2].score.abs() < 1e-6, "{}", nodes[2].score);

    let bad = vecs.upsert(&a, vec![vrow("m@2", "h9", "x", &[1.0])]).await;
    assert!(
        matches!(bad, Err(VectorError::Invalid(_))),
        "a row of the wrong width must be refused: {bad:?}"
    );

    ok(
        vecs.upsert(
            &space("n@3", 3),
            vec![vrow("n@3", "h1", "x", &[1.0, 0.0, 0.0])],
        )
        .await,
        "upsert",
    );
    let status = ok(vecs.space_status("m@2").await, "status");
    assert!(status.configured_present);
    assert_eq!(status.other_spaces, [space("n@3", 3)]);
    assert_eq!(
        ok(vecs.layout().await, "layout"),
        [space("m@2", 2), space("n@3", 3)]
    );

    let looked = ok(
        vecs.lookup("m@2", &["y".to_owned(), "nope".to_owned()])
            .await,
        "lookup",
    );
    assert_eq!(looked, [vrow("m@2", "h2", "y", &[0.0, 1.0])]);

    ok(
        vecs.upsert(&a, vec![vrow("m@2", "h5", "y", &[0.5, 0.5])])
            .await,
        "re-upsert",
    );
    let looked = ok(vecs.lookup("m@2", &["y".to_owned()]).await, "lookup");
    assert_eq!(
        looked,
        [vrow("m@2", "h5", "y", &[0.5, 0.5])],
        "a node holds one vector in a space"
    );

    let before = ok(vecs.revision().await, "revision");
    ok(vecs.forget("nobody").await, "forget");
    assert_eq!(ok(vecs.revision().await, "revision"), before);
    ok(vecs.forget("x").await, "forget");
    assert_ne!(ok(vecs.revision().await, "revision"), before);
    assert_eq!(ok(vecs.count("m@2").await, "count"), 2);
    assert_eq!(ok(vecs.count("n@3").await, "count"), 0);
    let hits = ok(vecs.search("m@2", &[1.0, 0.0], 10).await, "search");
    assert_eq!(ids(&hits), ["w", "y"], "the cache must drop forgotten rows");

    let page = ok(vecs.iter("m@2", None, 1).await, "iter");
    assert_eq!(page.len(), 1);
    let rest = ok(vecs.iter("m@2", Some(&page[0].memory_id), 10).await, "iter");
    assert_eq!(rest.len(), 1);
    assert!(rest[0].memory_id > page[0].memory_id);
}
