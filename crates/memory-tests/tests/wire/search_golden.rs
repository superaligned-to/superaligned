//! The ranking golden lane (END-1099 U3; KTD-9).
//!
//! `fixtures/search/ranking-vectors.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-search-vectors.mjs`. Every
//! recorded score is asserted at full f64 equality, because a ranking change
//! that keeps the order but moves the numbers is still a change to what a
//! caller's `bind` verdict and `trace` report; tokenization asserts the exact
//! token list (case folding, length filtering, non-ASCII runs), and the collapse
//! cases assert membership and the absorbed duplicate ids.

use memory_core::js_json::JsonValue;
use memory_core::search::bm25::{Bm25Index, tokenize};
use memory_core::search::collapse::{
    CollapseOptions, CollapsibleRow, collapse_near_duplicates, token_similarity,
};

const FIXTURE: &str = include_str!("../../../../fixtures/search/ranking-vectors.json");

fn fixture() -> JsonValue {
    match JsonValue::from_json_str(FIXTURE) {
        Ok(value) => value,
        Err(error) => panic!("fixture is not JSON: {error}"),
    }
}

fn array<'a>(value: &'a JsonValue, path: &str) -> &'a [JsonValue] {
    match value.as_array() {
        Some(items) => items,
        None => panic!("{path} is not an array"),
    }
}

fn field<'a>(value: &'a JsonValue, key: &str, path: &str) -> &'a JsonValue {
    match value.get(key) {
        Some(field) => field,
        None => panic!("{path}.{key} is missing"),
    }
}

fn text(value: &JsonValue, path: &str) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => panic!("{path} is not a string"),
    }
}

fn number(value: &JsonValue, path: &str) -> f64 {
    match value.as_f64() {
        Some(number) => number,
        None => panic!("{path} is not a number"),
    }
}

/// Equality within one unit in the last place, by bit distance.
///
/// The one place the two engines' arithmetic differs: Node's `Math.log` is
/// V8's fdlibm port, Rust's `f64::ln` is the platform libm, and for some
/// arguments the two disagree in the last mantissa bit (recorded in the
/// fixture's `notes.scoreComparison`). A ranking change that keeps an order but
/// moves a score by more than that bit is still a change to what `trace` and
/// `bind` report, so the tolerance is this narrow on purpose. Order is
/// asserted exactly and separately, so a flip caused by the bit would be a
/// failure, not a tolerance.
fn within_one_ulp(actual: f64, expected: f64) -> bool {
    if actual == expected {
        return true;
    }
    if !actual.is_finite() || !expected.is_finite() || (actual < 0.0) != (expected < 0.0) {
        return false;
    }
    actual.to_bits().abs_diff(expected.to_bits()) <= 1
}

fn corpus_of(node: &JsonValue, path: &str) -> Vec<(String, String)> {
    array(field(node, "corpus", path), path)
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let at = format!("{path}.corpus[{index}]");
            (
                text(field(entry, "id", &at), &format!("{at}.id")),
                text(field(entry, "content", &at), &format!("{at}.content")),
            )
        })
        .collect()
}

#[test]
fn every_recorded_tokenization_matches() {
    let fixture = fixture();
    let cases = array(field(&fixture, "tokenize", "fixture"), "tokenize");
    assert!(!cases.is_empty(), "no tokenization cases recorded");
    for (index, case) in cases.iter().enumerate() {
        let at = format!("tokenize[{index}]");
        let input = text(field(case, "text", &at), &format!("{at}.text"));
        let expected: Vec<String> = array(field(case, "tokens", &at), &format!("{at}.tokens"))
            .iter()
            .enumerate()
            .map(|(token_index, token)| text(token, &format!("{at}.tokens[{token_index}]")))
            .collect();
        assert_eq!(tokenize(&input), expected, "tokenize({input:?})");
    }
}

#[test]
fn every_recorded_bm25_ranking_matches_at_full_precision() {
    let fixture = fixture();
    let bm25 = field(&fixture, "bm25", "fixture");
    let corpus = corpus_of(bm25, "bm25");
    assert!(!corpus.is_empty(), "no corpus recorded");

    let mut index = Bm25Index::new();
    index.replace(&corpus);
    assert_eq!(
        index.size() as f64,
        number(field(bm25, "size", "bm25"), "bm25.size"),
        "index size"
    );

    let cases = array(field(bm25, "cases", "bm25"), "bm25.cases");
    for (index_in_cases, case) in cases.iter().enumerate() {
        let at = format!("bm25.cases[{index_in_cases}]");
        let query = text(field(case, "query", &at), &format!("{at}.query"));
        let limit = number(field(case, "limit", &at), &format!("{at}.limit")) as i64;
        let expected = array(field(case, "hits", &at), &format!("{at}.hits"));
        let actual = index.search(&query, limit);
        assert_eq!(
            actual.len(),
            expected.len(),
            "{at}: hit count for {query:?}"
        );
        for (rank, (id, score)) in actual.iter().enumerate() {
            let expected_hit = &expected[rank];
            let expected_id = text(
                field(expected_hit, "id", &at),
                &format!("{at}.hits[{rank}].id"),
            );
            let expected_score = number(
                field(expected_hit, "score", &at),
                &format!("{at}.hits[{rank}].score"),
            );
            assert_eq!(*id, expected_id, "{at}: rank {rank} id");
            assert!(
                within_one_ulp(*score, expected_score),
                "{at}: rank {rank} score for {query:?} ({score} vs {expected_score} exceeds one ULP)"
            );
        }
    }

    let zero_limit = array(field(bm25, "zeroLimit", "bm25"), "bm25.zeroLimit");
    assert!(zero_limit.is_empty());
    assert!(index.search("staging", 0).is_empty());

    let empty = array(field(bm25, "emptyIndex", "bm25"), "bm25.emptyIndex");
    assert!(empty.is_empty());
    let mut empty_index = Bm25Index::new();
    empty_index.replace::<&str, &str>(&[]);
    assert!(empty_index.search("staging", 5).is_empty());
}

#[test]
fn every_recorded_collapse_case_matches() {
    let fixture = fixture();
    let collapse = field(&fixture, "collapse", "fixture");
    let cases = array(field(collapse, "cases", "collapse"), "collapse.cases");
    assert!(!cases.is_empty(), "no collapse cases recorded");
    for (index, case) in cases.iter().enumerate() {
        let at = format!("collapse.cases[{index}]");
        let name = text(field(case, "name", &at), &format!("{at}.name"));
        let options_node = field(case, "options", &at);
        let options = CollapseOptions {
            cosine: number(
                field(options_node, "cosine", &at),
                &format!("{at}.options.cosine"),
            ),
            lexical: number(
                field(options_node, "lexical", &at),
                &format!("{at}.options.lexical"),
            ),
        };
        let rows: Vec<CollapsibleRow> = array(field(case, "rows", &at), &format!("{at}.rows"))
            .iter()
            .enumerate()
            .map(|(row_index, row)| {
                let row_at = format!("{at}.rows[{row_index}]");
                let id = text(field(row, "id", &row_at), &format!("{row_at}.id"));
                let content = text(field(row, "content", &row_at), &format!("{row_at}.content"));
                match row.get("vector") {
                    Some(vector) => CollapsibleRow::with_vector(
                        id,
                        content,
                        array(vector, &format!("{row_at}.vector"))
                            .iter()
                            .enumerate()
                            .map(|(v, item)| number(item, &format!("{row_at}.vector[{v}]")))
                            .collect(),
                    ),
                    None => CollapsibleRow::lexical(id, content),
                }
            })
            .collect();

        let result = collapse_near_duplicates(&rows, options);
        let expected_kept: Vec<String> = array(field(case, "kept", &at), &format!("{at}.kept"))
            .iter()
            .enumerate()
            .map(|(kept_index, id)| text(id, &format!("{at}.kept[{kept_index}]")))
            .collect();
        assert_eq!(
            result
                .kept
                .iter()
                .map(|row| row.id.clone())
                .collect::<Vec<_>>(),
            expected_kept,
            "{name}: kept rows"
        );
        let duplicates = field(case, "duplicates", &at);
        let recorded: Vec<(String, Vec<String>)> = match duplicates.as_object() {
            Some(entries) => entries
                .iter()
                .map(|(key, value)| {
                    (
                        key.clone(),
                        array(value, &format!("{at}.duplicates.{key}"))
                            .iter()
                            .enumerate()
                            .map(|(duplicate_index, id)| {
                                text(id, &format!("{at}.duplicates.{key}[{duplicate_index}]"))
                            })
                            .collect(),
                    )
                })
                .collect(),
            None => panic!("{at}.duplicates is not an object"),
        };
        assert_eq!(
            result.duplicates.into_iter().collect::<Vec<_>>(),
            recorded,
            "{name}: absorbed duplicates"
        );
    }

    for (index, pair) in array(
        field(collapse, "similarities", "collapse"),
        "collapse.similarities",
    )
    .iter()
    .enumerate()
    {
        let at = format!("collapse.similarities[{index}]");
        let a = text(field(pair, "a", &at), &format!("{at}.a"));
        let b = text(field(pair, "b", &at), &format!("{at}.b"));
        let expected = number(field(pair, "similarity", &at), &format!("{at}.similarity"));
        assert_eq!(
            token_similarity(&a, &b).to_bits(),
            expected.to_bits(),
            "{at}: tokenSimilarity({a:?}, {b:?})"
        );
    }
}
