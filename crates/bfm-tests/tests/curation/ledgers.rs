//! The curation ledgers lane: the corrections ledger, the
//! recall log and recall feedback (part of `tests/curation/*`).
//!
//! `fixtures/curation/curation-cases.json`'s `ledgers` section is recorded
//! from the reference implementation. This lane replays:
//!
//! - corrections: the derived ids, the write outcomes (recorded and replay),
//!   the file bytes, the tolerant read and the text-strip-then-drop sweep and
//!   erase;
//! - recall log: prompt/context screening, newest-first reads, keyset
//!   paging, and the sweep counts and bytes;
//! - recall feedback: append/read, the erase that keeps survivors, and the
//!   whole-line sweep.

#![recursion_limit = "256"]

use bfm_engine::service::correction::ledger::{
    CorrectionEvent, CorrectionRetention, CorrectionSnapshot, correction_id, corrections_path,
    erase_corrections, read_corrections, sweep_corrections, try_write_correction,
};
use bfm_engine::service::recall::feedback::{
    RecallFeedbackEntry, RecallFeedbackRetention, append_recall_feedback,
    erase_recall_feedback_for, read_recall_feedback, recall_feedback_path, sweep_recall_feedback,
};
use bfm_engine::service::recall::log::{
    RecallInput, RecallLogEntry, RecallParams, RecallSweepPolicy, append_recall_entry,
    decode_cursor, page_recall_log, read_recall_log, recall_log_path_for, sweep_recall_logs,
    without_prompt,
};
use bfm_tests::temp_dir;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../fixtures/curation/curation-cases.json");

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
        Value::Number(n) => bfm_engine::core::json::num(n.as_f64().unwrap_or_default()),
        other => other.clone(),
    }
}

/// One JSON value per line, each canonicalized; empty lines skipped.
fn lines_json(body: &str) -> Value {
    Value::Array(
        body.split('\n')
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                canonical(
                    &serde_json::from_str::<Value>(line.trim())
                        .unwrap_or_else(|error| panic!("{error}")),
                )
            })
            .collect(),
    )
}

fn to_json<T: serde::Serialize>(value: &T) -> Value {
    let line = serde_json::to_string(value).unwrap_or_else(|error| panic!("{error}"));
    serde_json::from_str::<Value>(&line).unwrap_or_else(|error| panic!("{error}"))
}

async fn read(path: &std::path::Path) -> String {
    bfm_engine::store::registry::read_state(path)
        .await
        .unwrap_or_else(|error| panic!("{error}"))
        .unwrap_or_else(|| panic!("{} is missing", path.display()))
}

async fn write_state(path: &std::path::Path, body: &str) {
    bfm_engine::store::registry::write_state_file(path, body)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
}

#[tokio::test]
async fn the_recorded_correction_ledger_replays() {
    let dir = temp_dir("memory-curation-corrections-");
    let update_event = CorrectionEvent {
        at: "2026-06-15T03:00:05.000Z".to_owned(),
        namespace: "main".to_owned(),
        kind: "applied".to_owned(),
        trigger: "explicit-correction".to_owned(),
        polarity: Some("update".to_owned()),
        confidence: Some(0.85),
        token_id: Some("google:abc".to_owned()),
        session_key: Some("s1".to_owned()),
        target_hint: Some("the port".to_owned()),
        superseded_id: Some("mem-1".to_owned()),
        successor_id: Some("mem-2".to_owned()),
        target_key: Some("key-1".to_owned()),
        previous_status: Some("active".to_owned()),
        previous: Some(CorrectionSnapshot {
            status: Some("active".to_owned()),
            ..CorrectionSnapshot::default()
        }),
        proposal: Some("the port is 4000".to_owned()),
        reason: None,
        candidates: None,
    };
    let retract_event = CorrectionEvent {
        at: "2026-06-15T03:00:10.000Z".to_owned(),
        namespace: "main".to_owned(),
        kind: "applied".to_owned(),
        trigger: "batch".to_owned(),
        polarity: Some("retract".to_owned()),
        confidence: Some(1.0),
        session_key: Some("s1".to_owned()),
        superseded_id: Some("mem-9".to_owned()),
        target_hint: Some("mem-9".to_owned()),
        reason: Some("no longer true".to_owned()),
        ..CorrectionEvent::default()
    };

    assert_ne!(correction_id(&update_event), correction_id(&retract_event));
    assert!(
        try_write_correction(dir.path(), &update_event)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    );
    assert!(
        try_write_correction(dir.path(), &retract_event)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    );
    // Replaying the same event is a no-op and does not duplicate the line.
    assert!(
        !try_write_correction(dir.path(), &update_event)
            .await
            .unwrap_or_else(|error| panic!("{error}"))
    );

    let records = read_corrections(dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].id, correction_id(&update_event));
    assert_eq!(records[0].superseded_id.as_deref(), Some("mem-1"));
    assert_eq!(records[1].id, correction_id(&retract_event));

    // The sweep: one old line loses its text, one undateable line goes.
    let sweep_dir = temp_dir("memory-curation-corrections-sweep-");
    let now_ms =
        bfm_engine::core::temporal::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
    let day = 86_400_000.0;
    let old_line = format!(
        r#"{{"id":"cor_old","at":"{}","namespace":"main","kind":"applied","trigger":"t","supersededId":"mem-1","targetHint":"old hint","proposal":"old proposal"}}"#,
        bfm_engine::core::iso_instant(now_ms - 40.0 * day).unwrap_or_default()
    );
    let fresh_line = format!(
        r#"{{"id":"cor_fresh","at":"{}","namespace":"main","kind":"applied","trigger":"t","supersededId":"mem-2","targetHint":"fresh hint"}}"#,
        bfm_engine::core::iso_instant(now_ms - day).unwrap_or_default()
    );
    write_state(
        &corrections_path(sweep_dir.path()),
        &format!("{old_line}\nnot json\n{fresh_line}\n"),
    )
    .await;
    let outcome = sweep_corrections(
        sweep_dir.path(),
        CorrectionRetention {
            ingest_log_retention_days: 30.0,
            ingest_log_max_age_days: 365.0,
        },
        now_ms,
    )
    .await;
    assert_eq!(outcome.stripped, 1);
    assert_eq!(outcome.removed, 1);

    let after_sweep = read_corrections(sweep_dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(after_sweep.len(), 2);
    assert!(after_sweep[0].target_hint.is_none());
    assert!(after_sweep[0].proposal.is_none());
    assert_eq!(after_sweep[1].target_hint.as_deref(), Some("fresh hint"));

    let erased = erase_corrections(sweep_dir.path(), &["mem-2".to_owned()], &[], &[]).await;
    assert_eq!(erased, 1);
    let after_erase = read_corrections(sweep_dir.path())
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(after_erase[1].target_hint.is_none());
}

fn params_of(value: &Value) -> RecallParams {
    let line = value.to_string();
    serde_json::from_str(&line).unwrap_or_else(|error| panic!("{error}"))
}

#[tokio::test]
async fn the_recorded_recall_log_replays() {
    let fixture = fixture();
    let case = field(field(&fixture, "ledgers"), "recallLog");
    // The screening: a credential-shaped prompt keeps its hash and loses its
    // text; the context survives.
    let screened = bfm_engine::service::recall::log::recall_entry(&RecallInput {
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
    let dir = temp_dir("memory-curation-recall-log-");
    let now_ms =
        bfm_engine::core::temporal::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
    let day = 86_400_000.0;
    let params = params_of(field(field(case, "screenedFields"), "params"));
    let entry_a = RecallLogEntry {
        at: bfm_engine::core::iso_instant(now_ms - 40.0 * day).unwrap_or_default(),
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
        scores: serde_json::Value::Object(Vec::new().into_iter().collect()),
        packed_tokens: 1.0,
        truncated: false,
        latency_ms: 1.0,
    };
    let entry_b = RecallLogEntry {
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
        scores: serde_json::Value::Object(Vec::new().into_iter().collect()),
        packed_tokens: 1.0,
        truncated: false,
        latency_ms: 1.0,
    };
    let entry_c = RecallLogEntry {
        at: bfm_engine::core::iso_instant(now_ms - 500.0 * day).unwrap_or_default(),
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
        scores: serde_json::Value::Object(Vec::new().into_iter().collect()),
        packed_tokens: 1.0,
        truncated: false,
        latency_ms: 1.0,
    };
    for entry in [&entry_a, &entry_b, &entry_c] {
        append_recall_entry(dir.path(), entry).await;
    }
    let read_back = read_recall_log(dir.path(), "main")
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
    let page = page_recall_log(&read_back, None, 1);
    assert_eq!(page.entries.len(), 1);
    let cursor = page.cursor.clone().unwrap_or_else(|| panic!("a cursor"));
    assert_eq!(cursor, text(field(case, "page"), "cursor"));
    // The recorded page is the first of three; the cursor walks to the end.
    let next = page_recall_log(&read_back, decode_cursor(&cursor).as_ref(), 1);
    assert_eq!(next.entries.len(), 1);
    assert_eq!(next.entries[0].seq, 1);
    let last_cursor = next
        .cursor
        .clone()
        .unwrap_or_else(|| panic!("a second cursor"));
    let last = page_recall_log(&read_back, decode_cursor(&last_cursor).as_ref(), 1);
    assert_eq!(last.entries.len(), 1);
    assert_eq!(last.entries[0].seq, 3);
    assert!(last.cursor.is_none());

    let outcomes = sweep_recall_logs(
        dir.path(),
        &RecallSweepPolicy {
            ingest_log_retention_days: 30.0,
            recall_log_retention_days: Some(365.0),
            namespaces: vec!["main".to_owned()],
        },
        now_ms,
    )
    .await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].stripped, 1);
    assert_eq!(outcomes[0].removed, 1);
    assert_eq!(
        lines_json(&read(&recall_log_path_for(dir.path(), "main")).await),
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
            let line = entry.to_string();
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
        canonical(&Value::Array(read_back.iter().map(to_json).collect())),
        canonical(field(case, "read"))
    );
    let erased = erase_recall_feedback_for(dir.path(), &["mem-1".to_owned()]).await;
    assert_eq!(erased, field(case, "erased").as_f64().unwrap_or(0.0) as u64);
    assert_eq!(
        read(&recall_feedback_path(dir.path())).await,
        text(case, "eraseBytes")
    );

    // The whole-line sweep: the 400-day row goes, the fresh one stays.
    let sweep_dir = temp_dir("memory-curation-feedback-sweep-");
    let now_ms =
        bfm_engine::core::temporal::parse_instant("2026-06-15T00:00:00.000Z").unwrap_or_default();
    let old = RecallFeedbackEntry {
        at: bfm_engine::core::iso_instant(now_ms - 400.0 * 86_400_000.0).unwrap_or_default(),
        ..entries[0].clone()
    };
    write_state(
        &recall_feedback_path(sweep_dir.path()),
        &format!(
            "{}\n{}\n",
            serde_json::to_string(&old).unwrap_or_default(),
            serde_json::to_string(&entries[1]).unwrap_or_default()
        ),
    )
    .await;
    let sweep = sweep_recall_feedback(
        sweep_dir.path(),
        RecallFeedbackRetention {
            recall_log_retention_days: Some(365.0),
        },
        now_ms,
    )
    .await;
    assert_eq!(
        sweep.removed,
        field(field(case, "sweep"), "outcome")
            .get("removed")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as u64
    );
    assert_eq!(
        read(&recall_feedback_path(sweep_dir.path())).await,
        text(field(case, "sweep"), "bytes")
    );
}
