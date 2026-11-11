use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use memory_core::access::AccessContext;
use memory_core::correction::detect_correction;
use memory_core::entity_alias::{AliasEntry, AliasTable};
use memory_core::js_text::js_trim;
use memory_core::temporal::parse_instant;
use memory_core::types::MemoryFile;
use memory_store::pending::{PendingError, queue_pending_journal, with_pending_turns};
use memory_store::port::{StorageLike, StoreError};

use crate::agent::extract::draft::NoteCorrection;
use crate::agent::extract::lookup::Snapshot;
use crate::agent::extract::run::{Extracted, ToolOptions, extract_via_tools};
use crate::agent::extract::vocab::Vocab;
use crate::agent_identity::AgentIdentity;
use crate::buffer::{AddReason, Role, TriggerDecision, Turn};
use crate::correction_apply::{
    CorrectionApplyDeps, CorrectionApplyOutcome, CorrectionSuccessorFact, DetectedBatchCorrection,
    NoteCorrectionInput, apply_detected_correction, apply_note_correction,
};
use crate::correction_ledger::{CorrectionEvent, record_correction};
use crate::costs::with_cost_stage;
use crate::entity_alias::{commit_alias_book, read_alias_log, read_alias_table_for_namespaces};
use crate::extraction::{ExtractedCorrection, ExtractedFact};
use crate::fault::Fault;
use crate::ingest_queue::{
    BufferInput, ExtractionInput, JournalEntry, ObservedInput, PersistInput, buffer_entry,
    extraction_entry, observed_entry, persist_entry, stage_error_entry,
};
use crate::llm::TransportFuture;
use crate::persist::{PersistDeps, PersistJournalRecord, PersistRequest, persist_facts};
use crate::sanitize::screen_content;
use crate::sources;
use memory_core::source_turn::SourceTurn;

use super::MemoryService;
use super::agent::{RecallOverrides, resolve_agent_settings};
use super::buffer::PendingEntry;
use super::policy::{IngestPolicy, categories_of, vocabulary_for};

use super::vectors::{ArmedSearch, VectorHalf, arm_one, read_set_vectors, snapshot};
use super::write::tag_of;

#[derive(Clone, Debug)]
pub struct ObserveRequest {
    pub session_key: String,
    pub role: Role,
    pub content: String,
    pub flush: bool,
    pub agent: Option<AgentIdentity>,
    pub observed_at: Option<String>,
    pub turn_id: Option<String>,
    /// The repository or directory the session works in; memories drawn
    /// from the turn carry it.
    pub workspace: Option<String>,
}

fn observation_id_of(namespace: &str, req: &ObserveRequest, now: &str) -> String {
    let id = match &req.turn_id {
        Some(t) => format!("{namespace}\0{}\0id\0{t}", req.session_key),
        None => format!(
            "{namespace}\0{}\0{}\0{}\0{}",
            req.session_key,
            req.role.as_str(),
            req.observed_at.as_deref().unwrap_or(now),
            req.content
        ),
    };
    let hex = crate::random::sha256_hex(&id);
    uuid::Uuid::parse_str(&hex[..32])
        .map(|u| u.to_string())
        .unwrap_or(hex)
}

type Stamp<'a> = dyn Fn(&str, Option<&str>, Option<i64>) -> BufferInput + Sync + 'a;

struct Pending {
    detected: memory_core::correction::DetectedCorrection,
    emitted: Option<ExtractedCorrection>,
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub async fn observes(&self, context: &AccessContext<'_>, event: Option<&str>) -> bool {
        let Some(ev) = event else {
            return true;
        };
        let eff = self.settings.read().await;
        resolve_agent_settings(&eff, context.token_id, &RecallOverrides::default())
            .observe_events
            .iter()
            .any(|e| e == ev)
    }

    pub async fn observe(
        &self,
        context: &AccessContext<'_>,
        req: &ObserveRequest,
    ) -> Result<usize, Fault> {
        if let Some(at) = &req.observed_at
            && parse_instant(at).is_none()
        {
            return Err(Fault::bad_request(
                "observedAt must be an ISO 8601 timestamp",
            ));
        }
        self.refresh().await?;
        let namespace = context.write_namespace.to_owned();
        let key = format!("{namespace}\u{0}{}", req.session_key);
        self.remember_writer(&key, context, req);
        let policy = self.ingest_policy().await?;
        let at = self.now();
        let observation_id = observation_id_of(&namespace, req, &at);
        let has_text = !js_trim(&req.content).is_empty();
        let dup = has_text && {
            if let Err(e) = self.sources.load(&self.data_dir, &namespace).await {
                eprintln!("memory: source turns not loaded namespace={namespace} reason={e}");
            }
            self.sources
                .has(&namespace, &sources::turn_id(&observation_id))
        };
        if dup && !req.flush {
            return Ok(0);
        }
        let stamp = |verdict: &str, content: Option<&str>, buffered: Option<i64>| BufferInput {
            at: Some(at.clone()),
            namespace: namespace.clone(),
            session_key: req.session_key.clone(),
            observation_id: observation_id.clone(),
            verdict: verdict.to_owned(),
            content: content.map(str::to_owned),
            buffered,
            never_store: policy.never_store.clone(),
        };

        if !dup {
            self.journal(observed_entry(&ObservedInput {
                at: Some(at.clone()),
                namespace: namespace.clone(),
                session_key: req.session_key.clone(),
                observation_id: observation_id.clone(),
                role: Some(req.role.as_str().to_owned()),
                content: Some(req.content.clone()),
                never_store: policy.never_store.clone(),
                token_id: Some(context.token_id.to_owned()),
            }))
            .await;
            self.record_turn(
                SourceTurn {
                    id: sources::turn_id(&observation_id),
                    namespace: namespace.clone(),
                    session_key: req.session_key.clone(),
                    pos: 0,
                    role: req.role.as_str().to_owned(),
                    at: req.observed_at.clone().unwrap_or_else(|| self.now()),
                    text: req.content.clone(),
                },
                &policy.never_store,
            )
            .await;
        }

        let wanted = dup
            || self
                .pending(
                    &key,
                    &policy,
                    self.buffer_turn(context, req, &key, &policy, &observation_id, &stamp),
                )
                .await?;
        if !wanted {
            return Ok(0);
        }

        let _gate = self.buffer.gate(&key).await;
        let Some((turns, observation_ids)) = self
            .pending(&key, &policy, self.begin_batch(req, &key, &stamp))
            .await?
        else {
            return Ok(0);
        };
        let n = turns.len();
        let done = Box::pin(self.extract_batch(
            context,
            req,
            observation_id.clone(),
            at.clone(),
            turns,
            observation_ids,
        ))
        .await;
        let failed = done.is_err();
        self.pending(&key, &policy, async {
            let mut buf = self.buffer.lock();
            if failed {
                buf.discard(&key, &observation_id);
            } else {
                buf.consume(&key, n);
            }
            Ok::<(), Fault>(())
        })
        .await?;
        done
    }

    async fn pending<T: Send>(
        &self,
        key: &str,
        policy: &IngestPolicy,
        work: impl Future<Output = Result<T, Fault>> + Send,
    ) -> Result<T, Fault> {
        let rules = policy.never_store.clone();
        let outcome = Box::pin(with_pending_turns(
            &self.data_dir,
            key,
            self.buffer.as_ref(),
            move |entry: &mut PendingEntry| {
                entry
                    .turns
                    .retain(|t| screen_content(&t.content, &rules).store);
                !entry.turns.is_empty()
            },
            work,
            |item: Box<dyn Any + Send>| async move {
                if let Ok(entry) = item.downcast::<JournalEntry>() {
                    self.send_journal(*entry).await;
                }
            },
        ))
        .await;
        outcome.map_err(|err| match err.downcast::<Fault>() {
            Ok(fault) => *fault,
            Err(other) => describe(other),
        })
    }

    async fn buffer_turn(
        &self,
        context: &AccessContext<'_>,
        req: &ObserveRequest,
        key: &str,
        policy: &IngestPolicy,
        observation_id: &str,
        stamp: &Stamp<'_>,
    ) -> Result<bool, Fault> {
        let has_text = !js_trim(&req.content).is_empty();
        if has_text {
            let added = self
                .buffer
                .lock()
                .add(
                    key,
                    Turn {
                        role: req.role,
                        content: req.content.clone(),
                        at: req.observed_at.clone().unwrap_or_else(|| self.now()),
                        token_id: Some(context.token_id.to_owned()),
                    },
                    &policy.buffer,
                    Some(observation_id),
                )
                .map_err(|e| Fault::internal(e.message().to_owned()))?;
            if added.decision != TriggerDecision::ExtractNow && !req.flush {
                let verdict = if added.reason == AddReason::BelowMinChars {
                    "below_min_chars"
                } else {
                    "held"
                };
                self.journal(buffer_entry(&stamp(
                    verdict,
                    Some(&req.content),
                    Some(added.buffered as i64),
                )))
                .await;
                return Ok(false);
            }
        } else if !has_text && !req.flush {
            self.journal(buffer_entry(&stamp("empty", None, None)))
                .await;
            return Ok(false);
        }
        Ok(true)
    }

    async fn begin_batch(
        &self,
        req: &ObserveRequest,
        key: &str,
        stamp: &Stamp<'_>,
    ) -> Result<Option<(Vec<Turn>, Vec<String>)>, Fault> {
        let size = self.buffer.lock().size(key);
        if size == 0 {
            self.journal(buffer_entry(&stamp("empty", None, None)))
                .await;
            return Ok(None);
        }
        if !self.buffer.lock().should_queue(key, req.flush) {
            self.journal(buffer_entry(&stamp(
                "deduped",
                Some(&req.content),
                Some(size as i64),
            )))
            .await;
            return Ok(None);
        }
        let observation_ids = self.buffer.lock().observation_ids(key).to_vec();
        self.journal(buffer_entry(&stamp("queued", None, Some(size as i64))))
            .await;
        let turns = self.buffer.lock().borrow(key);
        Ok(Some((turns, observation_ids)))
    }

    pub(crate) async fn journal(&self, entry: JournalEntry) {
        if queue_pending_journal(entry.clone()) {
            return;
        }
        self.send_journal(entry).await;
    }

    async fn send_journal(&self, entry: JournalEntry) {
        let stage = entry.stage.clone();
        if let Err(reason) = (self.sink)(entry).await {
            eprintln!("memory: ingest queue entry dropped stage={stage} reason={reason}");
        }
    }

    async fn extraction_inputs(
        &self,
        namespace: &str,
        namespaces: &[String],
    ) -> Result<(AliasTable, Vec<AliasEntry>, Vec<MemoryFile>), Fault> {
        let table = read_alias_table_for_namespaces(&self.data_dir, namespaces).await?;
        let entries = read_alias_log(&self.data_dir, namespace).await?;
        let mut files: Vec<MemoryFile> = Vec::new();

        for ns in namespaces {
            files.extend(self.storage.read_all_memories(Some(ns)).await?);
        }

        Ok((table, entries, files))
    }

    async fn extract_batch(
        &self,
        context: &AccessContext<'_>,
        req: &ObserveRequest,
        observation_id: String,
        at: String,
        turns: Vec<Turn>,
        observation_ids: Vec<String>,
    ) -> Result<usize, Fault> {
        let now = || self.now();
        let namespace = context.write_namespace.to_owned();
        let namespaces = context.read_namespaces.to_vec();
        let agent = tag_of(req.agent.as_ref());
        let vocabulary = vocabulary_for(&self.cfg, &namespace).map_err(Fault::internal)?;
        let policy = IngestPolicy {
            categories: categories_of(&vocabulary).map_err(Fault::internal)?,
            judge_fragment: vocabulary.instructions.judge.clone(),
            ..self.ingest_policy().await?
        };
        let batch_id = uuid::Uuid::new_v4().to_string();
        let batch = ExtractionInput {
            at: Some(at.clone()),
            namespace: namespace.clone(),
            session_key: req.session_key.clone(),
            observation_id: observation_id.clone(),
            batch_id: batch_id.clone(),
            observation_ids: observation_ids.clone(),
            facts: 0,
            corrections: 0,
            model: policy.model_fast.clone(),
            latency_ms: 0,
        };
        let started = (self.clock.wall_ms)();
        let elapsed = |from: f64| ((self.clock.wall_ms)() - from) as i64;

        let (table, entries, files) = match self.extraction_inputs(&namespace, &namespaces).await {
            Ok(inputs) => inputs,
            Err(fault) => {
                return self
                    .fail_stage("extraction", &batch, elapsed(started), fault)
                    .await;
            }
        };
        let extracted = with_cost_stage(
            "extraction",
            extract_via_tools(
                &self.client,
                &turns,
                ToolOptions {
                    guidance: policy.guidance.clone(),
                    vocab: Arc::new(Vocab::new(&vocabulary)),
                    lookup: Arc::new(Snapshot::build(
                        &files,
                        table,
                        (self.clock.wall_ms)(),
                        &namespace,
                    )),
                    aliases: entries,
                    batch: batch_id.clone(),
                    at: at.clone(),
                    timeout_ms: u64::from(self.cfg.llm_timeout_ms),
                    limits: None,
                },
            ),
        )
        .await;
        let Extracted {
            output,
            corrections: id_corrections,
            book,
            ..
        } = match extracted {
            Ok(done) => done,
            Err(err) => {
                return self
                    .fail_stage(
                        "extraction",
                        &batch,
                        elapsed(started),
                        Fault::internal(err.message),
                    )
                    .await;
            }
        };
        self.journal(extraction_entry(&ExtractionInput {
            facts: output.facts.len() as i64,
            corrections: id_corrections.len() as i64,
            latency_ms: elapsed(started),
            ..batch.clone()
        }))
        .await;

        let persist_started = (self.clock.wall_ms)();
        let wiring = match self.embeddings.as_deref() {
            None => None,
            Some(emb) => Some(
                read_set_vectors(&self.data_dir, &namespace, &namespaces, emb)
                    .map_err(Fault::internal)?,
            ),
        };
        let mut records: Vec<PersistJournalRecord> = Vec::new();
        let persisted = {
            let mut sink = |record: PersistJournalRecord| records.push(record);
            persist_facts(
                &PersistDeps {
                    categories: Some(&policy.categories),
                    judge_fragment: policy.judge_fragment.as_deref(),
                    storage: &*self.storage,
                    client: &self.client,
                    vectors: wiring
                        .as_ref()
                        .map(|v| v as &dyn crate::persist::VectorIndex),
                    embeddings: self.embeddings.as_deref(),
                    never_store: policy.never_store.clone(),
                    semantic_dedup_threshold: policy.semantic_dedup_threshold,
                    importance_threshold: None,
                    judge_enabled: Some(policy.judge_enabled),
                    now: &now,
                },
                &PersistRequest {
                    workspace: req.workspace.clone(),
                    facts: crate::extraction::anchor_dates(output.facts.clone(), &turns),
                    namespace: namespace.clone(),
                    namespaces: namespaces.clone(),
                    agent,
                    session_key: req.session_key.clone(),
                    source: "observe".to_owned(),
                    document_ref: None,
                    chunk_hash: None,
                    observed_at: turns.last().map(|t| t.at.clone()),
                    turns: self.batch_turns(
                        &namespace,
                        &observation_ids,
                        &turns,
                        &policy.never_store,
                    ),
                },
                &mut sink,
            )
            .await
        };
        for record in records {
            self.journal(persist_entry(&PersistInput {
                at: Some(self.now()),
                namespace: namespace.clone(),
                session_key: req.session_key.clone(),
                observation_id: observation_id.clone(),
                batch_id: batch_id.clone(),
                observation_ids: observation_ids.clone(),
                verdict: record.verdict.clone(),
                content: Some(record.content.clone()),
                detail: record.detail.clone(),
                kept_id: record.kept_id.clone(),
                memory_id: record.memory_id.clone(),
                never_store: policy.never_store.clone(),
            }))
            .await;
        }
        let outcome = match persisted {
            Ok(outcome) => outcome,
            Err(msg) => {
                return self
                    .fail_stage(
                        "persist",
                        &batch,
                        elapsed(persist_started),
                        Fault::internal(msg),
                    )
                    .await;
            }
        };

        commit_alias_book(&self.data_dir, &namespace, &book).await?;

        let pending = self
            .record_corrections(&namespace, &req.session_key, &turns, &output.corrections)
            .await?;
        let eff = self.settings.read().await;
        let applied = if (!pending.is_empty() || !id_corrections.is_empty())
            && eff.flag("corrections_enabled")
        {
            self.apply_corrections(
                context,
                &policy,
                &req.session_key,
                &outcome.written,
                &pending,
                &id_corrections,
                eff.num("correction_confidence_floor"),
            )
            .await?
        } else {
            false
        };
        if applied || !outcome.written.is_empty() {
            self.reindex(&namespace).await;
        }
        Ok(outcome.written.len())
    }

    async fn fail_stage(
        &self,
        stage: &str,
        batch: &ExtractionInput,
        latency_ms: i64,
        fault: Fault,
    ) -> Result<usize, Fault> {
        let failed = ExtractionInput {
            latency_ms,
            ..batch.clone()
        };
        self.journal(stage_error_entry(&failed, stage, fault.message()))
            .await;
        Err(fault)
    }

    async fn record_corrections(
        &self,
        namespace: &str,
        session_key: &str,
        turns: &[Turn],
        emitted: &[ExtractedCorrection],
    ) -> Result<Vec<Pending>, Fault> {
        let mut detections = Vec::new();
        for turn in turns {
            if turn.role != Role::User {
                continue;
            }
            if let Some(detected) = detect_correction(&turn.content) {
                detections.push((detected, turn.token_id.clone()));
            }
        }
        if detections.is_empty() {
            return Ok(Vec::new());
        }
        let proposal = if detections.len() == 1 && emitted.len() == 1 {
            Some(emitted[0].corrected_assertion.clone())
        } else {
            None
        }
        .filter(|p| !p.is_empty());
        for (detected, token_id) in &detections {
            let mut event = CorrectionEvent {
                at: self.now(),
                namespace: namespace.to_owned(),
                kind: "detected".to_owned(),
                trigger: detected.trigger.clone(),
                polarity: Some(detected.polarity.as_str().to_owned()),
                confidence: Some(detected.confidence),
                target_hint: Some(detected.target_hint.clone()),
                token_id: token_id.clone(),
                session_key: Some(session_key.to_owned()),
                proposal: proposal.clone(),
                ..CorrectionEvent::default()
            };
            event.superseded_id = None;
            record_correction(&self.data_dir, &event).await;
        }
        Ok(detections
            .into_iter()
            .map(|(detected, _)| Pending {
                detected,
                emitted: proposal.as_ref().and_then(|_| emitted.first().cloned()),
            })
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_corrections(
        &self,
        context: &AccessContext<'_>,
        policy: &IngestPolicy,
        session_key: &str,
        written: &[MemoryFile],
        pending: &[Pending],
        by_id: &[NoteCorrection],
        floor: f64,
    ) -> Result<bool, Fault> {
        let namespace = context.write_namespace.to_owned();
        let snap = snapshot(&*self.storage, std::slice::from_ref(&namespace)).await?;
        let mut vectors: HashMap<String, VectorHalf> = HashMap::new();
        for item in pending {
            let hint = item
                .emitted
                .as_ref()
                .map_or(item.detected.target_hint.as_str(), |e| {
                    e.target_hint.as_str()
                });
            vectors.extend(
                arm_one(
                    &self.data_dir,
                    self.embeddings.as_deref(),
                    &namespace,
                    None,
                    hint,
                    5,
                    None,
                )
                .await,
            );
        }
        let mut search = ArmedSearch::new(&snap, vectors);
        let wiring = match self.embeddings.as_deref() {
            None => None,
            Some(emb) => Some(
                read_set_vectors(&self.data_dir, &namespace, context.read_namespaces, emb)
                    .map_err(Fault::internal)?,
            ),
        };
        let now = || self.now();
        let successor = |fact: CorrectionSuccessorFact| -> TransportFuture<'_, Result<Option<MemoryFile>, StoreError>> {
            let wiring = wiring.as_ref();
            let namespace = namespace.clone();
            let namespaces = context.read_namespaces.to_vec();
            let session_key = session_key.to_owned();
            let now = &now;
            Box::pin(async move {
                let category = if fact.category == "correction" {
                    "fact".to_owned()
                } else {
                    fact.category.clone()
                };
                let attrs = fact.structured_attributes.as_ref().and_then(|v| {
                    v.as_object().map(|o| {
                        o.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                            .collect::<Vec<_>>()
                    })
                });
                let outcome = persist_facts(
                    &PersistDeps {
                        categories: Some(&policy.categories),
                        judge_fragment: policy.judge_fragment.as_deref(),
                        storage: &*self.storage,
                        client: &self.client,
                        vectors: wiring.map(|v| v as &dyn crate::persist::VectorIndex),
                        embeddings: self.embeddings.as_deref(),
                        never_store: policy.never_store.clone(),
                        semantic_dedup_threshold: policy.semantic_dedup_threshold,
                        importance_threshold: None,
                        judge_enabled: Some(policy.judge_enabled),
                        now,
                    },
                    &PersistRequest {
                        workspace: None,
                        facts: vec![ExtractedFact {
                            content: fact.content.clone(),
                            category,
                            subject: None,
                            confidence: None,
                            entity_ref: fact.entity_ref.clone(),
                            structured_attributes: attrs,
                            tags: None,
                            when: None,
                            valid_at: None,
                            quote: None,
                            relations: Vec::new(),
                            links: Vec::new(),
                        }],
                        namespace,
                        namespaces,
                        agent: None,
                        session_key,
                        source: "observe".to_owned(),
                        document_ref: None,
                        chunk_hash: None,
                        observed_at: None,
                        turns: Vec::new(),
                    },
                    &mut |_| {},
                )
                .await
                .map_err(StoreError::message)?;
                Ok(outcome.written.into_iter().next())
            })
        };
        let mut deps = CorrectionApplyDeps {
            data_dir: &self.data_dir,
            storage: &*self.storage,
            search: &mut search,
            now: &now,
            confidence_floor: floor,
            persist_successor: &successor,
        };
        let mut mutated = false;
        for item in pending {
            let result = apply_detected_correction(
                &mut deps,
                &DetectedBatchCorrection {
                    namespace: namespace.clone(),
                    session_key: session_key.to_owned(),
                    token_id: context.token_id.to_owned(),
                    detected: item.detected.clone(),
                    emitted: item.emitted.clone(),
                    written: written.to_vec(),
                },
            )
            .await?;
            if matches!(
                result.outcome,
                CorrectionApplyOutcome::Applied | CorrectionApplyOutcome::Relabelled
            ) {
                mutated = true;
            }
        }
        for c in by_id {
            let result = apply_note_correction(
                &mut deps,
                &NoteCorrectionInput {
                    namespace: namespace.clone(),
                    session_key: session_key.to_owned(),
                    token_id: context.token_id.to_owned(),
                    id: c.id.clone(),
                    text: c.text.clone(),
                },
            )
            .await?;
            if matches!(
                result.outcome,
                CorrectionApplyOutcome::Applied | CorrectionApplyOutcome::Relabelled
            ) {
                mutated = true;
            }
        }
        Ok(mutated)
    }
}

fn describe(err: PendingError) -> Fault {
    match err.downcast::<StoreError>() {
        Ok(store) => Fault::from(*store),
        Err(other) => Fault::internal(other.to_string()),
    }
}
