//! The normalized comparator and its patch renderer. A diff is emitted as a
//! readable patch so a failure names the mismatch.
//!
//! What is asserted:
//!
//! - the status code, exactly, always;
//! - the recorded header set (a journal names the headers it asserts; extra
//!   headers on the actual response are not asserted, missing or changed ones
//!   are), header names case-insensitively and values after trimming;
//! - the body: kinds must agree (json/text/empty), JSON objects compare by
//!   key (response-body key order is never asserted), arrays element-wise in
//!   order unless the entry declares the path `unordered` (then both sides are
//!   sorted by canonical JSON text first), and error bodies compare wholly —
//!   reasons and codes are contract;
//! - a `"<volatile:CLASS>"` placeholder in the golden matches any value of its
//!   class ([`crate::journal::PlaceholderClass`]); a *missing* or *added* field
//!   is still a diff, because structure is contract even where values are not;
//! - a declared `normalize.volatile` path compares by shape: same kind, and
//!   for arrays the same length (a cursor may change; a list may not silently
//!   become shorter).
//!
//! Every diff carries a named reason ([`Reason`]) and the JSON path it was
//! found at, so a failure says *what* changed, not only that something did.

use memory_core::js_json::JsonValue;

use crate::journal::{Body, Normalize, Response, kind_of, path_matches, placeholder_class};

/// Why a comparison failed. The strings are the report's stable vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    StatusMismatch,
    HeaderMissing,
    HeaderValueMismatch,
    BodyKindMismatch,
    BodyMissingKey,
    BodyExtraKey,
    BodyValueMismatch,
    BodyArrayLength,
    BodyTextMismatch,
    VolatileTypeMismatch,
    ToleranceExceeded,
}

impl Reason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::StatusMismatch => "status-mismatch",
            Reason::HeaderMissing => "header-missing",
            Reason::HeaderValueMismatch => "header-value-mismatch",
            Reason::BodyKindMismatch => "body-kind-mismatch",
            Reason::BodyMissingKey => "body-missing-key",
            Reason::BodyExtraKey => "body-extra-key",
            Reason::BodyValueMismatch => "body-value-mismatch",
            Reason::BodyArrayLength => "body-array-length",
            Reason::BodyTextMismatch => "body-text-mismatch",
            Reason::VolatileTypeMismatch => "volatile-type-mismatch",
            Reason::ToleranceExceeded => "tolerance-exceeded",
        }
    }
}

/// One divergence, addressed by path and named by reason.
#[derive(Clone, Debug, PartialEq)]
pub struct Diff {
    pub path: String,
    pub reason: Reason,
    pub expected: String,
    pub actual: String,
}

/// Compares a recorded response against a live one under `normalize`.
#[must_use]
pub fn compare_response(golden: &Response, actual: &Response, normalize: &Normalize) -> Vec<Diff> {
    let mut diffs = Vec::new();
    if golden.status != actual.status {
        diffs.push(Diff {
            path: "response.status".to_owned(),
            reason: Reason::StatusMismatch,
            expected: golden.status.to_string(),
            actual: actual.status.to_string(),
        });
    }
    for (name, expected) in &golden.headers {
        match actual
            .headers
            .iter()
            .find(|(actual_name, _)| actual_name.eq_ignore_ascii_case(name))
        {
            None => diffs.push(Diff {
                path: format!("response.headers.{name}"),
                reason: Reason::HeaderMissing,
                expected: expected.clone(),
                actual: "(absent)".to_owned(),
            }),
            Some((_, actual_value)) => {
                if actual_value.trim() != expected.trim() {
                    diffs.push(Diff {
                        path: format!("response.headers.{name}"),
                        reason: Reason::HeaderValueMismatch,
                        expected: expected.clone(),
                        actual: actual_value.clone(),
                    });
                }
            }
        }
    }
    compare_body(&golden.body, &actual.body, normalize, &mut diffs);
    diffs
}

fn compare_body(golden: &Body, actual: &Body, normalize: &Normalize, diffs: &mut Vec<Diff>) {
    let mut push = |path: &str, reason: Reason, expected: String, actual: String| {
        diffs.push(Diff {
            path: path.to_owned(),
            reason,
            expected,
            actual,
        });
    };
    match (golden, actual) {
        (Body::Empty, Body::Empty) => {}
        (Body::Json(expected), Body::Json(actual)) => {
            compare_json(expected, actual, "body", normalize, &mut push);
        }
        (Body::Text(expected), Body::Text(actual)) => {
            if expected != actual {
                push(
                    "body",
                    Reason::BodyTextMismatch,
                    truncate(expected),
                    truncate(actual),
                );
            }
        }
        (expected, actual) => push(
            "body",
            Reason::BodyKindMismatch,
            expected.kind().to_owned(),
            actual.kind().to_owned(),
        ),
    }
}

/// Compares two JSON bodies. `path` is body-relative (`body.items[0].id`).
fn compare_json(
    expected: &JsonValue,
    actual: &JsonValue,
    path: &str,
    normalize: &Normalize,
    push: &mut impl FnMut(&str, Reason, String, String),
) {
    let relative = match path.strip_prefix("body") {
        Some(rest) => rest.strip_prefix('.').unwrap_or("").to_owned(),
        None => path.to_owned(),
    };
    if normalize
        .volatile
        .iter()
        .any(|pattern| path_matches(pattern, &relative))
    {
        match shape_mismatch(expected, actual) {
            None => return,
            Some(message) => {
                push(
                    path,
                    Reason::VolatileTypeMismatch,
                    format!("<volatile> {message}"),
                    render(actual),
                );
                return;
            }
        }
    }
    if let JsonValue::String(text) = expected
        && let Some(class) = placeholder_class(text)
    {
        if let Err(message) = class.accepts(actual) {
            push(
                path,
                Reason::VolatileTypeMismatch,
                text.clone(),
                format!("{} ({message})", render(actual)),
            );
        }
        return;
    }

    match (expected, actual) {
        (JsonValue::Object(expected_entries), JsonValue::Object(actual_entries)) => {
            for (key, expected_value) in expected_entries {
                let found = actual_entries.iter().find(|(name, _)| name == key);
                match found {
                    Some((_, actual_value)) => compare_json(
                        expected_value,
                        actual_value,
                        &format!("{path}.{key}"),
                        normalize,
                        push,
                    ),
                    None => push(
                        &format!("{path}.{key}"),
                        Reason::BodyMissingKey,
                        render(expected_value),
                        "(absent)".to_owned(),
                    ),
                }
            }
            for (key, actual_value) in actual_entries {
                if !expected_entries.iter().any(|(name, _)| name == key) {
                    push(
                        &format!("{path}.{key}"),
                        Reason::BodyExtraKey,
                        "(absent)".to_owned(),
                        render(actual_value),
                    );
                }
            }
        }
        (JsonValue::Array(expected_items), JsonValue::Array(actual_items)) => {
            let unordered = normalize
                .unordered
                .iter()
                .any(|pattern| path_matches(pattern, &relative));
            if unordered {
                let mut expected_sorted: Vec<&JsonValue> = expected_items.iter().collect();
                let mut actual_sorted: Vec<&JsonValue> = actual_items.iter().collect();
                expected_sorted.sort_by_key(|value| canonical_text(value));
                actual_sorted.sort_by_key(|value| canonical_text(value));
                if expected_sorted.len() != actual_sorted.len() {
                    push(
                        path,
                        Reason::BodyArrayLength,
                        expected_sorted.len().to_string(),
                        actual_sorted.len().to_string(),
                    );
                    return;
                }
                for (index, (expected_item, actual_item)) in
                    expected_sorted.iter().zip(actual_sorted.iter()).enumerate()
                {
                    compare_json(
                        expected_item,
                        actual_item,
                        &format!("{path}[{index}](unordered)"),
                        normalize,
                        push,
                    );
                }
                return;
            }
            if expected_items.len() != actual_items.len() {
                push(
                    path,
                    Reason::BodyArrayLength,
                    expected_items.len().to_string(),
                    actual_items.len().to_string(),
                );
                return;
            }
            for (index, (expected_item, actual_item)) in
                expected_items.iter().zip(actual_items.iter()).enumerate()
            {
                compare_json(
                    expected_item,
                    actual_item,
                    &format!("{path}[{index}]"),
                    normalize,
                    push,
                );
            }
        }
        (expected_scalar, actual_scalar) => {
            if expected_scalar != actual_scalar {
                let tolerant = matches!(
                    (expected_scalar, actual_scalar),
                    (JsonValue::Number(_), JsonValue::Number(_))
                ) && normalize
                    .tolerance
                    .iter()
                    .any(|rule| path_matches(&rule.path, &relative));
                let reason = if tolerant {
                    Reason::ToleranceExceeded
                } else {
                    Reason::BodyValueMismatch
                };
                push(path, reason, render(expected_scalar), render(actual_scalar));
            }
        }
    }
}

/// The shape check a declared `volatile` path performs: same JSON kind, and
/// for arrays the same length.
fn shape_mismatch(expected: &JsonValue, actual: &JsonValue) -> Option<String> {
    if kind_of(expected) != kind_of(actual) {
        return Some(format!("{} -> {}", kind_of(expected), kind_of(actual)));
    }
    if let (JsonValue::Array(expected_items), JsonValue::Array(actual_items)) = (expected, actual)
        && expected_items.len() != actual_items.len()
    {
        return Some(format!(
            "array length {} -> {}",
            expected_items.len(),
            actual_items.len()
        ));
    }
    None
}

/// Sortable, key-order-independent text of a JSON value: object keys sorted
/// recursively, then the compact JSON form.
#[must_use]
pub fn canonical_text(value: &JsonValue) -> String {
    sorted(value).to_json_string()
}

fn sorted(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(sorted).collect()),
        JsonValue::Object(entries) => {
            let mut entries: Vec<(String, JsonValue)> = entries
                .iter()
                .map(|(key, value)| (key.clone(), sorted(value)))
                .collect();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            JsonValue::Object(entries)
        }
        scalar => scalar.clone(),
    }
}

fn render(value: &JsonValue) -> String {
    truncate(&value.to_json_string())
}

fn truncate(text: &str) -> String {
    const LIMIT: usize = 200;
    if text.len() <= LIMIT {
        return text.to_owned();
    }
    let mut end = LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Renders one entry's diffs as the report's patch lines.
#[must_use]
pub fn render_patches(entry: &str, diffs: &[Diff]) -> String {
    let mut out = String::new();
    if diffs.is_empty() {
        out.push_str(&format!("  ok         {entry}\n"));
        return out;
    }
    out.push_str(&format!(
        "  DIVERGED   {entry}  ({} divergence{})\n",
        diffs.len(),
        if diffs.len() == 1 { "" } else { "s" }
    ));
    for diff in diffs {
        out.push_str(&format!(
            "      {}  {}  golden={}  actual={}\n",
            diff.path,
            diff.reason.as_str(),
            diff.expected,
            diff.actual
        ));
    }
    out
}

/// The report header for one journal run.
#[must_use]
pub fn render_header(journal: &str, source: &str, target: &str) -> String {
    format!("differential  {journal} ({source}) vs {target}\n")
}

/// The report footer; `None` when every entry matched.
#[must_use]
pub fn render_verdict(total: usize, failed: usize, divergences: usize) -> String {
    if failed == 0 {
        format!("differential  ok - {total} entries, 0 divergences\n")
    } else {
        format!(
            "differential  failed - {divergences} divergence{} across {failed} of {total} entries\n",
            if divergences == 1 { "" } else { "s" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::{Normalize, PlaceholderClass, placeholder_text};

    fn json(text: &str) -> JsonValue {
        JsonValue::from_json_str(text).unwrap_or_else(|error| panic!("{error}"))
    }

    fn response(text: &str) -> Response {
        Response {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: Body::Json(json(text)),
        }
    }

    #[test]
    fn a_matching_pair_reports_no_diffs() {
        let golden = response(r#"{"total":3,"items":[{"id":"a"},{"id":"b"}]}"#);
        let actual = response(r#"{"items":[{"id":"a"},{"id":"b"}],"total":3}"#);
        let diffs = compare_response(&golden, &actual, &Normalize::default());
        assert_eq!(diffs, Vec::new(), "key order is never asserted");
    }

    #[test]
    fn a_one_field_diff_names_the_path_and_reason() {
        let golden = response(r#"{"total":3,"items":[]}"#);
        let actual = response(r#"{"total":4,"items":[]}"#);
        let diffs = compare_response(&golden, &actual, &Normalize::default());
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "body.total");
        assert_eq!(diffs[0].reason, Reason::BodyValueMismatch);
        let patch = render_patches("GET /v1/memories/counts", &diffs);
        assert!(
            patch.contains("body.total") && patch.contains("body-value-mismatch"),
            "{patch}"
        );
        assert!(
            patch.contains("golden=3") && patch.contains("actual=4"),
            "{patch}"
        );
    }

    #[test]
    fn status_and_headers_are_asserted_and_named() {
        let golden = response("{}");
        let mut actual = response("{}");
        actual.status = 404;
        actual.headers = Vec::new();
        let diffs = compare_response(&golden, &actual, &Normalize::default());
        assert_eq!(diffs.len(), 2);
        assert_eq!(diffs[0].path, "response.status");
        assert_eq!(diffs[0].reason, Reason::StatusMismatch);
        assert_eq!(diffs[1].path, "response.headers.content-type");
        assert_eq!(diffs[1].reason, Reason::HeaderMissing);
    }

    #[test]
    fn extra_headers_on_the_actual_side_are_not_asserted() {
        let golden = response("{}");
        let mut actual = response("{}");
        actual
            .headers
            .push(("x-request-id".to_owned(), "abc".to_owned()));
        assert_eq!(
            compare_response(&golden, &actual, &Normalize::default()),
            Vec::new()
        );
    }

    #[test]
    fn missing_and_added_fields_are_diffs_even_beside_placeholders() {
        let golden = response(r#"{"id":"<volatile:id>","total":1}"#);
        let actual = response(r#"{"id":"mem-9","total":1,"extra":true}"#);
        let diffs = compare_response(&golden, &actual, &Normalize::default());
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "body.extra");
        assert_eq!(diffs[0].reason, Reason::BodyExtraKey);

        let golden = response(r#"{"id":"<volatile:id>","total":1}"#);
        let actual = response(r#"{"id":"mem-9"}"#);
        let diffs = compare_response(&golden, &actual, &Normalize::default());
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "body.total");
        assert_eq!(diffs[0].reason, Reason::BodyMissingKey);
    }

    #[test]
    fn a_placeholder_accepts_its_class_and_refuses_another() {
        let golden = response(r#"{"id":"<volatile:id>","at":"<volatile:timestamp>"}"#);
        let actual = response(r#"{"id":"mem-9","at":"2026-03-01T00:00:00.000Z"}"#);
        assert_eq!(
            compare_response(&golden, &actual, &Normalize::default()),
            Vec::new()
        );

        let wrong_type = response(r#"{"id":7,"at":"2026-03-01T00:00:00.000Z"}"#);
        let diffs = compare_response(&golden, &wrong_type, &Normalize::default());
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].path, "body.id");
        assert_eq!(diffs[0].reason, Reason::VolatileTypeMismatch);

        let wrong_shape = response(r#"{"id":"mem-9","at":"tomorrow"}"#);
        let diffs = compare_response(&golden, &wrong_shape, &Normalize::default());
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].reason, Reason::VolatileTypeMismatch);
    }

    #[test]
    fn declared_volatile_paths_compare_by_shape_on_both_sides() {
        let normalize = Normalize {
            volatile: vec!["runId".to_owned(), "items[*].seenAt".to_owned()],
            unordered: Vec::new(),
            tolerance: Vec::new(),
        };
        let golden = response(r#"{"runId":"r-1","items":[{"seenAt":"2026-03-01T00:00:00.000Z"}]}"#);
        let actual = response(r#"{"runId":"r-2","items":[{"seenAt":"2026-03-02T00:00:00.000Z"}]}"#);
        assert_eq!(compare_response(&golden, &actual, &normalize), Vec::new());

        // The shape is still asserted: a number where a string was is a diff.
        let wrong = response(r#"{"runId":2,"items":[{"seenAt":"2026-03-02T00:00:00.000Z"}]}"#);
        let diffs = compare_response(&golden, &wrong, &normalize);
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].reason, Reason::VolatileTypeMismatch);

        // A shorter list is not "volatile": the element path is, the array is not.
        let shorter = response(r#"{"runId":"r-2","items":[]}"#);
        let diffs = compare_response(&golden, &shorter, &normalize);
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].reason, Reason::BodyArrayLength);
    }

    #[test]
    fn unordered_paths_compare_as_multisets() {
        let normalize = Normalize {
            volatile: Vec::new(),
            unordered: vec!["items".to_owned()],
            tolerance: Vec::new(),
        };
        let golden = response(r#"{"items":[{"id":"a"},{"id":"b"}]}"#);
        let actual = response(r#"{"items":[{"id":"b"},{"id":"a"}]}"#);
        assert_eq!(compare_response(&golden, &actual, &normalize), Vec::new());

        let different = response(r#"{"items":[{"id":"b"},{"id":"c"}]}"#);
        let diffs = compare_response(&golden, &different, &normalize);
        assert_eq!(diffs.len(), 2, "different multisets diverge per position");
        assert!(
            diffs.iter().all(|diff| diff.path.contains("(unordered)")),
            "{diffs:?}"
        );

        let shorter = response(r#"{"items":[{"id":"a"}]}"#);
        let diffs = compare_response(&golden, &shorter, &normalize);
        assert_eq!(diffs[0].reason, Reason::BodyArrayLength);
    }

    #[test]
    fn array_order_is_asserted_unless_declared_unordered() {
        let golden = response(r#"{"items":["a","b"]}"#);
        let actual = response(r#"{"items":["b","a"]}"#);
        let diffs = compare_response(&golden, &actual, &Normalize::default());
        assert_eq!(diffs.len(), 2, "both positions differ: {diffs:?}");
        assert_eq!(diffs[0].path, "body.items[0]");
    }

    #[test]
    fn text_and_empty_bodies_compare_exactly_by_kind() {
        let golden = Response {
            status: 200,
            headers: Vec::new(),
            body: Body::Text("hello\n".to_owned()),
        };
        let same = Response {
            status: 200,
            headers: Vec::new(),
            body: Body::Text("hello\n".to_owned()),
        };
        assert_eq!(
            compare_response(&golden, &same, &Normalize::default()),
            Vec::new()
        );

        let changed = Response {
            status: 200,
            headers: Vec::new(),
            body: Body::Text("hello".to_owned()),
        };
        let diffs = compare_response(&golden, &changed, &Normalize::default());
        assert_eq!(diffs[0].reason, Reason::BodyTextMismatch);

        let as_json = response("\"hello\\n\"");
        let diffs = compare_response(&golden, &as_json, &Normalize::default());
        assert_eq!(diffs[0].reason, Reason::BodyKindMismatch);
    }

    #[test]
    fn canonical_text_is_key_order_independent() {
        assert_eq!(
            canonical_text(&json(r#"{"b":1,"a":{"d":2,"c":3}}"#)),
            canonical_text(&json(r#"{"a":{"c":3,"d":2},"b":1}"#))
        );
        assert_eq!(
            canonical_text(&json(r#"{"a":1}"#)),
            r#"{"a":1}"#,
            "the canonical form is the compact JSON text"
        );
    }

    #[test]
    fn patch_lines_carry_every_reason_the_comparator_emits() {
        // A guard against a reason being added without a stable name.
        for reason in [
            Reason::StatusMismatch,
            Reason::HeaderMissing,
            Reason::HeaderValueMismatch,
            Reason::BodyKindMismatch,
            Reason::BodyMissingKey,
            Reason::BodyExtraKey,
            Reason::BodyValueMismatch,
            Reason::BodyArrayLength,
            Reason::BodyTextMismatch,
            Reason::VolatileTypeMismatch,
        ] {
            assert!(!reason.as_str().is_empty());
            assert!(
                reason
                    .as_str()
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-')
            );
        }
        assert_eq!(placeholder_text(PlaceholderClass::Id), "<volatile:id>");
    }
}
