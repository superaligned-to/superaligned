//! The write-path golden lane (END-1099 U9; KTD-9): persist and observe.
//!
//! `fixtures/ingest/persist-cases.json` is recorded from the running Node
//! `persistFacts` by `apps/server/scripts/generate-persist-fixture.mjs` (needs
//! `pnpm install`: the write path imports the cost ledger and the settings
//! registry). Each case runs the real Node write path against a throwaway
//! filesystem store with a seeded corpus and a stub client; the lane replays
//! it through the Rust path:
//!
//! - the journal records the sink received, in order (verdict, content,
//!   detail, kept id, memory id);
//! - the outcome (written ids, rejections, superseded ids);
//! - every memory file afterwards, byte for byte — the frontmatter writer and
//!   the layout are the frozen format (KTD-10).
//!
//! The second half drives the whole observe pipeline (buffer → trigger →
//! extraction → persist → journal) with a scripted client and asserts the
//! journal's stage sequence and the persisted bytes against the same fixture.

#![recursion_limit = "256"]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use memory_core::js_json::JsonValue;
use memory_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope,
    sealed_to_memory_write,
};
use memory_service::buffer::Role;
use memory_service::extraction::ExtractedFact;
use memory_service::llm::{
    CompletionResult, LlmClient, LlmError, LlmOptions, Transport, TransportFuture,
    TransportRequest, create_llm_client,
};
use memory_service::observe::{ObservePolicy, ObserveRequest, Observer, observe};
use memory_service::persist::{PersistDeps, PersistJournalRecord, PersistRequest, persist_facts};
use memory_service::sanitize::parse_never_store;
use memory_store::filesystem::FS_STORAGE_FACTORY;
use memory_store::port::{StorageFactory, StorageLike};
use memory_tests::temp_dir;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/persist-cases.json");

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

fn fact_of(value: &JsonValue) -> ExtractedFact {
    // The fixture's fact shape is the schema's output; map it field by field
    // (the structured attributes arrive as a JSON object).
    ExtractedFact {
        content: text(value, "content").to_owned(),
        category: text(value, "category").to_owned(),
        subject: option_str(value, "subject"),
        confidence: value.get("confidence").and_then(JsonValue::as_f64),
        entity_ref: option_str(value, "entityRef"),
        structured_attributes: value
            .get("structuredAttributes")
            .and_then(JsonValue::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(key, item)| (key.clone(), item.as_str().unwrap_or_default().to_owned()))
                    .collect()
            }),
        tags: value
            .get("tags")
            .and_then(JsonValue::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            }),
        when: None,
        valid_at: option_str(value, "validAt"),
        quote: option_str(value, "quote"),
        relations: Vec::new(),
        links: Vec::new(),
    }
}

fn option_str(value: &JsonValue, key: &str) -> Option<String> {
    match value.get(key) {
        Some(JsonValue::String(text)) => Some(text.clone()),
        _ => None,
    }
}

/// The scripted transport: the judge answers come from the fixture's queue,
/// everything else is the case's extraction answer.
struct ScriptedTransport {
    extraction: String,
    verdicts: std::sync::Mutex<Vec<String>>,
}

impl Transport for ScriptedTransport {
    fn complete<'a>(
        &'a self,
        request: TransportRequest,
    ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
        Box::pin(async move {
            let system = request
                .messages
                .first()
                .map(|message| message.content.clone())
                .unwrap_or_default();
            let content = if system.contains("You judge whether") {
                let mut verdicts = self
                    .verdicts
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if verdicts.is_empty() {
                    "{\"keep\":true,\"reason\":\"stub\"}".to_owned()
                } else {
                    verdicts.remove(0)
                }
            } else {
                self.extraction.clone()
            };
            Ok(CompletionResult {
                content,
                usage: None,
            })
        })
    }
}

fn client_for(case: &JsonValue) -> LlmClient {
    // The recorded `extraction` is the persist recorder's empty answer (it
    // drives `persistFacts` directly); an observe run extracts the same facts
    // the persist case was handed, so the stub's extraction answer is built
    // from them unless the fixture carries one.
    let recorded_extraction = field(case, "extraction");
    let extraction = match recorded_extraction
        .get("facts")
        .and_then(JsonValue::as_array)
    {
        Some(facts) if !facts.is_empty() => recorded_extraction.to_json_string(),
        _ => JsonValue::Object(vec![
            (
                "facts".to_owned(),
                JsonValue::Array(array(case, "facts").to_vec()),
            ),
            ("corrections".to_owned(), JsonValue::Array(Vec::new())),
        ])
        .to_json_string(),
    };
    let verdicts: Vec<String> = array(case, "verdicts")
        .iter()
        .map(|value| value.to_json_string())
        .collect();
    create_llm_client(LlmOptions {
        transport: Arc::new(ScriptedTransport {
            extraction,
            verdicts: std::sync::Mutex::new(verdicts),
        }),
        max_in_flight: 4,
        max_queue: 16,
        models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
    })
}

async fn seed_storage<S: StorageLike>(storage: &S, seeds: &[JsonValue]) {
    // The seeds are written through the same envelope composer the generator
    // used.
    for seed in seeds {
        if let Some(at) = seed.get("at") {
            let _ = at;
        }
        let envelope = compose_memory_envelope(
            &MemoryWriteInput {
                content: text(seed, "content").to_owned(),
                category: text(seed, "category").to_owned(),
                source: "seed".to_owned(),
                namespace: seed
                    .get("namespace")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("main")
                    .to_owned(),
                entity_ref: option_str(seed, "entityRef"),
                structured_attributes: seed
                    .get("structuredAttributes")
                    .and_then(JsonValue::as_object)
                    .map(|entries| {
                        entries
                            .iter()
                            .map(|(key, value)| {
                                (key.clone(), value.as_str().unwrap_or_default().to_owned())
                            })
                            .collect()
                    }),
                valid_at: option_str(seed, "validAt"),
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: "2026-03-01T10:00:00.000Z".to_owned(),
                session_key: "seed-session".to_owned(),
            },
            ComposeOptions { salvage: true },
        )
        .unwrap_or_else(|error| panic!("{error}"));
        storage
            .write_memory(sealed_to_memory_write(&envelope))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }
}

fn recorded_files(root: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    fn visit(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(root, &path, files);
            } else if path.extension().is_some_and(|extension| extension == "md") {
                let relative = path
                    .strip_prefix(root)
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default();
                files.insert(relative, std::fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    visit(root, root, &mut files);
    files
}

#[tokio::test]
async fn the_recorded_persist_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "cases") {
        let name = text(case, "name");
        FS_STORAGE_FACTORY.clear_all_static_caches();
        let dir = temp_dir("memory-persist-lane-");
        let storage = FS_STORAGE_FACTORY.create(dir.path());
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        seed_storage(&storage, array(case, "seeds")).await;

        let client = client_for(case);
        let never_store = match case.get("neverStoreText").and_then(JsonValue::as_str) {
            Some(text) => parse_never_store(text).unwrap_or_else(|error| panic!("{name}: {error}")),
            None => Vec::new(),
        };
        let facts: Vec<ExtractedFact> = array(case, "facts").iter().map(fact_of).collect();
        let at = text(&fixture, "at").to_owned();
        let now = move || at.clone();
        let mut records: Vec<PersistJournalRecord> = Vec::new();
        let outcome = persist_facts(
            &PersistDeps {
                categories: None,
                judge_fragment: None,
                storage: &storage,
                client: &client,
                vectors: None,
                embeddings: None,
                never_store,
                semantic_dedup_threshold: 0.92,
                importance_threshold: case.get("importanceThreshold").and_then(JsonValue::as_f64),
                judge_enabled: Some(true),
                now: &now,
            },
            &PersistRequest {
                facts,
                namespace: "main".to_owned(),
                namespaces: case
                    .get("namespaces")
                    .and_then(JsonValue::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_else(|| vec!["main".to_owned()]),
                agent: None,
                session_key: "s1".to_owned(),
                source: "observe".to_owned(),
                document_ref: None,
                chunk_hash: None,
                observed_at: None,
            },
            &mut |record| records.push(record),
        )
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"));

        // The journal records, in order.
        let recorded: Vec<JsonValue> = records
            .iter()
            .map(|record| {
                let mut entries = vec![
                    (
                        "verdict".to_owned(),
                        JsonValue::String(record.verdict.clone()),
                    ),
                    (
                        "content".to_owned(),
                        JsonValue::String(record.content.clone()),
                    ),
                ];
                if let Some(detail) = &record.detail {
                    entries.push(("detail".to_owned(), JsonValue::String(detail.clone())));
                }
                if let Some(kept_id) = &record.kept_id {
                    entries.push(("keptId".to_owned(), JsonValue::String(kept_id.clone())));
                }
                if let Some(memory_id) = &record.memory_id {
                    entries.push(("memoryId".to_owned(), JsonValue::String(memory_id.clone())));
                }
                JsonValue::Object(entries)
            })
            .collect();
        assert_eq!(
            canonical(&JsonValue::Array(recorded)),
            canonical(&JsonValue::Array(array(case, "journal").to_vec())),
            "{name}: journal records"
        );

        // The outcome.
        let recorded_outcome = field(case, "outcome");
        let written: Vec<String> = outcome
            .written
            .iter()
            .filter_map(|file| file.frontmatter.id().map(str::to_owned))
            .collect();
        assert_eq!(
            JsonValue::Array(written.into_iter().map(JsonValue::String).collect()),
            JsonValue::Array(array(recorded_outcome, "written").to_vec()),
            "{name}: written ids"
        );
        let rejected: Vec<JsonValue> = outcome
            .rejected
            .iter()
            .map(|rejected| {
                let mut entries = vec![
                    (
                        "content".to_owned(),
                        JsonValue::String(rejected.content.clone()),
                    ),
                    (
                        "reason".to_owned(),
                        JsonValue::String(rejected.reason.clone()),
                    ),
                    (
                        "detail".to_owned(),
                        JsonValue::String(rejected.detail.clone()),
                    ),
                ];
                if let Some(kept_id) = &rejected.kept_id {
                    entries.push(("keptId".to_owned(), JsonValue::String(kept_id.clone())));
                }
                JsonValue::Object(entries)
            })
            .collect();
        assert_eq!(
            canonical(&JsonValue::Array(rejected)),
            canonical(&JsonValue::Array(
                array(recorded_outcome, "rejected").to_vec()
            )),
            "{name}: rejections"
        );
        assert_eq!(
            JsonValue::Array(
                outcome
                    .superseded
                    .iter()
                    .map(|id| JsonValue::String(id.clone()))
                    .collect()
            ),
            JsonValue::Array(array(recorded_outcome, "superseded").to_vec()),
            "{name}: superseded ids"
        );

        // The files: byte for byte.
        let expected_files: BTreeMap<String, String> = array(case, "files")
            .iter()
            .map(|file| (text(file, "path").to_owned(), text(file, "body").to_owned()))
            .collect();
        let actual = recorded_files(dir.path());
        assert_eq!(
            actual.keys().collect::<Vec<_>>(),
            expected_files.keys().collect::<Vec<_>>(),
            "{name}: file set"
        );
        for (path, body) in &expected_files {
            assert_eq!(actual.get(path), Some(body), "{name}: the bytes of {path}");
        }
    }
}

/// The observe pipeline over the same script: a quiet turn holds, a
/// high-signal turn triggers, extraction persists, the journal records every
/// stage.
#[tokio::test]
async fn an_observe_turn_sequence_buffers_extracts_persists_and_journals() {
    let fixture = fixture();
    let case = array(&fixture, "cases")
        .iter()
        .find(|case| text(case, "name") == "duplicate-and-judge")
        .unwrap_or_else(|| panic!("the case is recorded"));
    FS_STORAGE_FACTORY.clear_all_static_caches();
    let dir = temp_dir("memory-observe-lane-");
    let storage = FS_STORAGE_FACTORY.create(dir.path());
    storage
        .ensure_directories()
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    seed_storage(&storage, array(case, "seeds")).await;
    let client = client_for(case);
    let at = text(&fixture, "at").to_owned();
    let now = move || at.clone();
    let mut buffer = memory_service::buffer::TurnBuffer::new({
        let at = text(&fixture, "at").to_owned();
        move || memory_core::temporal::parse_instant(&at).unwrap_or(0.0)
    });
    let policy = ObservePolicy {
        buffer: memory_service::buffer::BufferPolicy {
            buffer_max_turns: 8,
            buffer_max_minutes: 15.0,
            extraction_min_chars: 10.0,
            signal_words: None,
        },
        judge_enabled: true,
        semantic_dedup_threshold: 0.92,
        model_fast: "stub-fast".to_owned(),
        ..ObservePolicy::default()
    };
    let request = |content: &str, flush: bool| ObserveRequest {
        namespace: "main".to_owned(),
        namespaces: vec!["main".to_owned()],
        session_key: "s1".to_owned(),
        role: Role::User,
        content: content.to_owned(),
        flush,
        agent: None,
    };

    let alarms: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
    {
        let alarm = |stage: &str, error: &str| {
            alarms
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((stage.to_owned(), error.to_owned()));
        };
        let mut observer = Observer {
            storage: &storage,
            client: &client,
            buffer: &mut buffer,
            policy: &policy,
            data_dir: dir.path(),
            vectors: None,
            embeddings: None,
            now: &now,
            stage_alarm: Some(&alarm),
        };
        // A quiet turn below the floor holds; the second turn carries a high
        // signal and triggers.
        let held = observe(&mut observer, &request("hello", false))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(held, 0);
        let extracted = observe(
            &mut observer,
            &request("I decided we will ship the rewrite first", false),
        )
        .await
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(extracted, 1, "one fact written");
        // A flush with nothing buffered is an empty line, not an extraction.
        let flushed = observe(&mut observer, &request("", true))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(flushed, 0);
    }
    assert!(
        alarms
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
    );

    // The journal's stage sequence, oldest first.
    let lines = std::fs::read_to_string(memory_service::ingest_queue::journal_path_for(
        dir.path(),
        "main",
    ))
    .unwrap_or_else(|error| panic!("{error}"));
    let stages: Vec<String> = lines
        .split('\n')
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let entry = JsonValue::from_json_str(line).unwrap_or_else(|error| panic!("{error}"));
            let stage = entry
                .get("stage")
                .and_then(JsonValue::as_str)
                .unwrap_or_default();
            match (stage, entry.get("verdict").and_then(JsonValue::as_str)) {
                ("buffer", Some(verdict)) => format!("buffer:{verdict}"),
                _ => stage.to_owned(),
            }
        })
        .collect();
    assert_eq!(
        stages,
        vec![
            "observed".to_owned(),
            "buffer:below_min_chars".to_owned(),
            "observed".to_owned(),
            "buffer:queued".to_owned(),
            "extraction".to_owned(),
            "persist".to_owned(),
            "persist".to_owned(),
            "persist".to_owned(),
            "observed".to_owned(),
            "buffer:empty".to_owned(),
        ],
        "the stage sequence"
    );

    // The persisted bytes are the recorded ones.
    let expected_files: BTreeMap<String, String> = array(case, "files")
        .iter()
        .map(|file| (text(file, "path").to_owned(), text(file, "body").to_owned()))
        .collect();
    let actual = recorded_files(dir.path());
    for (path, body) in &expected_files {
        assert_eq!(actual.get(path), Some(body), "the bytes of {path}");
    }
}
