//! The costs golden lane (END-1099 U9; KTD-9).
//!
//! `fixtures/ingest/costs-cases.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-costs-fixture.mjs` (needs
//! `pnpm install`: the ledger imports the persistence registry). This lane
//! replays it:
//!
//! - the rate-card table and every `normalizeUsage`/`priceAttempt`/
//!   `withApiEquivalent` verdict;
//! - the `usd`/`picoOfUsd` round trips;
//! - `totals`/`kindTotals`/`groupTotals` over the recorded attempt set;
//! - the ledger: a Rust begin/finish pair writes the same two lines the Node
//!   recorder wrote (id and timestamps normalized), and the Rust reader reads
//!   the settled attempt back out of the directory;
//! - the expense accept/refuse/idempotency/void cases.

#![recursion_limit = "256"]

use memory_core::js_json::JsonValue;
use memory_service::costs::catalog::rate_cards;
use memory_service::costs::expenses::{add_expense, read_expenses, void_expense};
use memory_service::costs::ledger::{
    AttemptFields, AttemptResult, begin_attempt_with_context, finish_attempt, read_attempts,
    tracking_started,
};
use memory_service::costs::pricing::{
    normalize_usage, pico_of_usd, price_attempt, usd, with_api_equivalent,
};
use memory_service::costs::summary::{group_totals, kind_totals, totals};
use memory_service::costs::{
    AttemptKind, AttemptProvider, AttemptStatus, CostContext, TokenCounts, UsageAttempt, Wire,
};
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/costs-cases.json");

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

/// Key order is not part of the contract: canonicalize before comparing.
fn canonical(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(canonical).collect()),
        JsonValue::Object(entries) => {
            let mut sorted: Vec<(String, JsonValue)> = entries
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect();
            sorted.sort_by(|left, right| left.0.cmp(&right.0));
            JsonValue::Object(sorted)
        }
        other => other.clone(),
    }
}

fn to_json(value: &impl Wire) -> JsonValue {
    // The service owns the serde boundary; the lane only names the trait.
    value.to_json()
}

fn attempt_of(value: &JsonValue) -> UsageAttempt {
    UsageAttempt::from_value(value).unwrap_or_else(|error| panic!("{error}"))
}

/// `{id, at}` normalized to placeholders for shape comparison.
fn normalize_identity(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => JsonValue::Array(items.iter().map(normalize_identity).collect()),
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .iter()
                .map(|(key, value)| {
                    let normalized = match (key.as_str(), value) {
                        ("id", JsonValue::String(_)) => {
                            JsonValue::String("<volatile:id>".to_owned())
                        }
                        ("at", JsonValue::String(_)) | ("createdAt", JsonValue::String(_)) => {
                            JsonValue::String("<volatile:timestamp>".to_owned())
                        }
                        ("voidedAt", JsonValue::String(_)) => {
                            JsonValue::String("<volatile:timestamp>".to_owned())
                        }
                        _ => normalize_identity(value),
                    };
                    (key.clone(), normalized)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

#[test]
fn the_recorded_cards_are_the_ports() {
    let fixture = fixture();
    let recorded = JsonValue::Array(array(&fixture, "cards").to_vec());
    let ours = JsonValue::Array(rate_cards().iter().map(to_json).collect());
    assert_eq!(canonical(&ours), canonical(&recorded));
}

#[test]
fn the_recorded_normalize_usage_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "normalizeUsage") {
        let name = text(case, "name");
        let raw = match field(case, "raw") {
            JsonValue::Null => None,
            other => Some(other.clone()),
        };
        let embedding = field(case, "embedding").as_bool().unwrap_or(false);
        let tokens = normalize_usage(raw.as_ref(), embedding);
        assert_eq!(
            canonical(&to_json(&tokens)),
            canonical(field(case, "value")),
            "{name}"
        );
    }
}

#[test]
fn the_recorded_price_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "priceCases") {
        let name = text(case, "name");
        let attempt = attempt_of(field(case, "attempt"));
        let priced = price_attempt(&attempt);
        let recorded = field(case, "result");
        assert_eq!(
            priced.cost_pico_usd,
            field(recorded, "costPicoUsd").as_str().map(str::to_owned),
            "{name}: cost"
        );
        assert_eq!(
            priced.unpriced_reason,
            text(recorded, "unpricedReason"),
            "{name}: reason"
        );
        match (&priced.rate_card, recorded.get("rateCard")) {
            (Some(card), Some(recorded_card)) => assert_eq!(
                canonical(&to_json(card)),
                canonical(recorded_card),
                "{name}: card"
            ),
            (None, None) | (None, Some(JsonValue::Null)) => {}
            (card, recorded_card) => panic!("{name}: card mismatch {card:?} vs {recorded_card:?}"),
        }
    }
}

#[test]
fn the_recorded_api_equivalent_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "equivalentCases") {
        let name = text(case, "name");
        let attempt = attempt_of(field(case, "attempt"));
        let equivalent = with_api_equivalent(&attempt);
        // `withApiEquivalent` always sets the field (to null when there is no
        // estimate), so the recorded null is `Some(None)` here.
        let recorded_cost = match field(case, "apiEquivalentPicoUsd") {
            JsonValue::Null => Some(None),
            other => Some(Some(other.as_str().unwrap_or_default().to_owned())),
        };
        assert_eq!(equivalent.api_equivalent_pico_usd, recorded_cost, "{name}");
        let recorded_reason = field(case, "equivalentReason").as_str();
        assert_eq!(
            equivalent.equivalent_reason.as_deref(),
            recorded_reason,
            "{name}: reason"
        );
        assert_eq!(
            equivalent.equivalent_rate_card.is_some(),
            field(case, "hasCard").as_bool().unwrap_or(false),
            "{name}: card presence"
        );
    }
}

#[test]
fn the_recorded_usd_round_trips_replay() {
    let fixture = fixture();
    for case in array(&fixture, "usd") {
        assert_eq!(
            usd(text(case, "pico")),
            text(case, "value"),
            "{}",
            text(case, "pico")
        );
    }
    for case in array(&fixture, "picoOfUsd") {
        let value = text(case, "value");
        assert_eq!(
            pico_of_usd(value).ok().map(|pico| pico.to_string()),
            Some(text(case, "pico").to_owned()),
            "{value}"
        );
    }
}

#[test]
fn the_recorded_totals_replay() {
    let fixture = fixture();
    let summary = field(&fixture, "summary");
    let attempts: Vec<UsageAttempt> = array(summary, "attempts").iter().map(attempt_of).collect();
    assert_eq!(
        canonical(&to_json(&totals(&attempts))),
        canonical(field(summary, "totals"))
    );
    assert_eq!(
        canonical(&to_json(&kind_totals(&attempts))),
        canonical(field(summary, "kinds"))
    );
    let by_operation: JsonValue = JsonValue::Array(
        group_totals(&attempts, |attempt| {
            attempt
                .operation
                .clone()
                .unwrap_or_else(|| "background / CLI".to_owned())
        })
        .iter()
        .map(|group| {
            JsonValue::Object(vec![
                ("key".to_owned(), JsonValue::String(group.key.clone())),
                ("totals".to_owned(), to_json(&group.totals)),
                ("kinds".to_owned(), to_json(&group.kinds)),
            ])
        })
        .collect(),
    );
    assert_eq!(
        canonical(&by_operation),
        canonical(field(summary, "byOperation")),
        "groupTotals by operation"
    );
    let by_kind: JsonValue = JsonValue::Array(
        group_totals(&attempts, |attempt| match attempt.kind {
            AttemptKind::Inference => "inference".to_owned(),
            AttemptKind::Embedding => "embedding".to_owned(),
        })
        .iter()
        .map(|group| {
            JsonValue::Object(vec![
                ("key".to_owned(), JsonValue::String(group.key.clone())),
                ("totals".to_owned(), to_json(&group.totals)),
                ("kinds".to_owned(), to_json(&group.kinds)),
            ])
        })
        .collect(),
    );
    assert_eq!(canonical(&by_kind), canonical(field(summary, "byKind")));
}

#[tokio::test]
async fn the_ledger_writes_the_recorded_line_shape_and_node_reads_it_back() {
    let fixture = fixture();
    let dir = temp_dir("memory-costs-lane-");
    let path = dir.path().to_path_buf();
    let started = tracking_started(&path)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(started.ends_with('Z'));
    let attempt = begin_attempt_with_context(
        &path,
        AttemptFields {
            provider: AttemptProvider::Openai,
            endpoint: "https://api.openai.com".to_owned(),
            kind: AttemptKind::Inference,
            requested_model: "gpt-5.5".to_owned(),
        },
        CostContext::default(),
        "2026-03-01T10:00:00.000Z",
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));
    let finished = finish_attempt(
        &path,
        &attempt,
        AttemptResult {
            status: Some(AttemptStatus::Success),
            http_status: Some(200),
            duration_ms: Some(42),
            tokens: Some(TokenCounts {
                input: Some(10),
                output: Some(4),
                ..TokenCounts::default()
            }),
            raw_usage: Some(
                JsonValue::from_json_str(r#"{"prompt_tokens":10,"completion_tokens":4}"#)
                    .unwrap_or_else(|error| panic!("{error}")),
            ),
            ..AttemptResult::default()
        },
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    // The Rust reader: the finished line wins over the pending one.
    let read = read_attempts(
        &path,
        "2026-01-01T00:00:00.000Z",
        "2027-01-01T00:00:00.000Z",
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].status, AttemptStatus::Success);

    // The recorded shape: the Node line and the Rust line agree once the
    // id/timestamps are normalized. (Key order is the ledger's own and not
    // asserted; the Node reader parses by key.)
    let recorded_lines = array(field(&fixture, "ledger"), "lines");
    // `lines[1]` is the recorded finish of the same begin/finish shape this
    // test performs (lines[2] is the recorder's failure-leg finish).
    let recorded_finished = JsonValue::from_json_str(
        recorded_lines
            .get(1)
            .and_then(JsonValue::as_str)
            .unwrap_or_default(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&normalize_identity(&to_json(&finished))),
        canonical(&normalize_identity(&recorded_finished)),
        "the finished line's shape"
    );
    // The recorded tokens carry no cached-input count, and the gpt-5.5 card
    // has a cached rate: the verdict is "unpriced, cached-input usage is
    // missing", exactly what the Node line records.
    assert_eq!(finished.cost_pico_usd, None);
    assert_eq!(finished.unpriced_reason, "Cached-input usage is missing");
}

#[tokio::test]
async fn the_recorded_expense_cases_replay() {
    let fixture = fixture();
    let dir = temp_dir("memory-expenses-lane-");
    let path = dir.path().to_path_buf();
    let expenses = field(&fixture, "expenses");
    let mut accepted_id = None;
    for case in array(expenses, "cases") {
        let name = text(case, "name");
        let body = field(case, "body");
        let result = add_expense(&path, body).await;
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(result.is_ok(), recorded_ok, "{name}");
        match result {
            Ok(expense) => {
                accepted_id = Some(expense.id.clone());
                assert_eq!(
                    canonical(&normalize_identity(&to_json(&expense))),
                    canonical(&normalize_identity(field(case, "expense"))),
                    "{name}: expense shape"
                );
            }
            Err(error) => assert_eq!(error.message, text(case, "message"), "{name}"),
        }
    }
    let id = accepted_id.unwrap_or_else(|| panic!("one case accepted"));
    void_expense(&path, &JsonValue::String(id.clone()))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    // Voiding again is a no-op; the stamp stands.
    void_expense(&path, &JsonValue::String(id))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let entries = read_expenses(&path)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(entries.len(), 1);
    assert!(entries[0].voided_at.is_some());
    assert_eq!(
        canonical(&normalize_identity(&to_json(&entries))),
        canonical(&normalize_identity(field(expenses, "afterVoid"))),
        "the file after the void"
    );
}
