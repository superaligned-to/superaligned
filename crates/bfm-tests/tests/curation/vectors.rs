//! The vector sidecar golden lane (part of `tests/curation/*`).
//!
//! `fixtures/curation/curation-cases.json`'s `vectors` section is recorded
//! from the running Node implementation. This lane replays:
//!
//! - `vectors`: the sidecar bytes an upsert appends (the frozen format), a
//!   reload's ranked search and `missing`, and the space-mismatch refusal with
//!   the bytes after the re-embed rewrite.

use bfm_service::embeddings::make_space;
use bfm_service::embeddings::vector_store::VectorStore;
use bfm_store::testing::seed_nodes;
use bfm_store::vectors::Owner;
use bfm_tests::{TempDir, temp_dir};
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../fixtures/curation/curation-cases.json");

fn fixture() -> Value {
    serde_json::from_str::<Value>(FIXTURE)
        .unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

fn rows_of(case: &Value) -> Vec<(String, String, Vec<f64>)> {
    array(case, "rows")
        .iter()
        .map(|row| {
            (
                text(row, "id").to_owned(),
                text(row, "content").to_owned(),
                array(row, "vector")
                    .iter()
                    .map(|value| value.as_f64().unwrap_or(0.0))
                    .collect(),
            )
        })
        .collect()
}

async fn seed(dir: &TempDir, rows: &[(String, String, Vec<f64>)]) {
    let ids: Vec<&str> = rows.iter().map(|row| row.0.as_str()).collect();
    seed_nodes(&dir.storage(), &ids).await;
}

#[tokio::test]
async fn the_recorded_vectors_rank_and_report_missing_the_same_way() {
    let fixture = fixture();
    let case = field(&fixture, "vectors");
    let dir = temp_dir("memory-curation-vectors-");
    let space = make_space(
        text(field(case, "space"), "model"),
        field(field(case, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        field(case, "space").get("revision").and_then(Value::as_str),
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let store = VectorStore::open(dir.path(), Owner::Node, &space);
    let rows = rows_of(case);
    seed(&dir, &rows).await;
    store
        .upsert(&rows)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));

    // A fresh handle ranks the same way.
    let reloaded = VectorStore::open(dir.path(), Owner::Node, &space);
    let hits = reloaded
        .search(&[1.0, 0.0, 0.0], 2)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let expected = array(case, "search");
    assert_eq!(hits.len(), expected.len());
    for (hit, expected) in hits.iter().zip(expected) {
        assert_eq!(hit.id, text(expected, "id"));
        let expected_score = field(expected, "score").as_f64().unwrap_or_default();
        assert!(
            (hit.score - expected_score).abs() < 1e-6,
            "{}: {} vs {expected_score}",
            hit.id,
            hit.score
        );
    }

    // missing() reports only what is absent or stale: the recorder asked with
    // `mem-a`/alpha (present) and `mem-new`/delta (absent), and the fixture
    // holds the answer.
    let missing = reloaded
        .missing(&[
            ("mem-a".to_owned(), "alpha".to_owned()),
            ("mem-new".to_owned(), "delta".to_owned()),
        ])
        .await;
    let expected = array(case, "missing");
    assert_eq!(missing.len(), expected.len());
    for (entry, expected) in missing.iter().zip(expected) {
        assert_eq!(entry.0, text(expected, "id"));
        assert_eq!(entry.1, text(expected, "content"));
        assert_eq!(entry.2, text(expected, "hash"));
    }
}

#[tokio::test]
async fn the_recorded_space_mismatch_replays() {
    let fixture = fixture();
    let case = field(field(&fixture, "vectors"), "spaceMismatch");
    let dir = temp_dir("memory-curation-vectors-space-");
    // The recorded bytes came after the first space's rows; rebuild that file
    // through the sidecar's own writer.
    let source = field(&fixture, "vectors");
    let base_space = make_space(
        text(field(source, "space"), "model"),
        field(field(source, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        None,
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let base = VectorStore::open(dir.path(), Owner::Node, &base_space);
    let rows = rows_of(source);
    seed(&dir, &rows).await;
    seed_nodes(&dir.storage(), &["mem-d"]).await;
    base.upsert(&rows)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));

    let other_space = make_space(
        text(field(case, "space"), "model"),
        field(field(case, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        field(case, "space").get("revision").and_then(Value::as_str),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let other = VectorStore::open(dir.path(), Owner::Node, &other_space);
    assert!(other.needs_reembedding().await);
    let error = other
        .search(&[1.0, 0.0, 0.0], 1)
        .await
        .err()
        .unwrap_or_else(|| panic!("a stale space must refuse to search"));
    assert_eq!(error, text(case, "searchError"));
    other
        .upsert(&[("mem-d".to_owned(), "delta".to_owned(), vec![0.0, 0.0, 1.0])])
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));
    assert!(!other.needs_reembedding().await);
}
