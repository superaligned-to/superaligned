//! The observe pipeline: one call per turn, and the flush it may trigger.
//!
//! Ported from `MemoryService.observe` in `apps/server/src/service.ts`.
//! The caller never manages extraction state: a turn is
//! journaled, offered to the keyed buffer, and — when a trigger fires — the
//! batch is extracted, persisted and journaled again, every stage's outcome
//! recorded so the summary derives from the file rather than a parallel
//! counter.
//!
//! What this port deliberately leaves to the modules that own them: the
//! correction ledger and its apply pass, the projection reindex, the
//! rule-proposal emission and the known-entity lookup. The first three are
//! not in this crate, and the fourth needs the graph store's entity view; the
//! call sites here pass an empty entity list, exactly as an empty store would.
//!
//! Settings are a snapshot: `ObservePolicy` is resolved once per call, the way
//! Node's `#policy()` resolves the settings store at the start of `observe`,
//! so an edit lands on the next turn and a call in flight keeps the policy it
//! started under.

use std::path::Path;

use memory_core::types::{MemoryCategory, MemoryFile};
use memory_store::port::StorageLike;

use crate::buffer::{AddReason, BufferPolicy, Role, TriggerDecision, Turn, TurnBuffer};
use crate::embeddings::Embeddings;
use crate::extraction::{ExtractOptions, ExtractionOutput, extract};
use crate::ingest_queue::{
    BufferInput, ExtractionInput, JournalEntry, ObservedInput, PersistInput, append_journal_entry,
    buffer_entry, extraction_entry, observed_entry, persist_entry, stage_error_entry,
};
use crate::llm::LlmClient;
use crate::persist::{
    PersistDeps, PersistJournalRecord, PersistRequest, VectorIndex, persist_facts,
};
use crate::sanitize::NeverStoreRule;

/// The policy one observe call runs under.
#[derive(Clone, Debug)]
pub struct ObservePolicy {
    pub buffer: BufferPolicy,
    pub extraction_instruction: String,
    pub judge_enabled: bool,
    /// The file's rules first, then the store's; the baseline credential
    /// shapes are code.
    pub never_store: Vec<NeverStoreRule>,
    pub semantic_dedup_threshold: f64,
    pub model_fast: String,
}

impl Default for ObservePolicy {
    fn default() -> Self {
        Self {
            buffer: BufferPolicy {
                buffer_max_turns: 8,
                buffer_max_minutes: 15.0,
                extraction_min_chars: 80.0,
                signal_words: None,
            },
            extraction_instruction: crate::extraction::extraction_instruction(),
            judge_enabled: true,
            never_store: Vec::new(),
            semantic_dedup_threshold: 0.92,
            model_fast: String::new(),
        }
    }
}

/// One observation request.
#[derive(Clone, Debug)]
pub struct ObserveRequest {
    /// The namespace written.
    pub namespace: String,
    /// The tier's read set (the namespace written, plus the shared one under
    /// private scope).
    pub namespaces: Vec<String>,
    pub session_key: String,
    pub role: Role,
    pub content: String,
    /// A session-end flush: drains what is buffered even with no content.
    pub flush: bool,
    /// `<machine>/<harness>` of the writing agent; set on private writes only.
    pub agent: Option<String>,
}

/// The stage-error hook: journaled first, then handed to the alarm sender.
pub type StageAlarm<'a> = &'a (dyn Fn(&str, &str) + Send + Sync);

/// The observer's dependencies. `S` is the concrete store:
/// `StorageLike` answers `impl Future` and is not object-safe.
pub struct Observer<'a, S: StorageLike> {
    pub storage: &'a S,
    pub client: &'a LlmClient,
    pub buffer: &'a mut TurnBuffer,
    pub policy: &'a ObservePolicy,
    pub data_dir: &'a Path,
    pub vectors: Option<&'a dyn VectorIndex>,
    pub embeddings: Option<&'a dyn Embeddings>,
    pub now: &'a (dyn Fn() -> String + Sync),
    /// The stage-error alarm (the ingest evaluator's own alarms run on the
    /// scheduler).
    pub stage_alarm: Option<StageAlarm<'a>>,
}

/// `observe`: the whole turn path. `Err` is a stage failure the caller should
/// surface (it has already been journaled and alarmed).
pub async fn observe<S: StorageLike>(
    observer: &mut Observer<'_, S>,
    request: &ObserveRequest,
) -> Result<usize, String> {
    let policy = observer.policy;
    let key = format!("{}\u{0}{}", request.namespace, request.session_key);
    let explicit = request.flush;
    let observation_id = uuid::Uuid::new_v4().to_string();
    let at = (observer.now)();

    let observed = observed_entry(&ObservedInput {
        at: Some(at.clone()),
        namespace: request.namespace.clone(),
        session_key: request.session_key.clone(),
        observation_id: observation_id.clone(),
        role: Some(request.role.as_str().to_owned()),
        content: Some(request.content.clone()),
        never_store: policy.never_store.clone(),
        token_id: None,
    });
    append_journal_entry(observer.data_dir, &observed).await;

    let stamp = |verdict: &str, content: Option<&str>, buffered: Option<i64>| BufferInput {
        at: Some(at.clone()),
        namespace: request.namespace.clone(),
        session_key: request.session_key.clone(),
        observation_id: observation_id.clone(),
        verdict: verdict.to_owned(),
        content: content.map(str::to_owned),
        buffered,
        never_store: policy.never_store.clone(),
    };

    // A flush with no content drains what is already buffered; adding an empty
    // turn would feed extraction a turn nobody took.
    if !memory_core::js_text::js_trim(&request.content).is_empty() {
        let result = observer
            .buffer
            .add(
                &key,
                Turn {
                    role: request.role,
                    content: request.content.clone(),
                    at: at.clone(),
                    token_id: None,
                },
                &policy.buffer,
                Some(&observation_id),
            )
            .map_err(|error| error.message().to_owned())?;
        if result.decision != TriggerDecision::ExtractNow && !explicit {
            let verdict = if result.reason == AddReason::BelowMinChars {
                "below_min_chars"
            } else {
                "held"
            };
            append_journal_entry(
                observer.data_dir,
                &buffer_entry(&stamp(
                    verdict,
                    Some(&request.content),
                    Some(result.buffered as i64),
                )),
            )
            .await;
            return Ok(0);
        }
    } else if !explicit {
        append_journal_entry(
            observer.data_dir,
            &buffer_entry(&stamp("empty", None, None)),
        )
        .await;
        return Ok(0);
    }

    // A session-end flush arrives whether or not the session left anything
    // behind. With nothing buffered there is nothing to queue, which is not
    // the fingerprint suppression `deduped` names.
    if observer.buffer.size(&key) == 0 {
        append_journal_entry(
            observer.data_dir,
            &buffer_entry(&stamp("empty", None, None)),
        )
        .await;
        return Ok(0);
    }
    if !observer.buffer.should_queue(&key, explicit) {
        append_journal_entry(
            observer.data_dir,
            &buffer_entry(&stamp(
                "deduped",
                Some(&request.content),
                Some(observer.buffer.size(&key) as i64),
            )),
        )
        .await;
        return Ok(0);
    }

    // The buffer drained turns from every observe call since the last flush,
    // so what follows belongs to a batch rather than to this observation.
    let batch_id = uuid::Uuid::new_v4().to_string();
    let observation_ids = observer.buffer.observation_ids(&key).to_vec();
    append_journal_entry(
        observer.data_dir,
        &buffer_entry(&stamp(
            "queued",
            None,
            Some(observer.buffer.size(&key) as i64),
        )),
    )
    .await;

    let turns = observer.buffer.borrow(&key);
    let batch = ExtractionInput {
        at: Some(at.clone()),
        namespace: request.namespace.clone(),
        session_key: request.session_key.clone(),
        observation_id: observation_id.clone(),
        batch_id: batch_id.clone(),
        observation_ids: observation_ids.clone(),
        facts: 0,
        corrections: 0,
        model: policy.model_fast.clone(),
        latency_ms: 0,
    };

    let started = std::time::Instant::now();
    let output = match extract(
        observer.client,
        &turns,
        &ExtractOptions {
            known_entities: Vec::new(),
            instruction: Some(policy.extraction_instruction.clone()),
        },
    )
    .await
    {
        Ok(output) => output,
        Err(error) => {
            let failed = ExtractionInput {
                latency_ms: elapsed_ms(started),
                ..batch.clone()
            };
            let entry = stage_error_entry(&failed, "extraction", &error.message);
            journal_stage_error(observer, &entry, "extraction", &error.message).await;
            return Err(error.message);
        }
    };
    append_journal_entry(
        observer.data_dir,
        &extraction_entry(&ExtractionInput {
            facts: output.facts.len() as i64,
            corrections: output.corrections.len() as i64,
            latency_ms: elapsed_ms(started),
            ..batch.clone()
        }),
    )
    .await;

    let persist_started = std::time::Instant::now();
    let mut records: Vec<PersistJournalRecord> = Vec::new();
    let outcome = {
        let mut sink = |record: PersistJournalRecord| records.push(record);
        persist_facts(
            &PersistDeps {
                categories: None,
                judge_fragment: None,
                storage: observer.storage,
                client: observer.client,
                vectors: observer.vectors,
                embeddings: observer.embeddings,
                never_store: policy.never_store.clone(),
                semantic_dedup_threshold: policy.semantic_dedup_threshold,
                importance_threshold: None,
                judge_enabled: Some(policy.judge_enabled),
                now: observer.now,
            },
            &PersistRequest {
                facts: output.facts.clone(),
                namespace: request.namespace.clone(),
                namespaces: request.namespaces.clone(),
                agent: request.agent.clone(),
                session_key: request.session_key.clone(),
                source: "observe".to_owned(),
                document_ref: None,
                chunk_hash: None,
                observed_at: turns.last().map(|t| t.at.clone()),
            },
            &mut sink,
        )
        .await
    };
    // The sink collects and the lines land after `persistFacts` returns: the
    // persist records keep their per-fact order, and nothing else appends to
    // the file in between.
    for record in records {
        append_journal_entry(
            observer.data_dir,
            &persist_entry(&PersistInput {
                at: Some((observer.now)()),
                namespace: request.namespace.clone(),
                session_key: request.session_key.clone(),
                observation_id: observation_id.clone(),
                batch_id: batch_id.clone(),
                observation_ids: observation_ids.clone(),
                verdict: record.verdict.clone(),
                content: Some(record.content.clone()),
                detail: record.detail.clone(),
                kept_id: record.kept_id.clone(),
                memory_id: record.memory_id.clone(),
                never_store: policy.never_store.clone(),
            }),
        )
        .await;
    }
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let failed = ExtractionInput {
                latency_ms: elapsed_ms(persist_started),
                ..batch.clone()
            };
            let entry = stage_error_entry(&failed, "persist", &error);
            journal_stage_error(observer, &entry, "persist", &error).await;
            return Err(error);
        }
    };

    observer.buffer.take(&key);
    Ok(outcome.written.len())
}

async fn journal_stage_error<S: StorageLike>(
    observer: &Observer<'_, S>,
    entry: &JournalEntry,
    stage: &str,
    error: &str,
) {
    append_journal_entry(observer.data_dir, entry).await;
    if let Some(alarm) = observer.stage_alarm {
        alarm(stage, error);
    }
}

fn elapsed_ms(started: std::time::Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// The written memories of one observe batch, for callers that need more than
/// the count.
#[derive(Clone, Debug, Default)]
pub struct ObserveOutcome {
    pub extracted: usize,
    pub written: Vec<MemoryFile>,
}

/// The category of an extracted fact, for callers reading the output.
#[must_use]
pub fn fact_category(fact: &crate::extraction::ExtractedFact) -> MemoryCategory {
    MemoryCategory::parse(&fact.category).unwrap_or(MemoryCategory::Fact)
}

/// The extraction output shape the observe path journals.
#[must_use]
pub fn journal_counts(output: &ExtractionOutput) -> (i64, i64) {
    (output.facts.len() as i64, output.corrections.len() as i64)
}
