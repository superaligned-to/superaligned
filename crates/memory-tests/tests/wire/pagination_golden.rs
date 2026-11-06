//! The pagination golden lane (END-1099 U3; KTD-9).
//!
//! `fixtures/wire/pagination-vectors.json` is recorded from the running Node
//! keyset paginator by `apps/server/scripts/generate-pagination-vectors.mjs`.
//! Every recorded limit is replayed (accepted value or refusal message), every
//! recorded cursor byte is re-derived (a page's `nextCursor` is a contract: a
//! client may hold it across a deploy), the continuation and scope-binding
//! behaviours are asserted, and the recorded collation vectors prove that the
//! port's code-point comparison orders every key shape the routes build exactly
//! as ICU's `localeCompare` does — while the two shapes where the two disagree
//! stay recorded as divergences rather than silently re-baselined.

use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_core::pagination::{PageRequest, paginate, scope_fingerprint};

const FIXTURE: &str = include_str!("../../../../fixtures/wire/pagination-vectors.json");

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

fn text_of(value: &JsonValue, path: &str) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => panic!("{path} is not a string"),
    }
}

fn rows_of(value: &JsonValue, path: &str) -> Vec<String> {
    array(value, path)
        .iter()
        .enumerate()
        .map(|(index, row)| text_of(row, &format!("{path}[{index}]")))
        .collect()
}

#[test]
fn every_recorded_limit_is_accepted_or_refused_identically() {
    let fixture = fixture();
    let limits = array(field(&fixture, "limits", "fixture"), "limits");
    assert!(!limits.is_empty(), "no limits recorded");
    let rows: Vec<String> = ["d", "c", "b", "a"]
        .iter()
        .map(|row| (*row).to_owned())
        .collect();
    let mut accepted = 0usize;
    let mut refused = 0usize;
    for (index, case) in limits.iter().enumerate() {
        let at = format!("limits[{index}]");
        let limit = field(case, "limit", &at).clone();
        let request = PageRequest {
            limit: Some(limit),
            cursor: None,
        };
        let outcome = paginate(&rows, &request, "a", String::clone, true, 100);
        match field(case, "refused", &at) {
            JsonValue::Null => {
                let page = match outcome {
                    Ok(page) => page,
                    Err(error) => panic!("{at}: expected acceptance, got {error}"),
                };
                let expected = field(case, "accepted", &at);
                assert_eq!(
                    page.limit as f64,
                    expected
                        .get("limit")
                        .and_then(JsonValue::as_f64)
                        .unwrap_or_default(),
                    "{at}: coerced limit"
                );
                assert_eq!(
                    page.items,
                    rows_of(expected.get("items").unwrap_or(&JsonValue::Null), &at)
                );
                accepted += 1;
            }
            other => {
                assert!(
                    !matches!(other, JsonValue::Null),
                    "{at}: refused is neither null nor a message"
                );
                let expected = text_of(other, &format!("{at}.refused"));
                let actual = outcome
                    .err()
                    .map(|error| format!("RangeError: {}", error.message))
                    .unwrap_or_else(|| panic!("{at}: expected a refusal"));
                assert_eq!(actual, expected, "{at}: refusal");
                refused += 1;
            }
        }
    }
    assert!(
        accepted > 0 && refused > 0,
        "the recording covers both sides"
    );
}

#[test]
fn every_recorded_cursor_behaviour_replays() {
    let fixture = fixture();
    let cursors = field(&fixture, "cursors", "fixture");
    let rows: Vec<String> = ["d", "c", "b", "a"]
        .iter()
        .map(|row| (*row).to_owned())
        .collect();

    // The recorded cursor is byte-identical to the one the port derives.
    let first = match paginate(
        &rows,
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: None,
        },
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(
        first.next_cursor.as_deref(),
        Some(
            text_of(
                field(cursors, "nextCursor", "cursors"),
                "cursors.nextCursor"
            )
            .as_str()
        )
    );
    assert_eq!(
        rows_of(
            field(cursors, "page", "cursors")
                .get("items")
                .unwrap_or(&JsonValue::Null),
            "cursors.page.items"
        ),
        first.items
    );

    // Every refusal message, including the two that differ by stage.
    for (key_name, case_path) in [
        ("wrongScope", "cursors.wrongScope"),
        ("tamperedScope", "cursors.tamperedScope"),
        ("malformed", "cursors.malformed"),
        ("tooLong", "cursors.tooLong"),
    ] {
        let expected = text_of(field(cursors, key_name, "cursors"), case_path);
        let cursor = match key_name {
            "wrongScope" => text_of(
                field(cursors, "nextCursor", "cursors"),
                "cursors.nextCursor",
            ),
            "tamperedScope" => {
                // The recorder re-signed the payload with a foreign fingerprint;
                // the same refusal is reachable with any cursor whose scope
                // differs from the request's.
                text_of(
                    field(cursors, "nextCursorExoticScope", "cursors"),
                    "cursors.nextCursorExoticScope",
                )
            }
            "malformed" => "not-base64!!".to_owned(),
            _ => "x".repeat(4097),
        };
        let scope = if key_name == "wrongScope" {
            "query:b"
        } else {
            "query:a"
        };
        let outcome = paginate(
            &rows,
            &PageRequest {
                limit: Some(JsonValue::Number(2.0)),
                cursor: Some(JsonValue::String(cursor)),
            },
            scope,
            String::clone,
            true,
            100,
        );
        match (key_name, outcome) {
            ("tamperedScope", Err(error)) => {
                assert_eq!(
                    error.message, expected,
                    "a cursor from another scope refuses"
                )
            }
            (_, Err(error)) => assert_eq!(error.message, expected, "{key_name}"),
            (_, Ok(_)) => panic!("{key_name}: expected a refusal"),
        }
    }

    // An empty cursor is no cursor.
    let empty = match paginate(
        &rows,
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: Some(JsonValue::String(String::new())),
        },
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(
        empty.items,
        rows_of(
            field(cursors, "emptyCursorIsNoCursor", "cursors"),
            "cursors.emptyCursorIsNoCursor"
        )
    );

    // The continuation: the recording pages a list that grew by one item at the
    // front, and no earlier row reappears.
    let mut grown = rows.clone();
    grown.insert(0, "e".to_owned());
    let second = match paginate(
        &grown,
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: first.next_cursor.clone().map(JsonValue::String),
        },
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(
        second.items,
        rows_of(
            field(cursors, "continuation", "cursors")
                .get("items")
                .unwrap_or(&JsonValue::Null),
            "cursors.continuation.items"
        )
    );
    assert_eq!(second.next_cursor, None);
    assert_eq!(
        second.total as f64,
        field(cursors, "continuation", "cursors")
            .get("total")
            .and_then(JsonValue::as_f64)
            .unwrap_or_default()
    );

    // The fingerprint the cursor carries is the recorded one.
    let decoded = memory_core::base64_url_decode(first.next_cursor.as_deref().unwrap_or_default())
        .unwrap_or_default();
    assert_eq!(
        decoded,
        format!(
            "{{\"key\":\"c\",\"scope\":\"{}\"}}",
            scope_fingerprint("query:a")
        )
    );
    assert_eq!(
        scope_fingerprint("query:a"),
        compute_hash("query:a").chars().take(24).collect::<String>()
    );
}

#[test]
fn the_recorded_collation_proves_code_point_order_on_the_keys_routes_build() {
    let fixture = fixture();
    let collation = field(&fixture, "collation", "fixture");
    let keys = rows_of(field(collation, "keys", "collation"), "collation.keys");

    let mut ascending = keys.clone();
    ascending.sort();
    assert_eq!(
        ascending,
        rows_of(
            field(collation, "ascending", "collation"),
            "collation.ascending"
        ),
        "every key shape a route builds orders as ICU does"
    );
    let mut descending = keys.clone();
    descending.sort_by(|a, b| b.cmp(a));
    assert_eq!(
        descending,
        rows_of(
            field(collation, "descending", "collation"),
            "collation.descending"
        )
    );

    // The two recorded divergences, kept visible: mixed case and punctuation
    // order differently under ICU, and no route builds such a key. The port
    // follows code points, so these are the recorded ICU orders' inverses on
    // exactly the pairs where the two collations disagree.
    let mixed_case = rows_of(
        field(collation, "mixedCase", "collation"),
        "collation.mixedCase",
    );
    let mut port_order = mixed_case.clone();
    port_order.sort();
    assert_eq!(
        port_order,
        ["A", "B", "a", "b"],
        "code-point order is the port's"
    );
    assert_ne!(port_order, mixed_case, "and ICU's recorded order differs");

    let punctuation = rows_of(
        field(collation, "punctuation", "collation"),
        "collation.punctuation",
    );
    let mut port_order = punctuation.clone();
    port_order.sort();
    assert_eq!(port_order, ["a-b", "a.b", "a_b", "ab"]);
    assert_ne!(port_order, punctuation, "ICU puts the underscore first");
}

#[test]
fn the_recorded_acceptance_case_replays() {
    let fixture = fixture();
    let acceptance = field(&fixture, "acceptance", "fixture");
    let rows = rows_of(field(acceptance, "rows", "acceptance"), "acceptance.rows");
    let first = match paginate(
        &rows,
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: None,
        },
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(
        first.items,
        rows_of(field(acceptance, "first", "acceptance"), "acceptance.first")
    );
    let mut grown = rows.clone();
    grown.insert(0, "e".to_owned());
    let second = match paginate(
        &grown,
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: first.next_cursor.map(JsonValue::String),
        },
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(
        second.items,
        rows_of(
            field(acceptance, "secondAfterNewEarlierItem", "acceptance"),
            "acceptance.secondAfterNewEarlierItem"
        )
    );
}
