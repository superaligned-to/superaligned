//! The costs golden lane.
//!
//! `fixtures/ingest/costs-cases.json` is recorded from the reference implementation. This lane
//! replays it:
//!
//! - the rate-card table and every `normalizeUsage`/`priceAttempt`/
//!   `withApiEquivalent` verdict;
//! - the `usd` round trips;
//! - the ledger: a Rust begin/finish pair writes the same two lines the Node
//!   recorder wrote (id and timestamps normalized).

#![recursion_limit = "256"]

use bfm_service::costs::catalog::rate_cards;
use bfm_service::costs::ledger::{
    AttemptFields, AttemptResult, begin_attempt_with_context, finish_attempt, tracking_started,
};
use bfm_service::costs::pricing::{normalize_usage, price_attempt, usd, with_api_equivalent};
use bfm_service::costs::{
    AttemptKind, AttemptProvider, AttemptStatus, CostContext, TokenCounts, UsageAttempt, Wire,
};
use bfm_tests::temp_dir;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/costs-cases.json");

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

/// Key order is not part of the contract: canonicalize before comparing.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        Value::Object(entries) => {
            let mut sorted: Vec<(String, Value)> = entries
                .iter()
                .map(|(key, value)| (key.clone(), canonical(value)))
                .collect();
            sorted.sort_by(|left, right| left.0.cmp(&right.0));
            Value::Object(sorted.into_iter().collect())
        }
        other => other.clone(),
    }
}

fn to_json(value: &impl Wire) -> Value {
    // The service owns the serde boundary; the lane only names the trait.
    value.to_json()
}

fn attempt_of(value: &Value) -> UsageAttempt {
    UsageAttempt::from_value(value).unwrap_or_else(|error| panic!("{error}"))
}

/// `{id, at}` normalized to placeholders for shape comparison.
fn normalize_identity(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(normalize_identity).collect()),
        Value::Object(entries) => Value::Object(
            entries
                .iter()
                .map(|(key, value)| {
                    let normalized = match (key.as_str(), value) {
                        ("id", Value::String(_)) => Value::String("<volatile:id>".to_owned()),
                        ("at", Value::String(_)) | ("createdAt", Value::String(_)) => {
                            Value::String("<volatile:timestamp>".to_owned())
                        }
                        ("voidedAt", Value::String(_)) => {
                            Value::String("<volatile:timestamp>".to_owned())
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
    let recorded = Value::Array(array(&fixture, "cards").to_vec());
    let ours = Value::Array(rate_cards().iter().map(to_json).collect());
    assert_eq!(canonical(&ours), canonical(&recorded));
}

#[test]
fn the_recorded_normalize_usage_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "normalizeUsage") {
        let name = text(case, "name");
        let raw = match field(case, "raw") {
            Value::Null => None,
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
            (None, None) | (None, Some(Value::Null)) => {}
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
            Value::Null => Some(None),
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
}

#[tokio::test]
async fn the_ledger_writes_the_recorded_line_shape() {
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
                serde_json::from_str::<Value>(r#"{"prompt_tokens":10,"completion_tokens":4}"#)
                    .unwrap_or_else(|error| panic!("{error}")),
            ),
            ..AttemptResult::default()
        },
    )
    .await
    .unwrap_or_else(|error| panic!("{error}"));

    // The recorded shape: the Node line and the Rust line agree once the
    // id/timestamps are normalized. (Key order is the ledger's own and not
    // asserted; the Node reader parses by key.)
    let recorded_lines = array(field(&fixture, "ledger"), "lines");
    // `lines[1]` is the recorded finish of the same begin/finish shape this
    // test performs (lines[2] is the recorder's failure-leg finish).
    let recorded_finished = serde_json::from_str::<Value>(
        recorded_lines
            .get(1)
            .and_then(Value::as_str)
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
