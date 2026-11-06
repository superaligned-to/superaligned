//! The digest's unit vectors: the Node suite re-expressed in Rust.
//!
//! The Node tests build their `DigestInput` from the real read models
//! (`buildChanges`, the journal constructors, `correctionId`); here the same
//! shapes are built directly, because those read models are not available to
//! this crate. What these tests pin is the digest's own contract: the window
//! arithmetic, the caps, the redaction rules and the section shapes.

use super::*;
use crate::types::{MemoryCategory, MemoryFrontmatter};

const NOW: &str = "2026-06-10T00:00:00.000Z";
const FROM: &str = "2026-06-03T00:00:00.000Z";
const TO: &str = "2026-06-09T23:59:59.999Z";

fn memory(id: &str, over: &[(&str, JsonValue)]) -> MemoryFile {
    let mut frontmatter = MemoryFrontmatter::new(
        id,
        MemoryCategory::Fact,
        "2026-06-04T00:00:00.000Z",
        "2026-06-04T00:00:00.000Z",
        "test",
        "alpha",
    );
    for (key, value) in over {
        frontmatter.set(*key, value.clone());
    }
    MemoryFile {
        locator: format!("{id}.md"),
        frontmatter,
        content: format!("the body of {id}"),
    }
}

fn changes(with_text: bool) -> DigestChanges {
    let mut hint = JsonValue::Object(Vec::new());
    hint.object_insert("id", JsonValue::String("chg-1".to_owned()));
    hint.object_insert("kind", JsonValue::String("superseded".to_owned()));
    hint.object_insert("hint", JsonValue::String("the release deadline".to_owned()));
    hint.object_insert("reason", JsonValue::String("explicit-wrong".to_owned()));
    let mut coverage = JsonValue::Object(Vec::new());
    coverage.object_insert("ledgerHints", JsonValue::String("admin".to_owned()));
    coverage.object_insert("sample", JsonValue::Number(20.0));
    let mut totals = JsonValue::Object(Vec::new());
    totals.object_insert("superseded", JsonValue::Number(1.0));
    DigestChanges {
        window: DigestWindow {
            from: FROM.to_owned(),
            to: TO.to_owned(),
        },
        total: if with_text { 1 } else { 25 },
        totals,
        changes: vec![hint],
        limit: DIGEST_CHANGE_SAMPLE,
        coverage,
    }
}

fn correction(id: &str, over: Vec<(&str, JsonValue)>) -> CorrectionRecord {
    let mut record = CorrectionRecord {
        id: id.to_owned(),
        at: "2026-06-07T00:00:00.000Z".to_owned(),
        namespace: "alpha".to_owned(),
        kind: "applied".to_owned(),
        token_id: Some("tok-a".to_owned()),
        polarity: Some("update".to_owned()),
        superseded_id: Some("mem-old00001".to_owned()),
        successor_id: Some("mem-new00002".to_owned()),
        target_hint: Some("the release deadline".to_owned()),
        proposal: None,
        reason: None,
    };
    for (key, value) in over {
        match key {
            "kind" => record.kind = value.as_str().unwrap_or_default().to_owned(),
            "at" => record.at = value.as_str().unwrap_or_default().to_owned(),
            "tokenId" => record.token_id = value.as_str().map(str::to_owned),
            "supersededId" => record.superseded_id = value.as_str().map(str::to_owned),
            "targetHint" => record.target_hint = value.as_str().map(str::to_owned),
            "proposal" => record.proposal = value.as_str().map(str::to_owned),
            "reason" => record.reason = value.as_str().map(str::to_owned),
            _ => {}
        }
    }
    record
}

fn input(over: impl FnOnce(&mut DigestInput)) -> DigestInput {
    let mut input = DigestInput {
        principal: DigestPrincipal {
            token_id: "tok-a".to_owned(),
            admin: false,
        },
        namespaces: vec!["alpha".to_owned()],
        namespace: None,
        window: DigestWindow {
            from: FROM.to_owned(),
            to: TO.to_owned(),
        },
        memories: Vec::new(),
        changes: changes(false),
        corrections: Vec::new(),
        proposals: Vec::new(),
        feedback: Vec::new(),
        journal: Vec::new(),
        dropped_appends: 0,
        ledger_dropped_appends: DigestLedgerDroppedAppends::default(),
        text_allowed: false,
    };
    over(&mut input);
    input
}

fn build(input: &DigestInput) -> JsonValue {
    match build_digest(input) {
        Ok(value) => value,
        Err(error) => panic!("{error}"),
    }
}

fn at<'a>(value: &'a JsonValue, path: &str) -> &'a JsonValue {
    match value.as_object().and_then(|entries| {
        entries
            .iter()
            .find(|(key, _)| key == path)
            .map(|(_, value)| value)
    }) {
        Some(value) => value,
        None => panic!("{path} is missing"),
    }
}

fn number(value: &JsonValue) -> f64 {
    match value.as_f64() {
        Some(number) => number,
        None => panic!("expected a number, got {value}"),
    }
}

#[test]
fn the_window_defaults_to_seven_days_ending_now_and_includes_both_ends() {
    let now = crate::temporal::parse_instant(NOW).unwrap_or(0.0);
    let bounds = match digest_window(now, None, None) {
        Ok(bounds) => bounds,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(bounds.to, NOW);
    assert_eq!(bounds.from, "2026-06-03T00:00:00.000Z");
    assert_eq!(bounds.to_ms - bounds.from_ms, DIGEST_DEFAULT_WINDOW_MS);

    let explicit = match digest_window(
        now,
        Some("2026-06-04T00:00:00.000Z"),
        Some("2026-06-05T00:00:00.000Z"),
    ) {
        Ok(bounds) => bounds,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(explicit.from, "2026-06-04T00:00:00.000Z");
    assert_eq!(explicit.to, "2026-06-05T00:00:00.000Z");
}

#[test]
fn a_reversed_window_and_a_malformed_stamp_refuse_with_the_recorded_messages() {
    let now = crate::temporal::parse_instant(NOW).unwrap_or(0.0);
    assert_eq!(
        digest_window(
            now,
            Some("2026-06-06T00:00:00.000Z"),
            Some("2026-06-05T00:00:00.000Z")
        )
        .map_err(|error| error.message),
        Err("since must not be after until".to_owned())
    );
    assert_eq!(
        digest_window(now, Some("yesterday"), None).map_err(|error| error.message),
        Err("since takes an ISO instant".to_owned())
    );
    assert_eq!(
        digest_window(now, None, Some("")).map_err(|error| error.message),
        Err("until takes an ISO instant".to_owned())
    );
    assert_eq!(
        digest_window(f64::NAN, None, None).map_err(|error| error.message),
        Err("now takes an ISO instant".to_owned())
    );
}

#[test]
fn the_baseline_is_the_equal_length_stretch_before_the_window() {
    let now = crate::temporal::parse_instant(NOW).unwrap_or(0.0);
    let bounds = match digest_window(now, None, None) {
        Ok(bounds) => bounds,
        Err(error) => panic!("{error}"),
    };
    let baseline = match digest_baseline(bounds.from_ms, bounds.to_ms) {
        Ok(baseline) => baseline,
        Err(error) => panic!("{error}"),
    };
    assert_eq!(baseline.to, bounds.from);
    assert_eq!(baseline.from, "2026-05-27T00:00:00.000Z");
}

#[test]
fn a_scoped_caller_selects_no_text_and_a_running_admin_selects_the_records() {
    let scoped = input(|input| {
        input.corrections = vec![correction("cor-1", Vec::new())];
    });
    assert!(
        digest_text_exposures(&scoped)
            .unwrap_or_default()
            .is_empty(),
        "a scoped caller never sees text"
    );

    let admin = input(|input| {
        input.principal.admin = true;
        input.corrections = vec![
            correction("cor-1", Vec::new()),
            // Out of window.
            correction(
                "cor-2",
                vec![(
                    "at",
                    JsonValue::String("2026-05-01T00:00:00.000Z".to_owned()),
                )],
            ),
            // No text to expose: neither a hint nor a proposal.
            correction("cor-3", vec![("targetHint", JsonValue::Null)]),
        ];
        input.proposals = vec![RuleProposal {
            id: "rul-1".to_owned(),
            at: "2026-06-08T00:00:00.000Z".to_owned(),
            namespace: "alpha".to_owned(),
            occurrence_count: 3,
            target_key: Some("release\u{0}deadline".to_owned()),
            target_hint: Some("the release deadline".to_owned()),
            suggested_rule: Some("When the release deadline, prefer: Friday".to_owned()),
        }];
    });
    let exposures = digest_text_exposures(&admin).unwrap_or_default();
    assert_eq!(
        exposures,
        [
            DigestTextExposure {
                id: "cor-1".to_owned(),
                owner: Some("tok-a".to_owned())
            },
            DigestTextExposure {
                id: "rul-1".to_owned(),
                owner: None
            }
        ]
    );
}

#[test]
fn the_sections_count_cap_and_order_as_recorded() {
    let admin_input = input(|input| {
        input.principal.admin = true;
        input.text_allowed = true;
        let mut memories = Vec::new();
        for index in 0..25 {
            memories.push(memory(
                &format!("mem-{index:02}"),
                &[
                    ("category", JsonValue::String("fact".to_owned())),
                    (
                        "recurrence",
                        JsonValue::from_json_str(&format!(
                            "{{\"count\":{}, \"firstSeen\":\"2026-06-01T00:00:00.000Z\", \"lastSeen\":\"2026-06-0{}T00:00:00.000Z\"}}",
                            index + 1,
                            (index % 9) + 1
                        ))
                        .unwrap_or(JsonValue::Null),
                    ),
                ],
            ));
        }
        // One fresh memory inside the window, one outside.
        input.memories = memories;
        input.corrections = vec![
            correction("cor-1", Vec::new()),
            correction(
                "cor-2",
                vec![("kind", JsonValue::String("unresolved".to_owned()))],
            ),
        ];
    });
    let response = build(&admin_input);

    let recurrence = at(&response, "recurrence");
    assert_eq!(
        at(recurrence, "population").as_str(),
        Some(RECURRENCE_POPULATION)
    );
    assert_eq!(at(recurrence, "lifetime").as_bool(), Some(true));
    let items = at(recurrence, "items").as_array().unwrap_or_default();
    assert_eq!(items.len(), DIGEST_ITEM_CAP, "the section caps at 20");
    let first = number(at(&items[0], "count"));
    assert_eq!(first, 25.0, "the strongest recurrence sorts first");

    let corrections = at(&response, "corrections");
    assert_eq!(number(at(corrections, "detected")), 0.0);
    assert_eq!(number(at(corrections, "applied")), 1.0);
    assert_eq!(number(at(corrections, "unresolved")), 1.0);
    assert_eq!(number(at(corrections, "total")), 2.0);
    let correction_items = at(corrections, "items").as_array().unwrap_or_default();
    assert_eq!(correction_items.len(), 2);
    assert_eq!(
        at(&correction_items[0], "owned").as_bool(),
        Some(true),
        "the first two carry tok-a"
    );
    assert!(at(&correction_items[0], "hint").as_str().is_some());

    let fresh = at(&response, "newMemories");
    assert_eq!(
        number(at(fresh, "total")),
        25.0,
        "every memory's created stamp is inside the window"
    );
    let by_subject = at(fresh, "bySubject").as_array().unwrap_or_default();
    assert_eq!(by_subject.len(), 4, "user, agent, world, unknown");
    assert_eq!(number(at(&by_subject[3], "count")), 25.0, "all unknown");
    let fill = at(fresh, "subjectFillRate");
    assert_eq!(number(at(fill, "withSubject")), 0.0);
    assert_eq!(number(at(fill, "pct")), 0.0);
}

#[test]
fn a_gate_refusal_redacts_every_text_field_including_for_an_admin() {
    let admin_input = input(|input| {
        input.principal.admin = true;
        input.text_allowed = false;
        input.changes = changes(false);
        input.corrections = vec![correction("cor-1", Vec::new())];
    });
    let response = build(&admin_input);

    assert_eq!(
        at(&response, "scope")
            .get("text")
            .and_then(JsonValue::as_str),
        Some("redacted")
    );
    let sample = at(at(&response, "changes"), "sample")
        .as_array()
        .unwrap_or_default();
    assert!(sample[0].get("hint").is_none(), "hints were stripped");
    assert!(sample[0].get("reason").is_none());
    assert_eq!(
        at(at(&response, "changes"), "coverage")
            .get("ledgerHints")
            .and_then(JsonValue::as_str),
        Some("redacted")
    );
    let items = at(at(&response, "corrections"), "items")
        .as_array()
        .unwrap_or_default();
    assert!(
        items[0].get("hint").is_none(),
        "a refusal redacts the ledger too"
    );
    assert_eq!(
        at(&response, "coverage")
            .get("changes")
            .and_then(|changes| changes.get("ledgerHints"))
            .and_then(JsonValue::as_str),
        Some("redacted"),
        "coverage mirrors the redaction"
    );
}

#[test]
fn the_refusals_are_the_reason_enumeration_in_its_recorded_order_with_counts() {
    let journal_input = input(|input| {
        input.journal = vec![
            JournalEntry::new("2026-06-04T00:00:00.000Z", "persist").with_verdict("credential"),
            JournalEntry::new("2026-06-04T00:00:01.000Z", "persist").with_verdict("duplicate"),
            JournalEntry::new("2026-06-04T00:00:02.000Z", "persist").with_verdict("duplicate"),
            JournalEntry::new("2026-06-04T00:00:03.000Z", "buffer").with_verdict("deduped"),
            JournalEntry::new("2026-06-04T00:00:04.000Z", "observed"),
            JournalEntry::new("2026-06-04T00:00:05.000Z", "extraction").with_facts(2.0),
        ];
    });
    let response = build(&journal_input);
    let refusals = at(&response, "refusals").as_array().unwrap_or_default();
    assert_eq!(
        refusals
            .iter()
            .map(|entry| at(entry, "reason").as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>(),
        ["credential", "duplicate"]
    );
    assert_eq!(number(at(&refusals[0], "count")), 1.0);
    assert_eq!(number(at(&refusals[1], "count")), 2.0);
    assert_eq!(number(at(&response, "refusalsTotal")), 3.0);
    assert_eq!(number(at(&response, "bufferDedupes")), 1.0);

    let ingest = at(&response, "ingest");
    assert_eq!(number(at(ingest, "observations")), 1.0);
    assert_eq!(number(at(ingest, "factsProduced")), 2.0);
    assert_eq!(number(at(ingest, "yieldPct")), 0.0);
    assert_eq!(
        number(at(ingest, "baselineObservations")),
        0.0,
        "the baseline abuts the window"
    );
}

#[test]
fn the_feedback_section_counts_in_scope_memories_and_their_verdicts() {
    let feedback_input = input(|input| {
        input.memories = vec![memory("mem-1", &[])];
        input.feedback = vec![
            recall_feedback::RecallFeedbackEntry {
                at: "2026-06-07T00:00:00.000Z".to_owned(),
                namespace: "alpha".to_owned(),
                memory_ids: vec!["mem-1".to_owned()],
                verdict: recall_feedback::RecallVerdict::Used,
            },
            recall_feedback::RecallFeedbackEntry {
                at: "2026-06-07T00:00:00.000Z".to_owned(),
                namespace: "alpha".to_owned(),
                memory_ids: vec!["mem-missing".to_owned()],
                verdict: recall_feedback::RecallVerdict::Wrong,
            },
        ];
    });
    let response = build(&feedback_input);
    let feedback = at(&response, "feedback");
    assert_eq!(number(at(feedback, "used")), 1.0);
    assert_eq!(number(at(feedback, "wrong")), 0.0);
    assert_eq!(
        number(at(feedback, "records")),
        1.0,
        "the out-of-scope line is not a record"
    );
    assert_eq!(number(at(feedback, "memories")), 1.0);
}

#[test]
fn the_namespace_defaults_to_the_first_of_the_scope_and_the_scoped_reduction_is_narrow() {
    let response = build(&input(|input| {
        input.namespaces = vec!["alpha".to_owned(), "beta".to_owned()];
        input.memories = vec![
            memory("mem-alpha", &[]),
            memory(
                "mem-beta",
                &[("namespace", JsonValue::String("beta".to_owned()))],
            ),
        ];
    }));
    assert_eq!(
        at(&response, "namespace").as_str(),
        Some("alpha"),
        "absent, it names the first namespace in the scope"
    );
    assert_eq!(
        at(&response, "namespaces")
            .as_array()
            .map(<[JsonValue]>::len),
        Some(2)
    );
    assert_eq!(
        number(at(at(&response, "newMemories"), "total")),
        2.0,
        "both namespaces are in the read scope"
    );

    let narrowed = build(&input(|input| {
        input.namespaces = vec!["alpha".to_owned(), "beta".to_owned()];
        input.namespace = Some("beta".to_owned());
        input.memories = vec![
            memory("mem-alpha", &[]),
            memory(
                "mem-beta",
                &[("namespace", JsonValue::String("beta".to_owned()))],
            ),
        ];
    }));
    assert_eq!(at(&narrowed, "namespace").as_str(), Some("beta"));
    assert_eq!(number(at(at(&narrowed, "newMemories"), "total")), 1.0);
}

#[test]
fn the_coverage_block_carries_the_recorded_flags_and_the_ledger_losses() {
    let response = build(&input(|input| {
        input.ledger_dropped_appends = DigestLedgerDroppedAppends {
            corrections: 1,
            proposals: 2,
            feedback: 3,
        };
    }));
    let coverage = at(&response, "coverage");
    assert_eq!(at(coverage, "journalWindowBounded").as_bool(), Some(false));
    assert_eq!(at(coverage, "expiredLinesExcluded").as_bool(), Some(true));
    assert_eq!(at(coverage, "purgedMemoriesExcluded").as_bool(), Some(true));
    assert_eq!(
        at(coverage, "historicalRecordsReadAsNew").as_bool(),
        Some(true)
    );
    assert_eq!(
        at(coverage, "recurrenceStartsAtDeploy").as_bool(),
        Some(true)
    );
    let dropped = at(coverage, "ledgerDroppedAppends");
    assert_eq!(number(at(dropped, "corrections")), 1.0);
    assert_eq!(number(at(dropped, "proposals")), 2.0);
    assert_eq!(number(at(dropped, "feedback")), 3.0);
    let baseline = at(coverage, "baseline");
    assert_eq!(
        at(baseline, "to").as_str(),
        at(&response, "window")
            .get("from")
            .and_then(JsonValue::as_str),
        "the baseline abuts the window"
    );
}

#[test]
fn the_response_serialises_with_the_documented_section_order() {
    let response = build(&input(|_| {}));
    let keys: Vec<&str> = match &response {
        JsonValue::Object(entries) => entries.iter().map(|(key, _)| key.as_str()).collect(),
        other => panic!("not an object: {other}"),
    };
    assert_eq!(
        keys,
        [
            "namespace",
            "namespaces",
            "window",
            "scope",
            "newMemories",
            "changes",
            "recurrence",
            "corrections",
            "proposals",
            "feedback",
            "bufferDedupes",
            "refusals",
            "refusalsTotal",
            "ingest",
            "coverage"
        ]
    );
}

#[test]
fn a_window_the_caller_cannot_parse_is_the_one_failure() {
    let bad = input(|input| {
        input.window = DigestWindow {
            from: "yesterday".to_owned(),
            to: TO.to_owned(),
        };
    });
    assert_eq!(
        build_digest(&bad).map_err(|error| error.message),
        Err("since must not be after until".to_owned())
    );
}
