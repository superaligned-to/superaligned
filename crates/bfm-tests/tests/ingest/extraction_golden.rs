//! The extraction/judge golden lane.
//!
//! `fixtures/ingest/extraction-cases.json` is recorded from the reference
//! implementation. This lane replays it through the Rust schema:
//!
//! - the instruction and the judge's system text, byte for byte;
//! - every output case: the accepted value (null/absent folding, subject
//!   vocabulary, attribute flattening, polarity aliases, unknown-key stripping)
//!   and every refusal with zod's own issue paths and messages;
//! - the verdict cases and the fail-open sentence shape.

use bfm_service::extraction::{ExtractionOutput, extraction_instruction, parse_extraction_output};
use bfm_service::judge::{JUDGE_SYSTEM, build_judge_messages, parse_verdict};
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/extraction-cases.json");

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

#[test]
fn the_recorded_instruction_is_the_ports() {
    let fixture = fixture();
    assert_eq!(extraction_instruction(), text(&fixture, "instruction"));
}

#[test]
fn the_recorded_output_cases_replay() {
    let fixture = fixture();
    let cases = array(&fixture, "outputCases");
    assert!(!cases.is_empty());
    for case in cases {
        let name = text(case, "name");
        let input = serde_json::from_str::<Value>(&field(case, "input").to_string())
            .unwrap_or_else(|error| panic!("{name}: input: {error}"));
        let output = parse_extraction_output(&input);
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(output.is_ok(), recorded_ok, "{name}: ok");
        if recorded_ok {
            let value = output
                .unwrap_or_else(|error| panic!("{name}: {error}"))
                .to_json();
            assert_eq!(
                canonical(&value),
                canonical(field(case, "value")),
                "{name}: value"
            );
        } else {
            let issues = output.err().unwrap_or_else(|| panic!("{name}: refused"));
            let recorded = array(case, "issues");
            assert_eq!(issues.issues.len(), recorded.len(), "{name}: issue count");
            for (index, expected) in recorded.iter().enumerate() {
                assert_eq!(issues.issues[index].path, text(expected, "path"), "{name}");
                assert_eq!(
                    issues.issues[index].message,
                    text(expected, "message"),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn the_recorded_judge_text_and_verdict_cases_replay() {
    let fixture = fixture();
    let judge = field(&fixture, "judge");
    assert_eq!(JUDGE_SYSTEM, text(judge, "system"));
    for case in array(judge, "cases") {
        let name = text(case, "name");
        let input = serde_json::from_str::<Value>(&field(case, "input").to_string())
            .unwrap_or_else(|error| panic!("{name}: input: {error}"));
        let verdict = parse_verdict(&input);
        let recorded_ok = field(case, "ok").as_bool().unwrap_or(false);
        assert_eq!(verdict.is_ok(), recorded_ok, "{name}: ok");
        if recorded_ok {
            let value = verdict
                .unwrap_or_else(|error| panic!("{name}: {error}"))
                .to_json();
            assert_eq!(canonical(&value), canonical(field(case, "value")), "{name}");
        } else {
            let issues = verdict.err().unwrap_or_else(|| panic!("{name}: refused"));
            let recorded = array(case, "issues");
            assert_eq!(issues.issues[0].path, text(&recorded[0], "path"), "{name}");
            assert_eq!(
                issues.issues[0].message,
                text(&recorded[0], "message"),
                "{name}"
            );
        }
    }
}

#[test]
fn the_judge_message_shape_and_fail_open_sentence_are_the_recorded_ones() {
    let fixture = fixture();
    let notes = field(&fixture, "notes");
    assert_eq!(text(notes, "policyCall"), "judge disabled");
    // The fail-open sentence is the recorded template with the error message
    // in place; the Rust judge builds exactly this string.
    let template = text(notes, "failOpen");
    let rendered = template.replace("{error.message}", "the provider refused");
    assert_eq!(rendered, "judge unavailable: the provider refused");

    let fact = bfm_service::extraction::ExtractedFact {
        content: "Rob prefers Postgres".to_owned(),
        category: "preference".to_owned(),
        subject: None,
        confidence: None,
        entity_ref: None,
        structured_attributes: None,
        tags: None,
        when: None,
        valid_at: None,
        quote: None,
        relations: Vec::new(),
        links: Vec::new(),
    };
    let messages = build_judge_messages(&fact);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].content, JUDGE_SYSTEM);
    assert_eq!(
        messages[1].content,
        "category: preference\n\nRob prefers Postgres"
    );
}

#[test]
fn an_empty_output_serializes_as_the_schema_would() {
    let output = ExtractionOutput {
        facts: Vec::new(),
        corrections: Vec::new(),
    };
    assert_eq!(
        output.to_json().to_string(),
        r#"{"facts":[],"corrections":[]}"#
    );
}
