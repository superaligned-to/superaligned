//! The curation ledgers lane: the corrections ledger, rule proposals, the
//! recall journal and recall feedback (part of `tests/curation/*`).
//!
//! `fixtures/curation/curation-cases.json`'s `ledgers` section is recorded
//! from the running Node implementation by
//! `apps/server/scripts/generate-curation-fixture.mjs`. This lane replays:
//!
//! - corrections: the derived ids, the write outcomes (recorded, replay,
//!   occurrence append), the file bytes, the tolerant read and the
//!   text-strip-then-drop sweep and erase;
//! - rule proposals: the pure reduction over a recorded corrections list, the
//!   recorded line bytes, the append guard and the sweep/erase bodies;
//! - recall journal: prompt/context screening, newest-first reads, keyset
//!   paging, and the sweep counts and bytes;
//! - recall feedback: append/read, the erase that keeps survivors, and the
//!   whole-line sweep.

use memory_core::js_json::JsonValue;
use memory_service::correction_ledger::{
    CorrectionEvent, CorrectionRecord, CorrectionRetention, correction_id, corrections_path,
    erase_corrections_for, parse_correction_line, read_corrections,
    read_dropped_correction_appends, sweep_corrections, write_correction,
};
use memory_service::recall_feedback::{
    RecallFeedbackEntry, RecallFeedbackRetention, append_recall_feedback,
    erase_recall_feedback_for, read_recall_feedback, recall_feedback_path, sweep_recall_feedback,
};
use memory_service::recall_journal::{
    RecallInput, RecallJournalEntry, RecallParams, RecallSweepPolicy, append_recall_entry,
    decode_cursor, page_recall_journal, read_recall_journal, recall_journal_path_for,
    sweep_recall_journals, without_prompt,
};
use memory_service::rule_proposals::{
    RuleProposalBuild, append_rule_proposals, build_rule_proposals, erase_rule_proposals_for,
    read_rule_proposals, rule_proposals_path, sweep_rule_proposals,
};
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

/// One JSON value per line, each canonicalized; empty lines skipped.
fn lines_json(body: &str) -> JsonValue {
    JsonValue::Array(
        body.split('\n')
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                canonical(
                    &JsonValue::from_json_str(line.trim())
                        .unwrap_or_else(|error| panic!("{error}")),
                )
            })
            .collect(),
    )
}

fn to_json<T: serde::Serialize>(value: &T) -> JsonValue {
    let line = serde_json::to_string(value).unwrap_or_else(|error| panic!("{error}"));
    JsonValue::from_json_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

fn event_of(value: &JsonValue) -> CorrectionEvent {
    let line = value.to_json_string();
    serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

fn record_of(value: &JsonValue) -> CorrectionRecord {
    parse_correction_line(&value.to_json_string())
        .unwrap_or_else(|| panic!("the recorded line reads"))
}

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{error}"))
}

fn write_state(path: &std::path::Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap_or(std::path::Path::new(".")))
        .unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(path, body).unwrap_or_else(|error| panic!("{error}"));
}

#[tokio::test]
async fn the_recorded_correction_ledger_replays() {
    let fixture = fixture();
    let case = field(field(&fixture, "ledgers"), "corrections");
    let dir = temp_dir("memory-curation-corrections-");
    for write in array(case, "writes") {
        let event = event_of(field(write, "event"));
        assert_eq!(
            correction_id(&event),
            text(write, "id"),
            "{}",
            text(write, "name")
        );
        let outcome = write_correction(dir.path(), &event).await;
        assert!(outcome.written, "{}", text(write, "name"));
    }
    // The same event again is a replay; a later sighting appends an occurrence.
    let first = event_of(field(&array(case, "writes")[0], "event"));
    let replay = write_correction(dir.path(), &first).await;
    assert!(!replay.written);
    let mut later = first.clone();
    later.at = "2026-06-15T03:05:00.000Z".to_owned();
    let occurrence = write_correction(dir.path(), &later).await;
    assert!(!occurrence.written);

    // Key order inside these lines is the writer's literal order, which
    // differs per call site (and the fixture rules never assert object key
    // order); the records parse to the same values.
    assert_eq!(
        lines_json(&read(&corrections_path(dir.path()))),
        lines_json(text(case, "bytes")),
        "the correction lines"
    );
    let records = read_corrections(dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&JsonValue::Array(records.iter().map(to_json).collect())),
        canonical(field(case, "records")),
        "the read records"
    );
    assert_eq!(
        read_dropped_correction_appends(dir.path()).await,
        field(case, "dropped").as_f64().unwrap_or(-1.0)
    );

    // The sweep: one old line loses its text, one undateable line goes.
    let sweep_dir = temp_dir("memory-curation-corrections-sweep-");
    let now_ms =
        memory_core::temporal::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
    let day = 86_400_000.0;
    let old_line = format!(
        r#"{{"id":"cor_old","at":"{}","namespace":"main","kind":"detected","trigger":"t","targetHint":"old hint","proposal":"old proposal"}}"#,
        memory_core::iso_instant(now_ms - 40.0 * day).unwrap_or_default()
    );
    let fresh_line = format!(
        r#"{{"id":"cor_fresh","at":"{}","namespace":"main","kind":"detected","trigger":"t","targetHint":"fresh hint"}}"#,
        memory_core::iso_instant(now_ms - day).unwrap_or_default()
    );
    write_state(
        &corrections_path(sweep_dir.path()),
        &format!("{old_line}\nnot json\n{fresh_line}\n"),
    );
    let outcome = sweep_corrections(
        sweep_dir.path(),
        CorrectionRetention {
            journal_retention_days: 30.0,
            journal_max_age_days: 365.0,
        },
        now_ms,
    )
    .await;
    assert_eq!(outcome.stripped, 1);
    assert_eq!(outcome.removed, 1);
    assert_eq!(
        lines_json(&read(&corrections_path(sweep_dir.path()))),
        lines_json(text(field(case, "sweep"), "bytes"))
    );
    let erased = erase_corrections_for(sweep_dir.path(), &["mem-1".to_owned()]).await;
    assert_eq!(
        erased,
        field(field(case, "sweep"), "eraseCount")
            .as_f64()
            .unwrap_or(0.0) as u64
    );
    assert_eq!(
        lines_json(&read(&corrections_path(sweep_dir.path()))),
        lines_json(text(field(case, "sweep"), "eraseBytes"))
    );
}

#[tokio::test]
async fn the_recorded_rule_proposals_replay() {
    let fixture = fixture();
    let case = field(field(&fixture, "ledgers"), "ruleProposals");
    let corrections: Vec<CorrectionRecord> =
        array(case, "corrections").iter().map(record_of).collect();
    let now_ms = field(case, "nowMs").as_f64().unwrap_or_default();
    let built = build_rule_proposals(&RuleProposalBuild {
        corrections: &corrections,
        namespace: None,
        now_ms: Some(now_ms),
    });
    assert_eq!(
        canonical(&JsonValue::Array(built.iter().map(to_json).collect())),
        canonical(field(case, "built")),
        "the reduction"
    );

    let dir = temp_dir("memory-curation-proposals-");
    let appended = append_rule_proposals(dir.path(), &built)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        appended.len(),
        field(case, "appended").as_f64().unwrap_or(0.0) as usize
    );
    let again = append_rule_proposals(dir.path(), &built)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        again.len(),
        field(case, "appendedAgain").as_f64().unwrap_or(0.0) as usize
    );
    assert_eq!(read(&rule_proposals_path(dir.path())), text(case, "bytes"));

    let read_back = read_rule_proposals(dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&JsonValue::Array(read_back.iter().map(to_json).collect())),
        canonical(field(case, "read"))
    );

    let sweep = sweep_rule_proposals(
        dir.path(),
        memory_service::rule_proposals::RuleProposalRetention {
            journal_retention_days: 30.0,
            journal_max_age_days: 365.0,
        },
        now_ms,
    )
    .await;
    assert_eq!(
        sweep.stripped,
        field(field(case, "sweep"), "outcome")
            .get("stripped")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0) as u64
    );
    assert_eq!(
        read(&rule_proposals_path(dir.path())),
        text(field(case, "sweep"), "bytes")
    );
    let target_key = built
        .first()
        .and_then(|proposal| proposal.target_key.clone())
        .unwrap_or_else(|| "key-1".to_owned());
    let erased = erase_rule_proposals_for(dir.path(), &[target_key]).await;
    assert_eq!(
        erased,
        field(field(case, "sweep"), "erased")
            .as_f64()
            .unwrap_or(0.0) as u64
    );
    assert_eq!(
        read(&rule_proposals_path(dir.path())),
        text(field(case, "sweep"), "eraseBytes")
    );
}

fn params_of(value: &JsonValue) -> RecallParams {
    let line = value.to_json_string();
    serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

#[tokio::test]
async fn the_recorded_recall_journal_replays() {
    let fixture = fixture();
    let case = field(field(&fixture, "ledgers"), "recallJournal");
    // The screening: a credential-shaped prompt keeps its hash and loses its
    // text; the context survives.
    let screened = memory_service::recall_journal::recall_entry(&RecallInput {
        at: "2026-06-15T00:00:00.000Z".to_owned(),
        token_id: "google:abc".to_owned(),
        namespace: "main".to_owned(),
        session_key: Some("s1".to_owned()),
        context: Some("a normal context".to_owned()),
        prompt: "my key is sk-abcdefghij0123456789xy".to_owned(),
        params: params_of(field(field(case, "screenedFields"), "params")),
        seeds: Vec::new(),
        selected_ids: Vec::new(),
        walk: None,
        ranked: vec![("mem-1".to_owned(), 0.9)],
        packed_tokens: 10.0,
        truncated: false,
        latency_ms: 5.0,
        never_store: Vec::new(),
        rerank: None,
    });
    let expected = field(case, "screenedFields");
    assert!(screened.prompt.is_none());
    assert_eq!(screened.prompt_hash, text(expected, "promptHash"));
    assert_eq!(screened.context.as_deref(), Some(text(expected, "context")));
    assert_eq!(
        screened.context_hash.as_deref(),
        Some(text(expected, "contextHash"))
    );
    assert_eq!(screened.token_id, text(expected, "tokenId"));

    // The file: append the recorded rows, read newest first, page by keyset.
    let dir = temp_dir("memory-curation-recall-journal-");
    let now_ms =
        memory_core::temporal::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
    let day = 86_400_000.0;
    let params = params_of(field(field(case, "screenedFields"), "params"));
    let entry_a = RecallJournalEntry {
        at: memory_core::iso_instant(now_ms - 40.0 * day).unwrap_or_default(),
        seq: 1,
        token_id: "google:abc".to_owned(),
        namespace: "main".to_owned(),
        session_key: None,
        context: None,
        context_hash: None,
        prompt: Some("old prompt".to_owned()),
        prompt_hash: "h1".to_owned(),
        params: params.clone(),
        seeds: Vec::new(),
        selected_ids: Vec::new(),
        walk: None,
        scores: memory_core::js_json::JsonValue::Object(Vec::new()),
        packed_tokens: 1.0,
        truncated: false,
        latency_ms: 1.0,
        rerank: None,
    };
    let entry_b = RecallJournalEntry {
        at: "2026-06-15T00:00:00.000Z".to_owned(),
        seq: 2,
        token_id: "google:abc".to_owned(),
        namespace: "main".to_owned(),
        session_key: None,
        context: Some("fresh context".to_owned()),
        context_hash: Some("h2".to_owned()),
        prompt: None,
        prompt_hash: "h3".to_owned(),
        params: params.clone(),
        seeds: Vec::new(),
        selected_ids: Vec::new(),
        walk: None,
        scores: memory_core::js_json::JsonValue::Object(Vec::new()),
        packed_tokens: 1.0,
        truncated: false,
        latency_ms: 1.0,
        rerank: None,
    };
    let entry_c = RecallJournalEntry {
        at: memory_core::iso_instant(now_ms - 500.0 * day).unwrap_or_default(),
        seq: 3,
        token_id: "google:abc".to_owned(),
        namespace: "main".to_owned(),
        session_key: None,
        context: None,
        context_hash: None,
        prompt: Some("ancient prompt".to_owned()),
        prompt_hash: "h4".to_owned(),
        params: params.clone(),
        seeds: Vec::new(),
        selected_ids: Vec::new(),
        walk: None,
        scores: memory_core::js_json::JsonValue::Object(Vec::new()),
        packed_tokens: 1.0,
        truncated: false,
        latency_ms: 1.0,
        rerank: None,
    };
    for entry in [&entry_a, &entry_b, &entry_c] {
        append_recall_entry(dir.path(), entry).await;
    }
    let read_back = read_recall_journal(dir.path(), "main")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    // The recorded `read` is newest first: seq 2, seq 1, seq 3.
    let recorded_read = array(case, "read");
    assert_eq!(read_back.len(), recorded_read.len());
    assert_eq!(
        read_back
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<u64>>(),
        recorded_read
            .iter()
            .map(|entry| field(entry, "seq").as_f64().unwrap_or(0.0) as u64)
            .collect::<Vec<u64>>()
    );
    let page = page_recall_journal(&read_back, None, 1);
    assert_eq!(page.entries.len(), 1);
    let cursor = page.cursor.clone().unwrap_or_else(|| panic!("a cursor"));
    assert_eq!(cursor, text(field(case, "page"), "cursor"));
    // The recorded page is the first of three; the cursor walks to the end.
    let next = page_recall_journal(&read_back, decode_cursor(&cursor).as_ref(), 1);
    assert_eq!(next.entries.len(), 1);
    assert_eq!(next.entries[0].seq, 1);
    let last_cursor = next
        .cursor
        .clone()
        .unwrap_or_else(|| panic!("a second cursor"));
    let last = page_recall_journal(&read_back, decode_cursor(&last_cursor).as_ref(), 1);
    assert_eq!(last.entries.len(), 1);
    assert_eq!(last.entries[0].seq, 3);
    assert!(last.cursor.is_none());

    let outcomes = sweep_recall_journals(
        dir.path(),
        &RecallSweepPolicy {
            journal_retention_days: 30.0,
            recall_journal_retention_days: Some(365.0),
            namespaces: vec!["main".to_owned()],
        },
        now_ms,
    )
    .await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].stripped, 1);
    assert_eq!(outcomes[0].removed, 1);
    assert_eq!(
        lines_json(&read(&recall_journal_path_for(dir.path(), "main"))),
        lines_json(text(field(case, "sweep"), "bytes"))
    );
    let stripped = without_prompt(&entry_b);
    assert!(stripped.context.is_none());
    assert_eq!(stripped.prompt_hash, "h3");
}

#[tokio::test]
async fn the_recorded_recall_feedback_replays() {
    let fixture = fixture();
    let case = field(field(&fixture, "ledgers"), "recallFeedback");
    let dir = temp_dir("memory-curation-feedback-");
    let entries: Vec<RecallFeedbackEntry> = array(case, "entries")
        .iter()
        .map(|entry| {
            let line = entry.to_json_string();
            serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}"))
        })
        .collect();
    for entry in &entries {
        append_recall_feedback(dir.path(), entry).await;
    }
    let read_back = read_recall_feedback(dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&JsonValue::Array(read_back.iter().map(to_json).collect())),
        canonical(field(case, "read"))
    );
    let erased = erase_recall_feedback_for(dir.path(), &["mem-1".to_owned()]).await;
    assert_eq!(erased, field(case, "erased").as_f64().unwrap_or(0.0) as u64);
    assert_eq!(
        read(&recall_feedback_path(dir.path())),
        text(case, "eraseBytes")
    );

    // The whole-line sweep: the 400-day row goes, the fresh one stays.
    let sweep_dir = temp_dir("memory-curation-feedback-sweep-");
    let now_ms =
        memory_core::temporal::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
    let old = RecallFeedbackEntry {
        at: memory_core::iso_instant(now_ms - 400.0 * 86_400_000.0).unwrap_or_default(),
        ..entries[0].clone()
    };
    write_state(
        &recall_feedback_path(sweep_dir.path()),
        &format!(
            "{}\n{}\n",
            serde_json::to_string(&old).unwrap_or_default(),
            serde_json::to_string(&entries[1]).unwrap_or_default()
        ),
    );
    let sweep = sweep_recall_feedback(
        sweep_dir.path(),
        RecallFeedbackRetention {
            recall_journal_retention_days: Some(365.0),
        },
        now_ms,
    )
    .await;
    assert_eq!(
        sweep.removed,
        field(field(case, "sweep"), "outcome")
            .get("removed")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0) as u64
    );
    assert_eq!(
        read(&recall_feedback_path(sweep_dir.path())),
        text(field(case, "sweep"), "bytes")
    );
}
