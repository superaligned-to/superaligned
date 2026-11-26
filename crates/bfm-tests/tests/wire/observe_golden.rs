//! The write-path golden lane: persist.
//!
//! `fixtures/ingest/persist-cases.json` is recorded from the reference
//! implementation. Each case runs the real Node write path against a throwaway
//! store with a seeded corpus and a stub client; the lane replays it through
//! the Rust path:
//!
//! - the queue records the sink received, in order (verdict, content,
//!   detail, kept id, memory id);
//! - the outcome (written ids, rejections, superseded ids);
//! - every memory file afterwards, byte for byte — the frontmatter writer and
//!   the layout are the frozen format.
//!

#![recursion_limit = "256"]

use std::collections::BTreeMap;
use std::sync::Arc;

use bfm_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in,
    sealed_to_memory_write,
};
use bfm_service::persist::{
    PersistDeps, PersistLogRecord, PersistRequest, Provenance, persist_facts,
};
use bfm_service::sanitize::parse_never_store;
use bfm_store::port::StorageLike;
use bfm_store::postgres::PostgresStorage;
use bfm_tests::temp_dir;
use bfm_worker::extraction::ExtractedFact;
use bfm_worker::llm::{
    CompletionResult, LlmClient, LlmError, LlmOptions, Transport, TransportFuture,
    TransportRequest, create_llm_client,
};
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../fixtures/ingest/persist-cases.json");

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
        other => other.clone(),
    }
}

fn fact_of(value: &Value) -> ExtractedFact {
    // The fixture's fact shape is the schema's output; map it field by field
    // (the structured attributes arrive as a JSON object).
    ExtractedFact {
        content: text(value, "content").to_owned(),
        category: text(value, "category").to_owned(),
        subject: option_str(value, "subject"),
        confidence: value.get("confidence").and_then(Value::as_f64),
        entity_ref: option_str(value, "entityRef"),
        structured_attributes: value
            .get("structuredAttributes")
            .and_then(Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .map(|(key, item)| (key.clone(), item.as_str().unwrap_or_default().to_owned()))
                    .collect()
            }),
        tags: value.get("tags").and_then(Value::as_array).map(|items| {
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

fn option_str(value: &Value, key: &str) -> Option<String> {
    match value.get(key) {
        Some(Value::String(text)) => Some(text.clone()),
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

fn client_for(case: &Value) -> LlmClient {
    // The recorded `extraction` is the persist recorder's empty answer (it
    // drives `persistFacts` directly); an observe run extracts the same facts
    // the persist case was handed, so the stub's extraction answer is built
    // from them unless the fixture carries one.
    let recorded_extraction = field(case, "extraction");
    let extraction = match recorded_extraction.get("facts").and_then(Value::as_array) {
        Some(facts) if !facts.is_empty() => recorded_extraction.to_string(),
        _ => Value::Object(
            vec![
                (
                    "facts".to_owned(),
                    Value::Array(array(case, "facts").to_vec()),
                ),
                ("corrections".to_owned(), Value::Array(Vec::new())),
            ]
            .into_iter()
            .collect(),
        )
        .to_string(),
    };
    let verdicts: Vec<String> = array(case, "verdicts")
        .iter()
        .map(|value| value.to_string())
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

async fn seed_storage<S: StorageLike>(storage: &S, seeds: &[Value]) {
    // The seeds are written through the same envelope composer the generator
    // used.
    for seed in seeds {
        if let Some(at) = seed.get("at") {
            let _ = at;
        }
        let envelope = compose_memory_envelope_in(
            &MemoryWriteInput {
                content: text(seed, "content").to_owned(),
                category: text(seed, "category").to_owned(),
                source: "seed".to_owned(),
                namespace: seed
                    .get("namespace")
                    .and_then(Value::as_str)
                    .unwrap_or("main")
                    .to_owned(),
                entity_ref: option_str(seed, "entityRef"),
                structured_attributes: seed
                    .get("structuredAttributes")
                    .and_then(Value::as_object)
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
            &bfm_tests::vocab(),
        )
        .unwrap_or_else(|error| panic!("{error}"));
        storage
            .write_memory(sealed_to_memory_write(&envelope))
            .await
            .unwrap_or_else(|error| panic!("{error}"));
    }
}

async fn recorded_files(storage: &PostgresStorage) -> BTreeMap<String, String> {
    let files = storage
        .read_all_memories(None)
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    files
        .into_iter()
        .map(|file| {
            let path = bfm_store::locator::memory_locator_for(&file.frontmatter)
                .unwrap_or_else(|error| panic!("{error}"));
            (
                path,
                bfm_core::frontmatter::serialize_memory(&file.frontmatter, &file.content),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_recorded_persist_cases_replay() {
    let fixture = fixture();
    for case in array(&fixture, "cases") {
        let name = text(case, "name");
        let dir = temp_dir("memory-persist-lane-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        seed_storage(&storage, array(case, "seeds")).await;

        let client = client_for(case);
        let never_store = match case.get("neverStoreText").and_then(Value::as_str) {
            Some(text) => parse_never_store(text).unwrap_or_else(|error| panic!("{name}: {error}")),
            None => Vec::new(),
        };
        let facts: Vec<ExtractedFact> = array(case, "facts").iter().map(fact_of).collect();
        let at = text(&fixture, "at").to_owned();
        let now = move || at.clone();
        let mut records: Vec<PersistLogRecord> = Vec::new();
        let outcome = persist_facts(
            &PersistDeps {
                vocab: &bfm_tests::vocab(),
                judge_fragment: None,
                storage: &storage,
                vectors: None,
                embeddings: None,
                never_store,
                semantic_dedup_threshold: 0.92,
                importance_threshold: case.get("importanceThreshold").and_then(Value::as_f64),
                judge: Some(&bfm_worker::judge::LlmJudge(&client)),
                now: &now,
            },
            &PersistRequest {
                workspace: None,
                facts,
                namespace: "main".to_owned(),
                namespaces: case
                    .get("namespaces")
                    .and_then(Value::as_array)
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
                provenance: Provenance::default(),
                actor: None,
                turns: Vec::new(),
            },
            &mut |record| records.push(record),
        )
        .await
        .unwrap_or_else(|error| panic!("{name}: {error}"));

        // The queue records, in order.
        let recorded: Vec<Value> = records
            .iter()
            .map(|record| {
                let mut entries = vec![
                    ("verdict".to_owned(), Value::String(record.verdict.clone())),
                    ("content".to_owned(), Value::String(record.content.clone())),
                ];
                if let Some(detail) = &record.detail {
                    entries.push(("detail".to_owned(), Value::String(detail.clone())));
                }
                if let Some(kept_id) = &record.kept_id {
                    entries.push(("keptId".to_owned(), Value::String(kept_id.clone())));
                }
                if let Some(memory_id) = &record.memory_id {
                    entries.push(("memoryId".to_owned(), Value::String(memory_id.clone())));
                }
                Value::Object(entries.into_iter().collect())
            })
            .collect();
        assert_eq!(
            canonical(&Value::Array(recorded)),
            canonical(&Value::Array(array(case, "queue").to_vec())),
            "{name}: queue records"
        );

        // The outcome.
        let recorded_outcome = field(case, "outcome");
        let written: Vec<String> = outcome
            .written
            .iter()
            .filter_map(|file| file.frontmatter.id().map(str::to_owned))
            .collect();
        assert_eq!(
            Value::Array(written.into_iter().map(Value::String).collect()),
            Value::Array(array(recorded_outcome, "written").to_vec()),
            "{name}: written ids"
        );
        let rejected: Vec<Value> = outcome
            .rejected
            .iter()
            .map(|rejected| {
                let mut entries = vec![
                    (
                        "content".to_owned(),
                        Value::String(rejected.content.clone()),
                    ),
                    ("reason".to_owned(), Value::String(rejected.reason.clone())),
                    ("detail".to_owned(), Value::String(rejected.detail.clone())),
                ];
                if let Some(kept_id) = &rejected.kept_id {
                    entries.push(("keptId".to_owned(), Value::String(kept_id.clone())));
                }
                Value::Object(entries.into_iter().collect())
            })
            .collect();
        assert_eq!(
            canonical(&Value::Array(rejected)),
            canonical(&Value::Array(array(recorded_outcome, "rejected").to_vec())),
            "{name}: rejections"
        );
        assert_eq!(
            Value::Array(
                outcome
                    .superseded
                    .iter()
                    .map(|id| Value::String(id.clone()))
                    .collect()
            ),
            Value::Array(array(recorded_outcome, "superseded").to_vec()),
            "{name}: superseded ids"
        );

        let expected_files: BTreeMap<String, String> = array(case, "files")
            .iter()
            .map(|file| (text(file, "path").to_owned(), text(file, "body").to_owned()))
            .collect();
        let actual = recorded_files(&storage).await;
        assert_eq!(
            actual.keys().collect::<Vec<_>>(),
            expected_files.keys().collect::<Vec<_>>(),
            "{name}: file set"
        );
        for (path, body) in &expected_files {
            let got = actual
                .get(path)
                .map(|b| bfm_core::frontmatter::parse_memory(b));
            assert_eq!(
                got,
                Some(bfm_core::frontmatter::parse_memory(body)),
                "{name}: the record at {path}"
            );
        }
    }
}
