use std::collections::HashMap;
use std::sync::Arc;

use bfm_core::access::{Origin, Permit, Write};
use bfm_core::correction::detect_correction;
use bfm_core::entity_alias::{AliasEntry, AliasTable};
use bfm_core::temporal::parse_instant;
use bfm_core::types::MemoryFile;
use bfm_store::port::{StorageLike, StoreError};

use crate::agent::extract::draft::NoteCorrection;
use crate::agent::extract::lookup::Snapshot;
use crate::agent::extract::run::{Extracted, ToolOptions, extract_via_tools};
use crate::agent::extract::vocab::Vocab;
use crate::buffer::{AddReason, BufferPolicy, Role, TriggerDecision, Turn};
use crate::extraction::{ExtractedCorrection, ExtractedFact};
use crate::judge::LlmJudge;
use crate::llm::TransportFuture;
use crate::llm::openai::refused_credentials;
use bfm_core::source_turn::SourceTurn;
use bfm_service::agent_identity::AgentIdentity;
use bfm_service::correction::apply::{
    CorrectionApplyDeps, CorrectionApplyOutcome, CorrectionSuccessorFact, DetectedBatchCorrection,
    NoteCorrectionInput, apply_detected_correction, apply_note_correction,
};
use bfm_service::correction::ledger::{CorrectionEvent, record_correction};
use bfm_service::entity_alias::{
    commit_alias_book, read_alias_log, read_alias_table_for_namespaces,
};
use bfm_service::fault::Fault;
use bfm_service::ingest_log::{
    BufferInput, ExtractionInput, ObservedInput, PersistInput, buffer_entry, extraction_entry,
    observed_entry, persist_entry, stage_error_entry,
};
use bfm_service::persist::{
    Judge, PersistDeps, PersistLogRecord, PersistRequest, Provenance, persist_facts,
};
use bfm_service::sanitize::{NeverStoreRule, screen_content};
use bfm_service::sources;

use super::queue::{MAX_ATTEMPTS, key_of};
use super::{Worker, refused};
use bfm_service::service::IngestPolicy;

use bfm_service::service::tag_of;
use bfm_service::service::{ArmedSearch, VectorHalf, arm_one, node_vectors, snapshot};

const CORRECTION_CONFIDENCE_FLOOR: f64 = 0.75;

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
    let hex = bfm_service::random::sha256_hex(&id);
    uuid::Uuid::parse_str(&hex[..32])
        .map(|u| u.to_string())
        .unwrap_or(hex)
}

type Stamp<'a> = dyn Fn(&str, Option<&str>, Option<i64>) -> BufferInput + Sync + 'a;

struct Pending {
    detected: bfm_core::correction::DetectedCorrection,
    emitted: Option<ExtractedCorrection>,
}

impl<S: StorageLike + 'static> Worker<S> {
    /// Takes one turn of a session and extracts the session's batch when it
    /// is due. Extraction writes as this worker on behalf of the turn's
    /// origin, so it needs the origin's token to hold `write` at that moment.
    pub async fn observe(
        &self,
        p: Permit<'_, Write>,
        req: &ObserveRequest,
    ) -> Result<usize, Fault> {
        if let Some(at) = &req.observed_at
            && parse_instant(at).is_none()
        {
            return Err(Fault::bad_request(
                "observedAt must be an ISO 8601 timestamp",
            ));
        }
        let origin = p.actor().origin();
        let namespace = p.graph().as_str().to_owned();
        let key = key_of(&namespace, &origin.token, &req.session_key);
        self.remember_writer(&key, p.graph(), &origin, req);
        let policy = self.ingest_policy()?;
        let at = self.now();
        let observation_id = observation_id_of(&namespace, req, &at);
        let has_text = !req.content.trim().is_empty();
        let dup = has_text && self.has_turn(p, &observation_id).await;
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
            self.log_entry(observed_entry(&ObservedInput {
                at: Some(at.clone()),
                namespace: namespace.clone(),
                session_key: req.session_key.clone(),
                observation_id: observation_id.clone(),
                role: Some(req.role.as_str().to_owned()),
                content: Some(req.content.clone()),
                never_store: policy.never_store.clone(),
                token_id: Some(origin.token.clone()),
            }))
            .await;
            self.record_turn(
                p,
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
                .buffer_turn(&origin, req, &key, &policy, &observation_id, &stamp)
                .await?;
        if !wanted {
            return Ok(0);
        }

        let _held = self.buffer.key_lock(&key).await;
        let Some((turns, observation_ids)) = self.begin_batch(req, &key, &stamp).await? else {
            return Ok(0);
        };
        let n = turns.len();
        let batch = &observation_ids[..n.min(observation_ids.len())];
        let acting;
        let writer = if p.actor().on_behalf_of.is_some() {
            Ok(p)
        } else {
            match self.acting(&origin).await {
                Ok(held) => {
                    acting = held;
                    acting.permit(p.graph()).map_err(Fault::from)
                }
                Err(fault) => Err(fault),
            }
        };
        let done = match writer {
            Ok(writer) => {
                Box::pin(self.extract_batch(
                    writer,
                    req,
                    observation_id.clone(),
                    at.clone(),
                    turns,
                    observation_ids.clone(),
                ))
                .await
            }
            Err(fault) => Err(fault),
        };
        match &done {
            Ok(_) => {
                self.buffer.lock().consume(&key, n);
                self.finish_turns(&key, batch).await;
            }
            Err(fault) if refused(fault) => self.refuse_held(&key, fault).await,
            Err(_) if has_text => {
                self.buffer.lock().discard(&key, &observation_id);
                self.release_turns(&key, std::slice::from_ref(&observation_id))
                    .await;
            }
            Err(fault) => {
                {
                    let mut buf = self.buffer.lock();
                    for id in batch {
                        buf.discard(&key, id);
                    }
                }
                self.fail_turns(&key, batch, fault.message(), MAX_ATTEMPTS)
                    .await;
            }
        }
        done
    }

    async fn buffer_turn(
        &self,
        origin: &Origin,
        req: &ObserveRequest,
        key: &str,
        policy: &IngestPolicy,
        observation_id: &str,
        stamp: &Stamp<'_>,
    ) -> Result<bool, Fault> {
        let has_text = !req.content.trim().is_empty();
        if has_text {
            if !screen_content(&req.content, &policy.never_store).store {
                return Ok(false);
            }
            let turn_at = req.observed_at.clone().unwrap_or_else(|| self.now());
            if self
                .hold_turn(key, origin, req, observation_id, &turn_at)
                .await?
                .is_none()
            {
                return Ok(false);
            }
            let added = self
                .buffer
                .lock()
                .add(
                    key,
                    Turn {
                        role: req.role,
                        content: req.content.clone(),
                        at: req.observed_at.clone().unwrap_or_else(|| self.now()),
                        token_id: Some(origin.token.clone()),
                    },
                    &BufferPolicy::from_ingest(policy),
                    Some(observation_id),
                )
                .map_err(|e| Fault::internal(e.message().to_owned()))?;
            if added.decision != TriggerDecision::ExtractNow && !req.flush {
                let verdict = if added.reason == AddReason::BelowMinChars {
                    "below_min_chars"
                } else {
                    "held"
                };
                self.log_entry(buffer_entry(&stamp(
                    verdict,
                    Some(&req.content),
                    Some(added.buffered as i64),
                )))
                .await;
                return Ok(false);
            }
        } else if !has_text && !req.flush {
            self.log_entry(buffer_entry(&stamp("empty", None, None)))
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
            self.log_entry(buffer_entry(&stamp("empty", None, None)))
                .await;
            return Ok(None);
        }
        if !self.buffer.lock().should_queue(key, req.flush) {
            self.log_entry(buffer_entry(&stamp(
                "deduped",
                Some(&req.content),
                Some(size as i64),
            )))
            .await;
            return Ok(None);
        }
        let observation_ids = self.buffer.lock().observation_ids(key).to_vec();
        self.log_entry(buffer_entry(&stamp("queued", None, Some(size as i64))))
            .await;
        let turns = self.buffer.lock().borrow(key);
        Ok(Some((turns, observation_ids)))
    }

    async fn extraction_inputs(
        &self,
        namespace: &str,
        namespaces: &[String],
    ) -> Result<(AliasTable, Vec<AliasEntry>, Vec<MemoryFile>), Fault> {
        let table = read_alias_table_for_namespaces(self.data_dir(), namespaces).await?;
        let entries = read_alias_log(self.data_dir(), namespace).await?;
        let mut files: Vec<MemoryFile> = Vec::new();

        for ns in namespaces {
            files.extend(self.storage().read_all_memories(Some(ns)).await?);
        }

        Ok((table, entries, files))
    }

    async fn extract_batch(
        &self,
        p: Permit<'_, Write>,
        req: &ObserveRequest,
        observation_id: String,
        at: String,
        turns: Vec<Turn>,
        observation_ids: Vec<String>,
    ) -> Result<usize, Fault> {
        let now = || self.now();
        let namespace = p.graph().as_str().to_owned();
        let namespaces = vec![namespace.clone()];
        let agent = tag_of(req.agent.as_ref());
        let policy = self.ingest_policy()?;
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
            model: policy.extraction_model.clone(),
            latency_ms: 0,
        };
        let started = (self.clock().wall_ms)();
        let elapsed = |from: f64| ((self.clock().wall_ms)() - from) as i64;

        let (table, entries, files) = match self.extraction_inputs(&namespace, &namespaces).await {
            Ok(inputs) => inputs,
            Err(fault) => {
                return self
                    .fail_stage("extraction", &batch, elapsed(started), fault)
                    .await;
            }
        };
        let extracted = extract_via_tools(
            &self.client,
            &turns,
            ToolOptions {
                guidance: policy.guidance.clone(),
                vocab: Arc::new(Vocab::new(self.profile())),
                lookup: Arc::new(Snapshot::build(
                    &files,
                    table,
                    (self.clock().wall_ms)(),
                    &namespace,
                    &policy.vocab,
                )),
                aliases: entries,
                batch: batch_id.clone(),
                at: at.clone(),
                timeout_ms: u64::from(self.cfg().llm_timeout_ms),
                limits: None,
            },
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
                        extraction_fault(err.message),
                    )
                    .await;
            }
        };
        self.log_entry(extraction_entry(&ExtractionInput {
            facts: output.facts.len() as i64,
            corrections: id_corrections.len() as i64,
            latency_ms: elapsed(started),
            ..batch.clone()
        }))
        .await;

        let persist_started = (self.clock().wall_ms)();
        let wiring = match self.embeddings() {
            None => None,
            Some(emb) => Some(node_vectors(self.data_dir(), emb).map_err(Fault::internal)?),
        };
        let judge = policy.judge_enabled.then(|| LlmJudge(&self.client));
        let mut records: Vec<PersistLogRecord> = Vec::new();
        let persisted = {
            let mut sink = |record: PersistLogRecord| records.push(record);
            persist_facts(
                &PersistDeps {
                    vocab: &policy.vocab,
                    judge_fragment: policy.judge_fragment.as_deref(),
                    storage: self.storage(),
                    vectors: wiring
                        .as_deref()
                        .map(|v| v as &dyn bfm_service::persist::VectorIndex),
                    embeddings: self.embeddings(),
                    never_store: policy.never_store.clone(),
                    semantic_dedup_threshold: policy.semantic_dedup_threshold,
                    importance_threshold: None,
                    judge: judge.as_ref().map(|j| j as &dyn Judge),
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
                    provenance: Provenance::default(),
                    actor: Some(p.actor().clone()),
                    turns: self.batch_turns(
                        &namespace,
                        &observation_ids,
                        &turns.iter().map(|t| t.content.as_str()).collect::<Vec<_>>(),
                        &policy.never_store,
                    ),
                },
                &mut sink,
            )
            .await
        };
        for record in records {
            self.log_entry(persist_entry(&PersistInput {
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

        commit_alias_book(self.data_dir(), &namespace, &book).await?;

        let pending = self
            .record_corrections(
                &namespace,
                &req.session_key,
                &turns,
                &output.corrections,
                &policy.never_store,
            )
            .await?;
        let eff = self.settings();
        let applied = if (!pending.is_empty() || !id_corrections.is_empty())
            && eff.flag("corrections_enabled")
        {
            self.apply_corrections(
                p,
                &policy,
                &req.session_key,
                &outcome.written,
                &pending,
                &id_corrections,
                CORRECTION_CONFIDENCE_FLOOR,
            )
            .await?
        } else {
            false
        };
        if applied || !outcome.written.is_empty() {
            self.reindex(&namespace);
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
        self.log_entry(stage_error_entry(&failed, stage, fault.message()))
            .await;
        Err(fault)
    }

    async fn record_corrections(
        &self,
        namespace: &str,
        session_key: &str,
        turns: &[Turn],
        emitted: &[ExtractedCorrection],
        never_store: &[NeverStoreRule],
    ) -> Result<Vec<Pending>, Fault> {
        let mut detections = Vec::new();
        for turn in turns {
            if turn.role != Role::User || !screen_content(&turn.content, never_store).store {
                continue;
            }
            if let Some(detected) = detect_correction(&turn.content)
                && screen_content(&detected.target_hint, never_store).store
            {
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
        .filter(|p| !p.is_empty() && screen_content(p, never_store).store);
        let screened_emitted = proposal.as_ref().and_then(|_| {
            emitted
                .first()
                .filter(|e| screen_content(&e.target_hint, never_store).store)
                .cloned()
        });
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
            record_correction(self.data_dir(), &event).await;
        }
        Ok(detections
            .into_iter()
            .map(|(detected, _)| Pending {
                detected,
                emitted: screened_emitted.clone(),
            })
            .collect())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_corrections(
        &self,
        p: Permit<'_, Write>,
        policy: &IngestPolicy,
        session_key: &str,
        written: &[MemoryFile],
        pending: &[Pending],
        by_id: &[NoteCorrection],
        floor: f64,
    ) -> Result<bool, Fault> {
        let namespace = p.graph().as_str().to_owned();
        let read = [namespace.clone()];
        let token = p.actor().origin().token;
        let snap = snapshot(self.storage(), &read).await?;
        let screened_pending: Vec<Pending> = pending
            .iter()
            .filter(|item| screen_content(&item.detected.target_hint, &policy.never_store).store)
            .map(|item| Pending {
                detected: item.detected.clone(),
                emitted: item
                    .emitted
                    .as_ref()
                    .filter(|e| {
                        screen_content(&e.target_hint, &policy.never_store).store
                            && screen_content(&e.corrected_assertion, &policy.never_store).store
                    })
                    .cloned(),
            })
            .collect();
        let mut vectors: HashMap<String, VectorHalf> = HashMap::new();
        for item in &screened_pending {
            let hint = item
                .emitted
                .as_ref()
                .map_or(item.detected.target_hint.as_str(), |e| {
                    e.target_hint.as_str()
                });
            if screen_content(hint, &policy.never_store).store {
                vectors.extend(arm_one(self.data_dir(), self.embeddings(), hint, 5, None).await);
            }
        }
        let mut search = ArmedSearch::new(&snap, vectors);
        let wiring = match self.embeddings() {
            None => None,
            Some(emb) => Some(node_vectors(self.data_dir(), emb).map_err(Fault::internal)?),
        };
        let now = || self.now();
        let judge = policy.judge_enabled.then(|| LlmJudge(&self.client));
        let judge = &judge;
        let actor = p.actor().clone();
        let successor = |fact: CorrectionSuccessorFact| -> TransportFuture<'_, Result<Option<MemoryFile>, StoreError>> {
            let wiring = wiring.as_deref();
            let namespace = namespace.clone();
            let namespaces = read.to_vec();
            let session_key = session_key.to_owned();
            let actor = actor.clone();
            let now = &now;
            Box::pin(async move {
                let attrs = fact.structured_attributes.as_ref().and_then(|v| {
                    v.as_object().map(|o| {
                        o.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                            .collect::<Vec<_>>()
                    })
                });
                let outcome = persist_facts(
                    &PersistDeps {
                        vocab: &policy.vocab,
                        judge_fragment: policy.judge_fragment.as_deref(),
                        storage: self.storage(),
                        vectors: wiring.map(|v| v as &dyn bfm_service::persist::VectorIndex),
                        embeddings: self.embeddings(),
                        never_store: policy.never_store.clone(),
                        semantic_dedup_threshold: policy.semantic_dedup_threshold,
                        importance_threshold: None,
                        judge: judge.as_ref().map(|j| j as &dyn Judge),
                        now,
                    },
                    &PersistRequest {
                        workspace: None,
                        facts: vec![ExtractedFact {
                            content: fact.content.clone(),
                            category: fact.category,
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
                        provenance: Provenance::default(),
                        actor: Some(actor),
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
            data_dir: self.data_dir(),
            storage: self.storage(),
            search: &mut search,
            now: &now,
            confidence_floor: floor,
            vocab: &policy.vocab,
            persist_successor: &successor,
        };
        let mut mutated = false;
        for item in &screened_pending {
            let result = apply_detected_correction(
                &mut deps,
                &DetectedBatchCorrection {
                    namespace: namespace.clone(),
                    session_key: session_key.to_owned(),
                    token_id: token.clone(),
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
            if c.text
                .as_deref()
                .is_some_and(|text| !screen_content(text, &policy.never_store).store)
            {
                continue;
            }
            let result = apply_note_correction(
                &mut deps,
                &NoteCorrectionInput {
                    namespace: namespace.clone(),
                    session_key: session_key.to_owned(),
                    token_id: token.clone(),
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

fn extraction_fault(message: String) -> Fault {
    if refused_credentials(&message) {
        return Fault::unavailable(
            "the extraction model refused the credentials: set llm_api_key in bfm.toml, see docs/configuration.md",
        );
    }
    Fault::internal(message)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use bfm_core::access::{Access, GraphName, LOCAL};
    use bfm_service::config::parse_config;
    use bfm_service::correction::ledger::read_corrections;
    use bfm_service::embeddings::{
        EmbedOpts, EmbeddingError, EmbeddingSpace, Embeddings, make_space,
    };
    use bfm_service::sanitize::never_store_rule;
    use bfm_service::service::{Clock, MemoryService, ServiceDeps};
    use bfm_store::ingest_queue::IngestQueueStore as _;
    use bfm_store::queue_any::queue_store;
    use bfm_store::testing::temp_dir;

    use super::*;
    use crate::agent::{Event, Session, ToolReply};
    use crate::llm::{
        CompletionResult, LlmError, LlmOptions, SessionRequest, Transport, TransportRequest,
        create_llm_client,
    };

    struct SpyTransport {
        prompts: Arc<Mutex<Vec<String>>>,
    }

    struct SpySession(Arc<Mutex<Vec<String>>>);

    impl Session for SpySession {
        fn send<'a>(&'a mut self, prompt: String) -> TransportFuture<'a, Result<(), LlmError>> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(prompt);
            Box::pin(async { Ok(()) })
        }

        fn next<'a>(&'a mut self) -> TransportFuture<'a, Result<Event, LlmError>> {
            Box::pin(async { Ok(Event::Done) })
        }

        fn reply<'a>(
            &'a mut self,
            _id: &'a str,
            _res: ToolReply,
        ) -> TransportFuture<'a, Result<(), LlmError>> {
            Box::pin(async { Ok(()) })
        }

        fn interrupt<'a>(&'a mut self) -> TransportFuture<'a, ()> {
            Box::pin(async {})
        }
    }

    impl Transport for SpyTransport {
        fn complete<'a>(
            &'a self,
            _request: TransportRequest,
        ) -> TransportFuture<'a, Result<CompletionResult, LlmError>> {
            Box::pin(async {
                Ok(CompletionResult {
                    content: r#"{"facts":[],"corrections":[]}"#.to_owned(),
                    usage: None,
                })
            })
        }

        fn session<'a>(
            &'a self,
            _request: SessionRequest,
        ) -> TransportFuture<'a, Result<Box<dyn Session>, LlmError>> {
            let prompts = Arc::clone(&self.prompts);
            Box::pin(async move { Ok(Box::new(SpySession(prompts)) as Box<dyn Session>) })
        }
    }

    struct SpyEmbeddings {
        seen: Mutex<Vec<String>>,
        calls: AtomicUsize,
    }

    impl Embeddings for SpyEmbeddings {
        fn space(&self) -> Result<EmbeddingSpace, EmbeddingError> {
            make_space("spy-model", 3.0, None).map_err(|e| EmbeddingError::rejected(e.message))
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
            _opts: EmbedOpts,
        ) -> TransportFuture<'a, Result<Vec<Vec<f64>>, EmbeddingError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(texts.iter().cloned());
            let vecs = texts.iter().map(|_| vec![1.0, 0.0, 0.0]).collect();
            Box::pin(async move { Ok(vecs) })
        }
    }

    fn worker_with(
        dir: &std::path::Path,
        storage: bfm_store::postgres::PostgresStorage,
        rule: &str,
        emb: Option<Arc<dyn Embeddings>>,
    ) -> (
        Worker<bfm_store::postgres::PostgresStorage>,
        Arc<Mutex<Vec<String>>>,
    ) {
        let raw = serde_json::json!({
            "data_dir": dir.display().to_string(),
        });
        let cfg = parse_config(&raw, &bfm_core::compat::Env::new(), "/nonexistent-home")
            .unwrap_or_else(|e| panic!("{e}"));
        let mut deps = ServiceDeps::new(cfg, Arc::new(storage));
        deps.never_store = vec![never_store_rule(rule).unwrap_or_else(|e| panic!("{e}"))];
        deps.embeddings = emb;
        deps.clock = Clock::fixed("2026-06-01T00:00:00.000Z", 1_780_272_000_000.0);
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let client = create_llm_client(LlmOptions {
            transport: Arc::new(SpyTransport {
                prompts: Arc::clone(&prompts),
            }),
            max_in_flight: 4,
            max_queue: 16,
            models: Box::new(|| ("stub-fast".to_owned(), "stub-deep".to_owned())),
        });
        let origins: crate::service::Origins =
            Arc::new(|_tok| Box::pin(async { Ok(Some(Access::full(LOCAL))) }));
        let worker = Worker::new(
            Arc::new(MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"))),
            crate::service::WorkerDeps::new(Arc::new(client), origins),
        );
        (worker, prompts)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn never_store_turn_never_reaches_hold_buffer_llm_or_embeddings() {
        let dir = temp_dir("bfm-observe-ns-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let spy_emb = Arc::new(SpyEmbeddings {
            seen: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        });
        let (worker, prompts) = worker_with(
            dir.path(),
            storage,
            "TOP_SECRET_ALPHA",
            Some(spy_emb.clone()),
        );
        let access = Access::full(LOCAL);
        let graph = GraphName::default();
        let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));

        // Credential shape & never-store rule, both un-flushed and flushed.
        for (content, flush) in [
            ("Actually my api key is sk-proj-0123456789abcdefghij", false),
            ("Actually use TOP_SECRET_ALPHA instead", true),
        ] {
            let n = worker
                .observe(
                    p,
                    &ObserveRequest {
                        session_key: "s1".to_owned(),
                        role: Role::User,
                        content: content.to_owned(),
                        flush,
                        agent: None,
                        observed_at: None,
                        turn_id: None,
                        workspace: None,
                    },
                )
                .await
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(n, 0);
        }

        // Flushing afterwards must also find an empty TurnBuffer.
        let flushed = worker
            .observe(
                p,
                &ObserveRequest {
                    session_key: "s1".to_owned(),
                    role: Role::User,
                    content: String::new(),
                    flush: true,
                    agent: None,
                    observed_at: None,
                    turn_id: None,
                    workspace: None,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(flushed, 0);

        assert!(
            prompts.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "screened turn must never reach the LLM"
        );
        assert_eq!(
            spy_emb.calls.load(Ordering::SeqCst),
            0,
            "screened turn must never reach embeddings"
        );
        let q = queue_store(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        let st = q.stats().await.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            st.queued + st.claimed + st.done + st.failed,
            0,
            "screened turn must never reach hold_turn / ingest_queue"
        );
        let corrections = read_corrections(dir.path())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            corrections.is_empty(),
            "screened turn must never reach corrections.jsonl"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn record_and_apply_corrections_screen_target_hint_and_proposal() {
        let dir = temp_dir("bfm-observe-corr-ns-");
        let storage = dir.storage();
        storage
            .ensure_directories()
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let spy_emb = Arc::new(SpyEmbeddings {
            seen: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        });
        let (worker, _) = worker_with(
            dir.path(),
            storage,
            "TOP_SECRET_ALPHA",
            Some(spy_emb.clone()),
        );
        let policy = worker.ingest_policy().unwrap_or_else(|e| panic!("{e}"));
        let access = Access::full(LOCAL);
        let graph = GraphName::default();
        let p = access.permit(&graph).unwrap_or_else(|e| panic!("{e}"));

        // 1. A turn whose target_hint triggers screening must not write corrections.jsonl or call arm_one.
        let bad_turn = Turn {
            role: Role::User,
            content: "That is wrong, TOP_SECRET_ALPHA is retired".to_owned(),
            at: "2026-06-01T00:00:00.000Z".to_owned(),
            token_id: Some(LOCAL.to_owned()),
        };
        assert!(
            detect_correction(&bad_turn.content).is_some(),
            "test fixture must trigger detect_correction"
        );
        let pending = worker
            .record_corrections("default", "s1", &[bad_turn], &[], &policy.never_store)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            pending.is_empty(),
            "screened target_hint must not become pending"
        );

        // 2. A clean turn with a screened LLM proposal/emitted target_hint must not write proposal or embed hint.
        let clean_turn = Turn {
            role: Role::User,
            content: "Actually, the database host is db2".to_owned(),
            at: "2026-06-01T00:00:00.000Z".to_owned(),
            token_id: Some(LOCAL.to_owned()),
        };
        let emitted = vec![ExtractedCorrection {
            target_hint: "sk-proj-0123456789abcdefghij".to_owned(),
            corrected_assertion: "use TOP_SECRET_ALPHA".to_owned(),
            polarity: "update".to_owned(),
        }];
        let pending = worker
            .record_corrections(
                "default",
                "s1",
                std::slice::from_ref(&clean_turn),
                &emitted,
                &policy.never_store,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));

        let recorded = read_corrections(dir.path())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        for rec in &recorded {
            assert!(
                rec.target_hint
                    .as_deref()
                    .is_none_or(|h| !h.contains("TOP_SECRET_ALPHA") && !h.contains("sk-proj-")),
                "secret target_hint leaked to corrections.jsonl: {rec:?}"
            );
            assert!(
                rec.proposal
                    .as_deref()
                    .is_none_or(|pr| !pr.contains("TOP_SECRET_ALPHA") && !pr.contains("sk-proj-")),
                "secret proposal leaked to corrections.jsonl: {rec:?}"
            );
        }

        // Also ensure apply_corrections screens before arm_one even if handed an unscreened Pending.
        let unscreened_pending = vec![Pending {
            detected: detect_correction(&clean_turn.content).unwrap_or_else(|| panic!("detected")),
            emitted: Some(emitted[0].clone()),
        }];
        let _ = worker
            .apply_corrections(
                p,
                &policy,
                "s1",
                &[],
                &unscreened_pending,
                &[],
                CORRECTION_CONFIDENCE_FLOOR,
            )
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(
            pending.iter().all(|item| item.emitted.is_none()),
            "screened emitted correction must be dropped from pending"
        );
        let embedded = spy_emb.seen.lock().unwrap_or_else(|e| e.into_inner());
        assert!(
            embedded
                .iter()
                .all(|t| !t.contains("sk-proj-") && !t.contains("TOP_SECRET_ALPHA")),
            "screened hint reached embeddings via arm_one: {embedded:?}"
        );
    }
}
