//! Unit vectors for keyset pagination.

use super::*;
use crate::base64url::base64_url_decode;

fn request(limit: Option<JsonValue>) -> PageRequest {
    PageRequest {
        limit,
        cursor: None,
    }
}

fn rows() -> Vec<String> {
    ["d", "c", "b", "a"]
        .iter()
        .map(|row| (*row).to_owned())
        .collect()
}

#[test]
fn keyset_pagination_survives_new_earlier_items_and_binds_cursors_to_filters() {
    let first = match paginate(
        &rows(),
        &request(Some(JsonValue::Number(2.0))),
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(first.items, ["d", "c"]);
    assert_eq!(first.limit, 2);

    let mut with_new_arrival = rows();
    with_new_arrival.insert(0, "e".to_owned());
    let second = match paginate(
        &with_new_arrival,
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: Some(JsonValue::String(
                first.next_cursor.clone().unwrap_or_default(),
            )),
        },
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(second.items, ["b", "a"]);
    assert_eq!(second.next_cursor, None);
    assert_eq!(second.total, 5);

    let wrong_scope = paginate(
        &rows(),
        &PageRequest {
            limit: Some(JsonValue::Number(2.0)),
            cursor: first.next_cursor.clone().map(JsonValue::String),
        },
        "query:b",
        String::clone,
        true,
        100,
    );
    assert_eq!(
        wrong_scope.map_err(|error| error.message),
        Err("Invalid page cursor for these filters".to_owned())
    );

    for limit in [0.0, 101.0, 1.5] {
        assert!(
            paginate(
                &rows(),
                &request(Some(JsonValue::Number(limit))),
                "a",
                String::clone,
                true,
                100
            )
            .is_err(),
            "{limit} should be refused"
        );
    }
    assert!(
        paginate(
            &rows(),
            &request(Some(JsonValue::String("x".to_owned()))),
            "a",
            String::clone,
            true,
            100
        )
        .is_err()
    );
}

#[test]
fn the_limit_coercion_is_javascripts_number_conversion() {
    let accepted = |limit: JsonValue| -> Option<usize> {
        paginate(
            &rows(),
            &request(Some(limit)),
            "a",
            String::clone,
            true,
            100,
        )
        .ok()
        .map(|page| page.limit)
    };
    assert_eq!(
        accepted(JsonValue::String("  50  ".to_owned())),
        Some(50),
        "surrounding whitespace is trimmed"
    );
    assert_eq!(accepted(JsonValue::String("1e2".to_owned())), Some(100));
    assert_eq!(accepted(JsonValue::String("+5".to_owned())), Some(5));
    assert_eq!(accepted(JsonValue::String("5.0".to_owned())), Some(5));
    assert_eq!(
        accepted(JsonValue::Bool(true)),
        Some(1),
        "Number(true) is 1"
    );
    assert_eq!(
        accepted(JsonValue::String(String::new())),
        None,
        "Number(\"\") is 0"
    );
    assert_eq!(accepted(JsonValue::Null), None, "Number(null) is 0");
    assert_eq!(
        accepted(JsonValue::Number(100.0)),
        Some(100),
        "the maximum passes"
    );
    assert_eq!(accepted(JsonValue::Number(101.0)), None);
}

#[test]
fn descending_is_the_default_and_ascending_reverses_the_pages() {
    let descending = match paginate(&rows(), &request(None), "a", String::clone, true, 100) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(descending.items, ["d", "c", "b", "a"]);
    assert_eq!(descending.limit, 50, "an absent limit defaults to 50");

    let ascending = match paginate(&rows(), &request(None), "a", String::clone, false, 100) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(ascending.items, ["a", "b", "c", "d"]);
    assert_eq!(ascending.next_cursor, None, "everything fit");
}

#[test]
fn a_page_with_exactly_the_limit_left_over_has_no_cursor() {
    let page = match paginate(
        &rows(),
        &request(Some(JsonValue::Number(4.0))),
        "a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(page.items.len(), 4);
    assert_eq!(page.next_cursor, None);
}

#[test]
fn an_empty_cursor_is_no_cursor() {
    for cursor in [JsonValue::String(String::new()), JsonValue::Null] {
        let page = match paginate(
            &rows(),
            &PageRequest {
                limit: Some(JsonValue::Number(2.0)),
                cursor: Some(cursor),
            },
            "a",
            String::clone,
            true,
            100,
        ) {
            Ok(page) => page,
            Err(error) => panic!("{error}"),
        };
        assert_eq!(page.items, ["d", "c"]);
    }
}

#[test]
fn the_scope_fingerprint_is_the_first_twenty_four_hex_characters() {
    let fingerprint = scope_fingerprint("query:a");
    assert_eq!(fingerprint.len(), 24);
    assert!(
        fingerprint
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );
    assert_ne!(fingerprint, scope_fingerprint("query:b"));
    assert_eq!(
        fingerprint,
        compute_hash("query:a").chars().take(24).collect::<String>()
    );
}

#[test]
fn a_cursor_carries_its_key_and_its_scope() {
    let page = match paginate(
        &rows(),
        &request(Some(JsonValue::Number(2.0))),
        "query:a",
        String::clone,
        true,
        100,
    ) {
        Ok(page) => page,
        Err(error) => panic!("{error}"),
    };
    let cursor = page.next_cursor.unwrap_or_default();
    let decoded = base64_url_decode(&cursor).unwrap_or_default();
    assert_eq!(
        decoded,
        format!(
            "{{\"key\":\"c\",\"scope\":\"{}\"}}",
            scope_fingerprint("query:a")
        )
    );
}

#[test]
fn a_cursor_longer_than_the_bound_refuses_before_decoding() {
    let long = "x".repeat(4097);
    let error = paginate(
        &rows(),
        &PageRequest {
            limit: None,
            cursor: Some(JsonValue::String(long)),
        },
        "a",
        String::clone,
        true,
        100,
    )
    .err()
    .unwrap_or(PagingError {
        message: "expected a refusal".to_owned(),
        invalid_length: false,
    });
    assert_eq!(error.message, "Invalid page cursor");
    assert!(
        error.invalid_length,
        "the length refusal has its own message"
    );

    // Exactly at the bound it is attempted as a cursor, not refused for length.
    let at_bound = "x".repeat(4096);
    assert_eq!(
        paginate(
            &rows(),
            &PageRequest {
                limit: None,
                cursor: Some(JsonValue::String(at_bound)),
            },
            "a",
            String::clone,
            true,
            100,
        )
        .map_err(|error| (error.message, error.invalid_length)),
        Err(("Invalid page cursor for these filters".to_owned(), false))
    );
}

#[test]
fn the_journal_route_lifts_the_limit_ceiling() {
    let error = paginate(
        &rows(),
        &request(Some(JsonValue::Number(1001.0))),
        "a",
        String::clone,
        true,
        1000,
    )
    .err()
    .unwrap_or(PagingError {
        message: "expected a refusal".to_owned(),
        invalid_length: false,
    });
    assert_eq!(error.message, "limit must be an integer from 1 to 1000");
    assert!(
        paginate(
            &rows(),
            &request(Some(JsonValue::Number(1000.0))),
            "a",
            String::clone,
            true,
            1000
        )
        .is_ok()
    );
}
