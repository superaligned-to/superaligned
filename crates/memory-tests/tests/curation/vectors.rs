//! The vector sidecar golden lane (part of `tests/curation/*`).
//!
//! `fixtures/curation/curation-cases.json`'s `vectors` section is recorded
//! from the running Node implementation. This lane replays:
//!
//! - `vectors`: the sidecar bytes an upsert appends (the frozen format), a
//!   reload's ranked search and `missing`, and the space-mismatch refusal with
//!   the bytes after the re-embed rewrite.

use memory_core::js_json::JsonValue;
use memory_service::embeddings::make_space;
use memory_service::vector_store::{VectorStore, sidecar_path};
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/curation/curation-cases.json");

fn fixture() -> JsonValue {
    JsonValue::from_json_str(FIXTURE).unwrap_or_else(|error| panic!("fixture is not JSON: {error}"))
}

fn field<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture has no {key}"))
}

fn array<'a>(value: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    field(value, key)
        .as_array()
        .unwrap_or_else(|| panic!("{key} is not an array"))
}

fn text<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    field(value, key)
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

#[tokio::test]
async fn the_recorded_sidecar_format_replays() {
    let fixture = fixture();
    let case = field(&fixture, "vectors");
    let dir = temp_dir("memory-curation-vectors-");
    let space = make_space(
        text(field(case, "space"), "model"),
        field(field(case, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        field(case, "space")
            .get("revision")
            .and_then(JsonValue::as_str),
    )
    .unwrap_or_else(|error| panic!("{error}"));

    let store = VectorStore::open(dir.path(), "team", &space);
    let rows: Vec<(String, String, Vec<f64>)> = array(case, "rows")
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
        .collect();
    store
        .upsert(&rows)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));
    let bytes = std::fs::read_to_string(sidecar_path(dir.path(), "team"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(case, "bytes"), "the sidecar bytes");

    // A fresh load ranks the same way.
    let reloaded = VectorStore::open(dir.path(), "team", &space);
    reloaded.load().await;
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
            (hit.score - expected_score).abs() < 1e-12,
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
    let base = VectorStore::open(dir.path(), "team", &base_space);
    let rows: Vec<(String, String, Vec<f64>)> = array(source, "rows")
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
        .collect();
    base.upsert(&rows)
        .await
        .unwrap_or_else(|error| panic!("{}", error.message));

    let other_space = make_space(
        text(field(case, "space"), "model"),
        field(field(case, "space"), "dimensions")
            .as_f64()
            .unwrap_or(0.0),
        field(case, "space")
            .get("revision")
            .and_then(JsonValue::as_str),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    let other = VectorStore::open(dir.path(), "team", &other_space);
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
    let bytes = std::fs::read_to_string(sidecar_path(dir.path(), "team"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(bytes, text(case, "bytesAfterUpsert"), "the rewrite bytes");
}
