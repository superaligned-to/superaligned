//! The ingest-journal/alarm/telegram golden lane (END-1099 U9; KTD-9).
//!
//! `fixtures/ingest/journal-alarm-cases.json` is recorded from the running Node
//! implementation by `apps/server/scripts/generate-journal-alarm-fixture.mjs`
//! (needs `pnpm install`: the journal imports the settings store). This lane
//! replays it:
//!
//! - every journal line the Node constructors wrote reads into the Rust type
//!   and re-serializes identically (key order normalized), and the recorded
//!   constructor inputs rebuild the same entries;
//! - the retention table, the selection semantics, the sweep (file bytes
//!   before/after and counts) and the dropped-append counter;
//! - the alarm decision branches, the builders' shapes, the formatted
//!   messages and `redactToken`;
//! - the alarm state file: `recordObservation`'s monotonic stamp, the
//!   namespace projection, the corpus-wide totals and the file bytes.

use memory_core::digest::ingest_summary::IngestSummary;
use memory_core::js_json::JsonValue;
use memory_service::alarm::{
    AlarmCooldowns, AlarmDecisionInput, AlarmThresholds, AlarmTotals, cooldown_elapsed,
    cooldowns_for, deliver_alarm, detect_alarm, evaluate_alarm, read_alarm_cooldowns,
    read_namespace_alarm_state, record_observation,
};
use memory_service::costs::{from_json_value, to_json_value};
use memory_service::ingest_journal::{
    BufferInput, ExtractionInput, JournalEntry, JournalMatch, ObservedInput, PersistInput,
    RefusedFields, TextRetention, append_journal_entry, buffer_entry, detail_is_content,
    dropped_append_path_for, extraction_entry, journal_path_for, observed_entry, persist_entry,
    read_dropped_appends, read_journal, record_dropped, retain_text, select_journal_entries,
    stage_error_entry, sweep_namespace, without_refused_text,
};
use memory_service::sanitize::never_store_rule;
use memory_service::telegram::{
    Alarm, TelegramConfig, is_telegram_configured, number_pairs_json, reason_counts, redact_token,
    shared_client,
};
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/journal-alarm-cases.json");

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

fn entry_of(value: &JsonValue) -> JournalEntry {
    from_json_value(value).unwrap_or_else(|error| panic!("{error}"))
}

fn entry_json(entry: &JournalEntry) -> JsonValue {
    to_json_value(entry)
}

fn recorded_entry(fixture: &JsonValue, name: &str) -> JournalEntry {
    let case = array(fixture, "entries")
        .iter()
        .find(|case| text(case, "name") == name)
        .unwrap_or_else(|| panic!("{name} is recorded"));
    entry_of(field(case, "entry"))
}

#[test]
fn the_recorded_retention_table_replays() {
    for case in array(&fixture(), "retain") {
        let verdict = text(case, "verdict");
        let expected = match text(case, "retention") {
            "retain" => TextRetention::Retain,
            "hash_only" => TextRetention::HashOnly,
            _ => TextRetention::None,
        };
        assert_eq!(retain_text(verdict), expected, "{verdict}");
    }
}

#[test]
fn every_recorded_line_reads_into_the_port_and_back_out_identically() {
    let fixture = fixture();
    for case in array(&fixture, "entries") {
        let name = text(case, "name");
        let entry = entry_of(field(case, "entry"));
        assert_eq!(
            canonical(&entry_json(&entry)),
            canonical(field(case, "entry")),
            "{name}: round trip"
        );
        let line = text(case, "line");
        let parsed = entry_of(
            &JsonValue::from_json_str(line).unwrap_or_else(|error| panic!("{name}: {error}")),
        );
        assert_eq!(
            parsed, entry,
            "{name}: the Node line parses to the same entry"
        );
    }
}

#[test]
fn the_recorded_constructors_produce_the_same_entries() {
    let fixture = fixture();
    let rule = never_store_rule("secret_\\d+").unwrap_or_else(|error| panic!("{error}"));
    let at = Some("2026-03-01T10:00:00.000Z");
    let observed =
        |role: Option<&str>,
         content: Option<&str>,
         token_id: Option<&str>,
         never_store: Vec<memory_service::sanitize::NeverStoreRule>| ObservedInput {
            at: at.map(str::to_owned),
            namespace: "main".to_owned(),
            session_key: "s1".to_owned(),
            observation_id: "obs-1".to_owned(),
            role: role.map(str::to_owned),
            content: content.map(str::to_owned),
            never_store,
            token_id: token_id.map(str::to_owned),
        };
    assert_eq!(
        observed_entry(&observed(Some("user"), Some("a turn"), None, Vec::new())),
        recorded_entry(&fixture, "observed")
    );
    assert_eq!(
        observed_entry(&observed(
            Some("user"),
            Some("a turn"),
            Some("google:abc"),
            Vec::new()
        )),
        recorded_entry(&fixture, "observed-with-token")
    );
    assert_eq!(
        observed_entry(&observed(
            Some("user"),
            Some("secret_42"),
            None,
            vec![rule.clone()]
        )),
        recorded_entry(&fixture, "observed-never-store")
    );
    let buffer = |verdict: &str, content: Option<&str>, buffered: Option<i64>| BufferInput {
        at: at.map(str::to_owned),
        namespace: "main".to_owned(),
        session_key: "s1".to_owned(),
        observation_id: "obs-1".to_owned(),
        verdict: verdict.to_owned(),
        content: content.map(str::to_owned),
        buffered,
        never_store: Vec::new(),
    };
    assert_eq!(
        buffer_entry(&buffer("below_min_chars", Some("kept"), Some(2))),
        recorded_entry(&fixture, "buffer-below-min")
    );
    assert_eq!(
        buffer_entry(&buffer("empty", None, None)),
        recorded_entry(&fixture, "buffer-empty")
    );
    let extraction = ExtractionInput {
        at: at.map(str::to_owned),
        namespace: "main".to_owned(),
        session_key: "s1".to_owned(),
        observation_id: "obs-1".to_owned(),
        batch_id: "batch-1".to_owned(),
        observation_ids: vec!["obs-1".to_owned(), "obs-2".to_owned()],
        facts: 3,
        corrections: 1,
        model: "gpt-5.5".to_owned(),
        latency_ms: 120,
    };
    assert_eq!(
        extraction_entry(&extraction),
        recorded_entry(&fixture, "extraction")
    );
    let stage_error_input = ExtractionInput {
        facts: 0,
        corrections: 0,
        observation_ids: vec!["obs-1".to_owned()],
        ..extraction.clone()
    };
    assert_eq!(
        stage_error_entry(
            &stage_error_input,
            "extraction",
            "boom sk-abcdefghij0123456789xy"
        ),
        recorded_entry(&fixture, "stage-error")
    );
    let written = persist_entry(&PersistInput {
        at: at.map(str::to_owned),
        namespace: "main".to_owned(),
        session_key: "s1".to_owned(),
        observation_id: "obs-1".to_owned(),
        batch_id: "batch-1".to_owned(),
        observation_ids: vec!["obs-1".to_owned()],
        verdict: "written".to_owned(),
        content: Some("kept".to_owned()),
        memory_id: Some("mem-1".to_owned()),
        ..PersistInput::default()
    });
    assert_eq!(written, recorded_entry(&fixture, "persist-written"));
    let credential = persist_entry(&PersistInput {
        at: at.map(str::to_owned),
        namespace: "main".to_owned(),
        session_key: "s1".to_owned(),
        observation_id: "obs-1".to_owned(),
        batch_id: "batch-1".to_owned(),
        observation_ids: vec!["obs-1".to_owned()],
        verdict: "credential".to_owned(),
        content: Some("sk-abcdefghij0123456789xy".to_owned()),
        detail: Some("credential shape: openai-key".to_owned()),
        ..PersistInput::default()
    });
    assert_eq!(credential, recorded_entry(&fixture, "persist-credential"));
    assert_eq!(credential.text, None);
    assert!(credential.hash.is_some());
}

#[test]
fn the_recorded_selections_replay() {
    let fixture = fixture();
    // Newest first, as readJournal returns them.
    let mut entries: Vec<JournalEntry> = array(&fixture, "entries")
        .iter()
        .map(|case| entry_of(field(case, "entry")))
        .collect();
    entries.reverse();
    for case in array(&fixture, "select") {
        let name = text(case, "name");
        let filter = field(case, "filter");
        let matcher = JournalMatch {
            stage: filter
                .get("stage")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            verdict: filter
                .get("verdict")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            session: filter
                .get("session")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            token_id: filter
                .get("tokenId")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            since: filter.get("since").and_then(JsonValue::as_f64),
            until: filter.get("until").and_then(JsonValue::as_f64),
            limit: filter
                .get("limit")
                .and_then(JsonValue::as_f64)
                .unwrap_or(200.0) as usize,
        };
        let selected: Vec<JsonValue> = select_journal_entries(&entries, &matcher)
            .iter()
            .map(|entry| {
                JsonValue::Object(vec![
                    ("stage".to_owned(), JsonValue::String(entry.stage.clone())),
                    (
                        "observationId".to_owned(),
                        JsonValue::String(entry.observation_id.clone()),
                    ),
                ])
            })
            .collect();
        assert_eq!(
            JsonValue::Array(selected),
            JsonValue::Array(array(case, "selected").to_vec()),
            "{name}"
        );
    }
}

#[test]
fn the_recorded_journal_detail_rules_replay() {
    let fixture = fixture();
    let detail = field(&fixture, "detail");
    let judge = recorded_entry(&fixture, "persist-judge-with-detail");
    assert_eq!(
        detail_is_content(&judge),
        field(detail, "judgeDetailIsContent")
            .as_bool()
            .unwrap_or(false)
    );
    let written = recorded_entry(&fixture, "persist-written");
    assert_eq!(
        detail_is_content(&written),
        field(detail, "writtenDetailIsContent")
            .as_bool()
            .unwrap_or(false)
    );
    let refused: RefusedFields = from_json_value(field(detail, "withoutRefusedText"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        canonical(&to_json_value(&without_refused_text(&refused))),
        canonical(field(detail, "withoutRefusedText")),
        "the refusal minus its text"
    );
}

#[tokio::test]
async fn the_recorded_sweep_rewrites_the_file_identically() {
    let fixture = fixture();
    let sweep = field(&fixture, "sweep");
    let dir = temp_dir("memory-sweep-lane-");
    let file = journal_path_for(dir.path(), "main");
    std::fs::create_dir_all(file.parent().unwrap_or(dir.path()))
        .unwrap_or_else(|error| panic!("{error}"));
    std::fs::write(&file, text(sweep, "before")).unwrap_or_else(|error| panic!("{error}"));
    let now_ms = field(sweep, "nowMs").as_f64().unwrap_or(0.0);
    let day = 86_400_000.0;
    let outcome = sweep_namespace(dir.path(), "main", now_ms - 14.0 * day, now_ms - 90.0 * day)
        .await
        .unwrap_or_else(|| panic!("the sweep ran"));
    let recorded = &array(sweep, "outcome")[0];
    assert_eq!(
        outcome.stripped,
        field(recorded, "stripped").as_f64().unwrap_or(0.0) as i64
    );
    assert_eq!(
        outcome.removed,
        field(recorded, "removed").as_f64().unwrap_or(0.0) as i64
    );
    let after = std::fs::read_to_string(&file).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(after, text(sweep, "after"), "the swept bytes");
}

#[tokio::test]
async fn the_recorded_dropped_counter_and_append_replay() {
    let fixture = fixture();
    let dir = temp_dir("memory-journal-lane-");
    assert_eq!(
        read_dropped_appends(dir.path(), "main")
            .await
            .unwrap_or_else(|error| panic!("{error}")),
        0.0
    );
    let dropped_path = dropped_append_path_for(dir.path(), "main");
    std::fs::create_dir_all(dropped_path.parent().unwrap_or(dir.path()))
        .unwrap_or_else(|error| panic!("{error}"));
    record_dropped(&dropped_path, "ingest journal", "main")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    record_dropped(&dropped_path, "ingest journal", "main")
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        std::fs::read_to_string(&dropped_path).unwrap_or_else(|error| panic!("{error}")),
        text(field(&fixture, "dropped"), "file")
    );
    assert_eq!(
        read_dropped_appends(dir.path(), "main")
            .await
            .unwrap_or_else(|error| panic!("{error}")),
        2.0
    );

    // The append path: the first recorded entry, byte for byte.
    let entry = recorded_entry(&fixture, "observed");
    append_journal_entry(dir.path(), &entry).await;
    let appended = std::fs::read_to_string(journal_path_for(dir.path(), "main"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(appended, text(&fixture, "appended"));
    let read = read_journal(dir.path(), "main", 5)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(read, vec![entry.clone()]);
}

fn summary_of(value: &JsonValue) -> IngestSummary {
    let number = |key: &str| value.get(key).and_then(JsonValue::as_f64).unwrap_or(0.0);
    let rejected = match value.get("rejected") {
        Some(JsonValue::Object(entries)) => entries
            .iter()
            .map(|(key, count)| (key.clone(), count.as_f64().unwrap_or(0.0)))
            .collect(),
        _ => Vec::new(),
    };
    IngestSummary {
        observations: number("observations"),
        buffer_verdicts: Vec::new(),
        extractions: 0.0,
        facts_produced: number("factsProduced"),
        stage_errors: number("stageErrors"),
        written: number("written"),
        rejected,
        last_write_at: None,
        yield_pct: 0.0,
        duplicate_share: number("duplicateShare"),
        dropped_appends: number("droppedAppends"),
        baseline_observations: number("baselineObservations"),
        written_per_day: Vec::new(),
        observed_per_day: Vec::new(),
    }
}

fn thresholds() -> AlarmThresholds {
    AlarmThresholds {
        window_hours: 24.0,
        cooldown_hours: 24.0,
        duplicate_share: 0.8,
    }
}

#[test]
fn the_recorded_alarm_decisions_replay() {
    let fixture = fixture();
    for case in array(&fixture, "alarms") {
        let name = text(case, "name");
        let summary = summary_of(field(case, "summary"));
        let ever_observed = field(case, "everObserved").as_bool().unwrap_or(false);
        assert_eq!(
            detect_alarm(&summary, 0.8, ever_observed),
            field(case, "detected").as_str().map(str::to_owned),
            "{name}: detection"
        );
        let decision = evaluate_alarm(&AlarmDecisionInput {
            summary: &summary,
            thresholds: thresholds(),
            last_fired_at: &AlarmCooldowns::default(),
            at: "2026-03-01T10:00:00.000Z".to_owned(),
            namespace: Some("main".to_owned()),
            ever_observed,
        });
        let recorded = field(case, "evaluated");
        assert_eq!(
            decision.kind,
            field(recorded, "kind").as_str().map(str::to_owned),
            "{name}: kind"
        );
        match (&decision.alarm, recorded.get("alarm")) {
            (Some(alarm), Some(recorded_alarm)) if !matches!(recorded_alarm, JsonValue::Null) => {
                assert_eq!(
                    canonical(&to_json_value(alarm)),
                    canonical(recorded_alarm),
                    "{name}: alarm"
                );
            }
            (None, Some(JsonValue::Null)) | (None, None) => {}
            (alarm, recorded_alarm) => panic!("{name}: {alarm:?} vs {recorded_alarm:?}"),
        }
        // The suppression branch: the same window with a just-fired stamp.
        let detected = field(case, "detected").as_str().unwrap_or("zero_yield");
        let recent = AlarmCooldowns {
            last_fired_at: vec![(detected.to_owned(), "2026-03-01T09:59:59.000Z".to_owned())],
            ..AlarmCooldowns::default()
        };
        let suppressed = evaluate_alarm(&AlarmDecisionInput {
            summary: &summary,
            thresholds: thresholds(),
            last_fired_at: &recent,
            at: "2026-03-01T10:00:00.000Z".to_owned(),
            namespace: Some("main".to_owned()),
            ever_observed,
        });
        assert_eq!(
            suppressed.suppressed,
            field(field(case, "suppressed"), "suppressed")
                .as_bool()
                .unwrap_or(false),
            "{name}: suppression"
        );
    }
}

#[test]
fn the_recorded_cooldown_cases_replay() {
    for case in array(&fixture(), "cooldownCases") {
        let last = match field(case, "lastFiredAt") {
            JsonValue::Null => None,
            other => other.as_str(),
        };
        assert_eq!(
            cooldown_elapsed(last, "2026-03-01T10:00:00.000Z", 24.0),
            field(case, "elapsed").as_bool().unwrap_or(false),
            "{}",
            text(case, "name")
        );
    }
}

#[test]
fn rejection_reason_totals_preserve_repeated_reasons() {
    assert_eq!(
        canonical(&number_pairs_json(&reason_counts(&[
            "duplicate".to_owned(),
            "duplicate".to_owned(),
            "judge".to_owned(),
        ]))),
        canonical(field(&fixture(), "reasons"))
    );
}

#[test]
fn the_recorded_redaction_replays() {
    for case in array(&fixture(), "redact") {
        assert_eq!(
            redact_token(text(case, "text"), text(case, "token")),
            text(case, "redacted")
        );
    }
}

#[tokio::test]
async fn the_recorded_alarm_state_replays() {
    // The workspace pins `rustls-no-provider`; the ring provider is installed
    // once per process (the bench runner exposes the step).
    memory_bench::replay::install_crypto_provider();
    let fixture = fixture();
    let telegram = field(&fixture, "telegram");
    let configured = array(telegram, "isConfigured");
    let config = |token: Option<&str>, chat: Option<&str>| TelegramConfig {
        data_dir: std::path::PathBuf::from("/tmp"),
        telegram_bot_token: token.map(str::to_owned),
        telegram_chat_id: chat.map(str::to_owned),
        telegram_thread_id: None,
    };
    assert_eq!(
        is_telegram_configured(&config(Some("t"), Some("c"))),
        configured[0].as_bool().unwrap_or(false)
    );
    assert_eq!(
        is_telegram_configured(&config(None, Some("c"))),
        configured[1].as_bool().unwrap_or(false)
    );
    assert_eq!(
        is_telegram_configured(&config(Some("t"), Some("c"))),
        configured[2].as_bool().unwrap_or(false)
    );

    let dir = temp_dir("memory-alarm-lane-");
    let client = shared_client();
    let unconfigured = TelegramConfig {
        data_dir: dir.path().to_path_buf(),
        ..TelegramConfig::default()
    };
    assert_eq!(
        deliver_alarm(
            &client,
            &unconfigured,
            &Alarm {
                kind: "zero_yield".to_owned(),
                at: "2026-03-01T10:00:00.000Z".to_owned(),
                namespace: Some("main".to_owned()),
                ..Alarm::default()
            },
            24.0
        )
        .await,
        field(telegram, "deliverUnconfigured")
            .as_bool()
            .unwrap_or(false)
    );

    record_observation(dir.path(), "main", "2026-03-01T10:00:00.000Z").await;
    record_observation(dir.path(), "main", "2026-03-01T09:00:00.000Z").await;
    record_observation(dir.path(), "other", "2026-03-01T10:00:01.000Z").await;
    let state = read_namespace_alarm_state(dir.path()).await;
    let observed_map = JsonValue::Object(
        state
            .last_observed_at
            .iter()
            .map(|(name, at)| (name.clone(), JsonValue::String(at.clone())))
            .collect(),
    );
    assert_eq!(
        canonical(&observed_map),
        canonical(field(field(telegram, "namespaceState"), "lastObservedAt")),
        "the stamp only advances"
    );
    assert_eq!(
        canonical(&cooldowns_for(&state, "main").to_json()),
        canonical(field(telegram, "cooldownsMain"))
    );
    assert_eq!(
        canonical(&cooldowns_for(&state, "nope").to_json()),
        canonical(field(telegram, "cooldownsUnknown"))
    );
    let totals: AlarmTotals = read_alarm_cooldowns(dir.path()).await;
    assert_eq!(
        canonical(&totals.to_json()),
        canonical(field(telegram, "totals"))
    );
    // The file bytes: Node's two-space JSON with a trailing newline.
    let file = std::fs::read_to_string(dir.path().join("state").join("ingest-alarm.json"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(file, text(telegram, "stateFile"));
}
