//! The search page's paging surface (ported from
//! `apps/server/src/search-pagination.ts` and the `paginate(...)` limit
//! validation it borrows).
//!
//! Search once; page the ranked result without another AI call or access-count
//! increment. Filters are post-recall: they select within the candidate window
//! the ranked search already returned (at most 100 rows), never enumerate the
//! corpus and never widen that window, so a match ranked below it stays out of
//! reach whatever the filters say.
//!
//! What is here is the pure half: the sort-order rule, the filter predicate,
//! the snapshot scope key, the cursor codec with its refusals, the duplicate
//! absorption and the paging loop over an already-ranked id list. The snapshot
//! cache itself (a per-service `WeakMap` with a ten-minute expiry and a
//! hundred-entry bound) and the service calls that fill a snapshot are service
//! state, not math.
//!
//! These strings are transcribed from the Node source rather than recorded from
//! a running server: importing `search-pagination.ts` pulls `service.ts` and its
//! dependency graph, which needs an installed `node_modules`. The end-to-end
//! proof for this route is the wire lane, which runs the Node server with its
//! dependencies present; the two
//! cursor *formats* that are shared with keyset paging are fixture-asserted in
//! `fixtures/wire/pagination-vectors.json`.

use std::collections::BTreeMap;

use crate::base64url::{base64_url_decode, base64_url_encode};
use crate::js_json::JsonValue;
use crate::js_text::{js_length, js_trim};
use crate::types::MemoryFrontmatter;

/// How many rows the ranked search returns before filters narrow them.
pub const SEARCH_PAGE_WINDOW: i64 = 100;
/// The most snapshots one service keeps, and how long one lives.
pub const SNAPSHOT_LIMIT: usize = 100;
pub const SNAPSHOT_TTL_MS: f64 = 600_000.0;
pub const SEARCH_CURSOR_MAX_UNITS: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPageError {
    pub message: String,
}

impl SearchPageError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SearchPageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SearchPageError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Relevance,
    Recent,
}

/// `sortOrder(value)`: absent means relevance; anything else refuses.
pub fn sort_order(value: Option<&str>) -> Result<SortOrder, SearchPageError> {
    match value {
        None => Ok(SortOrder::Relevance),
        Some("relevance") => Ok(SortOrder::Relevance),
        Some("recent") => Ok(SortOrder::Recent),
        Some(_) => Err(SearchPageError::new("sort must be relevance or recent")),
    }
}

/// `verbose must be a boolean` (the member is refused when present and not a
/// boolean).
pub fn validate_verbose(verbose: Option<&JsonValue>) -> Result<(), SearchPageError> {
    match verbose {
        None => Ok(()),
        Some(JsonValue::Bool(_)) => Ok(()),
        Some(_) => Err(SearchPageError::new("verbose must be a boolean")),
    }
}

/// The filter values after `requestText`/`requestInstant` validation: text is a
/// non-empty string, an instant is a parseable ISO value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchFilters {
    pub entity_ref: Option<String>,
    pub category: Option<String>,
    pub subject: Option<String>,
    pub thread_id: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
}

pub fn request_text(name: &str, value: Option<&str>) -> Result<Option<String>, SearchPageError> {
    match value {
        None => Ok(None),
        Some(text) if !text.is_empty() => Ok(Some(text.to_owned())),
        Some(_) => Err(SearchPageError::new(format!(
            "{name} must be a non-empty string"
        ))),
    }
}

pub fn request_instant(name: &str, value: Option<&str>) -> Result<Option<String>, SearchPageError> {
    match value {
        None => Ok(None),
        Some(text) if crate::temporal::parse_instant(text).is_some() => Ok(Some(text.to_owned())),
        Some(_) => Err(SearchPageError::new(format!(
            "{name} must be an ISO instant"
        ))),
    }
}

/// `filtersAreEmpty`: no filter is set, so every row matches.
#[must_use]
pub fn filters_are_empty(filters: &SearchFilters) -> bool {
    filters.entity_ref.is_none()
        && filters.category.is_none()
        && filters.subject.is_none()
        && filters.thread_id.is_none()
        && filters.since.is_none()
        && filters.until.is_none()
}

/// `matchesFilters`: equality on the four text members and a half-open
/// comparison on `observedAt` for the two instants. A record without
/// frontmatter, or without an `observedAt`, fails a time filter; a record with
/// an unparseable `observedAt` fails it too (the comparison is false).
#[must_use]
pub fn matches_filters(frontmatter: Option<&MemoryFrontmatter>, filters: &SearchFilters) -> bool {
    if filters_are_empty(filters) {
        return true;
    }
    let Some(frontmatter) = frontmatter else {
        return false;
    };
    let text_of = |key: &str| frontmatter.get(key).and_then(JsonValue::as_str);
    if let Some(entity_ref) = &filters.entity_ref
        && text_of("entityRef") != Some(entity_ref.as_str())
    {
        return false;
    }
    if let Some(category) = &filters.category
        && text_of("category") != Some(category.as_str())
    {
        return false;
    }
    if let Some(subject) = &filters.subject
        && text_of("subject") != Some(subject.as_str())
    {
        return false;
    }
    if let Some(thread_id) = &filters.thread_id
        && text_of("threadId") != Some(thread_id.as_str())
    {
        return false;
    }
    let observed_at = text_of("observedAt").and_then(crate::temporal::parse_instant);
    if let Some(since) = &filters.since {
        let Some(since_ms) = crate::temporal::parse_instant(since) else {
            return false;
        };
        if observed_at.is_none_or(|observed| observed < since_ms) {
            return false;
        }
    }
    if let Some(until) = &filters.until {
        let Some(until_ms) = crate::temporal::parse_instant(until) else {
            return false;
        };
        if observed_at.is_none_or(|observed| observed > until_ms) {
            return false;
        }
    }
    true
}

/// The snapshot key is bound to the exact authorized context, not transport
/// hints or identity policy.
///
/// `JSON.stringify([...])` over the access and search field list in stable
/// order. The authorized namespace set is part of the cache key so snapshots
/// cannot be reused across access contexts.
#[must_use]
pub fn snapshot_scope(
    access: &crate::access::AccessContext<'_>,
    text: &str,
    filters: &SearchFilters,
    sort: SortOrder,
) -> String {
    JsonValue::Array(vec![
        JsonValue::String(access.token_id.to_owned()),
        JsonValue::Array(
            access
                .read_namespaces
                .iter()
                .map(|namespace| JsonValue::String(namespace.clone()))
                .collect(),
        ),
        JsonValue::Bool(access.capabilities.admin),
        JsonValue::String(text.to_owned()),
        filters
            .entity_ref
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
        filters
            .category
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
        filters
            .subject
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
        filters
            .thread_id
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
        filters
            .since
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
        filters
            .until
            .as_ref()
            .map_or(JsonValue::Null, |value| JsonValue::String(value.clone())),
        JsonValue::String(match sort {
            SortOrder::Relevance => "relevance".to_owned(),
            SortOrder::Recent => "recent".to_owned(),
        }),
    ])
    .to_json_string()
}

#[must_use]
pub fn encode_search_cursor(id: &str, offset: i64) -> String {
    let mut value = JsonValue::Object(Vec::new());
    value.object_insert("id", JsonValue::String(id.to_owned()));
    value.object_insert("offset", JsonValue::Number(offset as f64));
    base64_url_encode(value.to_json_string().as_bytes())
}

/// `Invalid search cursor` covers every decode failure: a non-string, an
/// over-long value, unparseable base64url, unparseable JSON, a missing id and
/// an offset that is not a non-negative safe integer.
pub fn decode_search_cursor(cursor: &JsonValue) -> Result<(String, i64), SearchPageError> {
    let invalid = || SearchPageError::new("Invalid search cursor");
    let Some(text) = cursor.as_str() else {
        return Err(invalid());
    };
    if js_length(text) > SEARCH_CURSOR_MAX_UNITS {
        return Err(invalid());
    }
    let decoded = base64_url_decode(text).map_err(|_| invalid())?;
    let parsed = JsonValue::from_json_str(&decoded).map_err(|_| invalid())?;
    let id = parsed
        .get("id")
        .and_then(JsonValue::as_str)
        .ok_or_else(invalid)?
        .to_owned();
    let offset = parsed
        .get("offset")
        .and_then(JsonValue::as_f64)
        .ok_or_else(invalid)?;
    if offset.fract() != 0.0
        || !offset.is_finite()
        || offset < 0.0
        || offset > 9_007_199_254_740_991.0
    {
        return Err(invalid());
    }
    Ok((id, offset as i64))
}

/// The `recent` sort key: an absent or unparseable `observedAt` sorts last
/// (`Number.NEGATIVE_INFINITY`, which the comparator orders in ascending
/// input).
#[must_use]
pub fn recent_sort_key(observed_at: Option<&str>) -> f64 {
    observed_at
        .and_then(crate::temporal::parse_instant)
        .unwrap_or(f64::NEG_INFINITY)
}

/// `rows.sort((a, b) => (at(b) - at(a)) || (a.id < b.id ? -1 : 1))`: by instant
/// descending, then id ascending.
pub fn sort_rows_recent(rows: &mut [(String, Option<String>)]) {
    rows.sort_by(|a, b| {
        let (a_at, b_at) = (
            recent_sort_key(a.1.as_deref()),
            recent_sort_key(b.1.as_deref()),
        );
        b_at.partial_cmp(&a_at)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
}

/// The absorbed-duplicate rule: every id that appears inside a duplicate group
/// is dropped from the page, and the group is attached to its representative.
#[must_use]
pub fn absorb_duplicates(
    rows: &[String],
    groups: &BTreeMap<String, Vec<String>>,
) -> (Vec<String>, BTreeMap<String, Vec<String>>) {
    let mut absorbed: Vec<&str> = Vec::new();
    for list in groups.values() {
        for duplicate in list {
            absorbed.push(duplicate.as_str());
        }
    }
    let mut ids: Vec<String> = Vec::new();
    let mut duplicates: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in rows {
        if absorbed.contains(&row.as_str()) {
            continue;
        }
        ids.push(row.clone());
        if let Some(group) = groups.get(row) {
            duplicates.insert(row.clone(), group.clone());
        }
    }
    (ids, duplicates)
}

/// A snapshot as the service keeps it: the ranked ids and their duplicate
/// groups. The scope and expiry stay with the cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchSnapshot {
    pub ids: Vec<String>,
    pub duplicates: BTreeMap<String, Vec<String>>,
}

/// One page of a snapshot: the ids to read, and whether a cursor continues.
/// The caller resolves each id (a record that disappeared is skipped, exactly
/// as the Node loop skips a `not_found`), so this returns the id list rather
/// than the records.
pub fn page_snapshot(
    snapshot: &SearchSnapshot,
    offset: usize,
    limit: usize,
) -> Result<(Vec<String>, bool), SearchPageError> {
    if offset > snapshot.ids.len() {
        return Err(SearchPageError::new("Invalid search cursor"));
    }
    let mut ids: Vec<String> = Vec::new();
    let mut cursor = offset;
    while cursor < snapshot.ids.len() && ids.len() < limit {
        ids.push(snapshot.ids[cursor].clone());
        cursor += 1;
    }
    Ok((ids, cursor < snapshot.ids.len()))
}

/// The trimmed text a filter name carries, for a caller that has already
/// validated it (the search route trims nothing else).
#[must_use]
pub fn filter_name_trimmed(value: &str) -> String {
    js_trim(value).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MemoryCategory, MemoryFrontmatter};

    fn frontmatter(over: &[(&str, JsonValue)]) -> MemoryFrontmatter {
        let mut fm = MemoryFrontmatter::new(
            "mem-1",
            MemoryCategory::Fact,
            "2026-03-01T00:00:00.000Z",
            "2026-03-01T00:00:00.000Z",
            "test",
            "alpha",
        );
        for (key, value) in over {
            fm.set(*key, value.clone());
        }
        fm
    }

    #[test]
    fn the_sort_order_is_relevance_by_default_and_refuses_anything_else() {
        assert_eq!(sort_order(None), Ok(SortOrder::Relevance));
        assert_eq!(sort_order(Some("relevance")), Ok(SortOrder::Relevance));
        assert_eq!(sort_order(Some("recent")), Ok(SortOrder::Recent));
        assert_eq!(
            sort_order(Some("oldest")).map_err(|error| error.message),
            Err("sort must be relevance or recent".to_owned())
        );
        assert_eq!(
            validate_verbose(Some(&JsonValue::String("yes".to_owned())))
                .map_err(|error| error.message),
            Err("verbose must be a boolean".to_owned())
        );
        assert!(validate_verbose(Some(&JsonValue::Bool(true))).is_ok());
        assert!(validate_verbose(None).is_ok());
    }

    #[test]
    fn the_filter_values_are_validated_with_the_recorded_messages() {
        assert_eq!(request_text("entityRef", None), Ok(None));
        assert_eq!(
            request_text("entityRef", Some("svc")).unwrap_or_default(),
            Some("svc".to_owned())
        );
        assert_eq!(
            request_text("entityRef", Some("")).map_err(|error| error.message),
            Err("entityRef must be a non-empty string".to_owned())
        );
        assert_eq!(
            request_instant("since", Some("yesterday")).map_err(|error| error.message),
            Err("since must be an ISO instant".to_owned())
        );
        assert!(request_instant("since", Some("2026-06-01T00:00:00.000Z")).is_ok());
    }

    #[test]
    fn an_empty_filter_set_matches_every_row_including_one_without_frontmatter() {
        let filters = SearchFilters::default();
        assert!(filters_are_empty(&filters));
        assert!(matches_filters(None, &filters));
        assert!(matches_filters(Some(&frontmatter(&[])), &filters));
    }

    #[test]
    fn the_text_filters_compare_exactly_and_a_record_without_frontmatter_fails() {
        let filters = SearchFilters {
            entity_ref: Some("svc".to_owned()),
            category: Some("fact".to_owned()),
            subject: Some("world".to_owned()),
            thread_id: Some("th-1".to_owned()),
            ..SearchFilters::default()
        };
        let matching = frontmatter(&[
            ("entityRef", JsonValue::String("svc".to_owned())),
            ("subject", JsonValue::String("world".to_owned())),
            ("threadId", JsonValue::String("th-1".to_owned())),
        ]);
        assert!(matches_filters(Some(&matching), &filters));
        assert!(
            !matches_filters(None, &filters),
            "no frontmatter fails a filter"
        );
        assert!(!matches_filters(
            Some(&frontmatter(&[(
                "entityRef",
                JsonValue::String("other".to_owned())
            )])),
            &filters
        ));
        assert!(
            !matches_filters(Some(&frontmatter(&[])), &filters),
            "an absent member is not a match"
        );
    }

    #[test]
    fn the_instant_filters_require_a_parsable_observed_at_inside_the_range() {
        let filters = SearchFilters {
            since: Some("2026-06-01T00:00:00.000Z".to_owned()),
            until: Some("2026-06-30T00:00:00.000Z".to_owned()),
            ..SearchFilters::default()
        };
        let inside = frontmatter(&[(
            "observedAt",
            JsonValue::String("2026-06-15T00:00:00.000Z".to_owned()),
        )]);
        assert!(matches_filters(Some(&inside), &filters));
        let before = frontmatter(&[(
            "observedAt",
            JsonValue::String("2026-05-31T23:59:59.999Z".to_owned()),
        )]);
        assert!(!matches_filters(Some(&before), &filters));
        let after = frontmatter(&[(
            "observedAt",
            JsonValue::String("2026-07-01T00:00:00.000Z".to_owned()),
        )]);
        assert!(!matches_filters(Some(&after), &filters));
        let absent = frontmatter(&[]);
        assert!(
            !matches_filters(Some(&absent), &filters),
            "no observedAt fails"
        );
        let corrupt = frontmatter(&[("observedAt", JsonValue::String("not a date".to_owned()))]);
        assert!(!matches_filters(Some(&corrupt), &filters));
        // The upper bound is inclusive.
        let exactly_until = frontmatter(&[(
            "observedAt",
            JsonValue::String("2026-06-30T00:00:00.000Z".to_owned()),
        )]);
        assert!(matches_filters(Some(&exactly_until), &filters));
    }

    #[test]
    fn the_snapshot_key_contains_only_generic_access_and_query_state() {
        let filters = SearchFilters {
            category: Some("fact".to_owned()),
            ..SearchFilters::default()
        };
        let namespaces = ["alpha".to_owned(), "team".to_owned()];
        let access = crate::access::AccessContext {
            token_id: "tok-a",
            read_namespaces: &namespaces,
            write_namespace: "alpha",
            capabilities: crate::access::Capabilities {
                admin: false,
                maintain: false,
            },
        };
        let scope = snapshot_scope(&access, "staging port", &filters, SortOrder::Relevance);
        assert_eq!(
            scope,
            "[\"tok-a\",[\"alpha\",\"team\"],false,\"staging port\",null,\"fact\",null,null,null,null,\"relevance\"]"
        );
    }

    #[test]
    fn a_cursor_round_trips_and_every_decode_failure_shares_the_message() {
        let cursor = encode_search_cursor("snap-1", 2);
        let decoded = decode_search_cursor(&JsonValue::String(cursor.clone()));
        assert_eq!(decoded, Ok(("snap-1".to_owned(), 2)));

        let invalid =
            |value: JsonValue| decode_search_cursor(&value).map_err(|error| error.message);
        assert_eq!(
            invalid(JsonValue::Number(42.0)),
            Err("Invalid search cursor".to_owned())
        );
        assert_eq!(
            invalid(JsonValue::String("not-base64!!".to_owned())),
            Err("Invalid search cursor".to_owned())
        );
        assert_eq!(
            invalid(JsonValue::String("x".repeat(4097))),
            Err("Invalid search cursor".to_owned())
        );
        assert_eq!(
            invalid(JsonValue::String(base64_url_encode(
                b"{\"offset\":0}".as_ref()
            ))),
            Err("Invalid search cursor".to_owned()),
            "an absent id refuses"
        );
        assert_eq!(
            invalid(JsonValue::String(base64_url_encode(
                b"{\"id\":\"s\",\"offset\":-1}".as_ref()
            ))),
            Err("Invalid search cursor".to_owned())
        );
        assert_eq!(
            invalid(JsonValue::String(base64_url_encode(
                b"{\"id\":\"s\",\"offset\":1.5}".as_ref()
            ))),
            Err("Invalid search cursor".to_owned())
        );
    }

    #[test]
    fn the_recent_sort_puts_absent_instants_last_and_breaks_ties_on_id() {
        let mut rows = vec![
            ("b".to_owned(), Some("2026-06-02T00:00:00.000Z".to_owned())),
            ("a".to_owned(), Some("2026-06-02T00:00:00.000Z".to_owned())),
            ("c".to_owned(), None),
            ("d".to_owned(), Some("2026-06-03T00:00:00.000Z".to_owned())),
        ];
        sort_rows_recent(&mut rows);
        assert_eq!(
            rows.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            ["d", "a", "b", "c"]
        );
    }

    #[test]
    fn duplicates_are_absorbed_under_their_representative() {
        let rows = ["a", "b", "c"]
            .iter()
            .map(|id| (*id).to_owned())
            .collect::<Vec<_>>();
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        groups.insert("a".to_owned(), vec!["b".to_owned()]);
        groups.insert("c".to_owned(), vec!["missing".to_owned()]);
        let (ids, duplicates) = absorb_duplicates(&rows, &groups);
        assert_eq!(ids, ["a", "c"]);
        assert_eq!(duplicates.get("a"), Some(&vec!["b".to_owned()]));
        assert_eq!(duplicates.get("c"), Some(&vec!["missing".to_owned()]));
    }

    #[test]
    fn the_paging_loop_stops_at_the_limit_and_refuses_a_past_the_end_offset() {
        let snapshot = SearchSnapshot {
            ids: ["a", "b", "c"].iter().map(|id| (*id).to_owned()).collect(),
            duplicates: BTreeMap::new(),
        };
        assert_eq!(
            page_snapshot(&snapshot, 0, 2),
            Ok((vec!["a".to_owned(), "b".to_owned()], true))
        );
        assert_eq!(
            page_snapshot(&snapshot, 2, 2),
            Ok((vec!["c".to_owned()], false))
        );
        assert_eq!(page_snapshot(&snapshot, 3, 2), Ok((Vec::new(), false)));
        assert_eq!(
            page_snapshot(&snapshot, 4, 2).map_err(|error| error.message),
            Err("Invalid search cursor".to_owned())
        );
    }
}
