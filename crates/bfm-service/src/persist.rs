//! Candidate facts become stored memories.
//!
//! The order is load-bearing: screen, then judge, then dedupe, then write, then
//! supersede. The content hash index is only touched after a write succeeds, so
//! a rejected candidate leaves no phantom entry to suppress a later real one.
//!
//! The semantic-duplicate and vector-index steps take an optional
//! [`VectorIndex`]; without one (the extract-only tests, and any deployment
//! with embeddings disabled) they degrade exactly as the Node path does when
//! `vectors`/`embeddings` are absent.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use bfm_core::content_hash::compute_hash;
use bfm_core::json::num;
use bfm_core::supersession::{plan_contradictions, plan_supersession};
use bfm_core::temporal::is_current;
use bfm_core::types::{MemoryFile, MemoryLink, ProvenanceSource, SourceOrigin};
use bfm_core::vocab::{EdgeRole, Vocabulary};
use bfm_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in,
    sealed_to_memory_write,
};
use bfm_store::port::{MemoryPatch, StorageLike};
use serde_json::Value;

use crate::embeddings::Embeddings;
use crate::http::TransportFuture;
use crate::sanitize::{NeverStoreRule, ScrubVerdict, screen_content};
use bfm_core::importance::score_importance_in;

/// The verdict vocabulary the write path emits (the ingest log's, composed from
/// one place).
pub const REJECT_REASONS: [&str; 6] = [
    "credential",
    "never_store",
    "judge",
    "importance",
    "duplicate",
    "semantic_duplicate",
];

/// What became of one candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct PersistLogRecord {
    pub verdict: String,
    pub content: String,
    pub detail: Option<String>,
    pub kept_id: Option<String>,
    pub memory_id: Option<String>,
}

/// One rejection, as the outcome reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct RejectedFact {
    pub content: String,
    pub reason: String,
    pub detail: String,
    /// For a duplicate, the record already holding this claim.
    pub kept_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PersistOutcome {
    pub written: Vec<MemoryFile>,
    pub rejected: Vec<RejectedFact>,
    pub superseded: Vec<String>,
}

/// The boxed result of one vector-store call.
pub type VectorFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// The vector seam persist's semantic dedup and indexing use.
///
/// The concrete store reads and writes through the state registry, which is
/// async and backend-agnostic (the sidecar lives in the PostgreSQL state table
/// on a database deployment). The methods return boxed futures so the seam
/// stays object-safe.
pub trait VectorIndex: Send + Sync {
    fn search<'a>(
        &'a self,
        vector: &'a [f64],
        limit: usize,
    ) -> VectorFuture<'a, Vec<(String, f64)>>;
    fn upsert<'a>(&'a self, entries: &'a [(String, String, Vec<f64>)]) -> VectorFuture<'a, ()>;
}

/// One extracted fact, with zod's transforms already applied.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtractedFact {
    pub content: String,
    pub category: String,
    pub subject: Option<String>,
    pub confidence: Option<f64>,
    pub entity_ref: Option<String>,
    pub structured_attributes: Option<Vec<(String, String)>>,
    pub tags: Option<Vec<String>>,
    pub when: Option<String>,
    pub valid_at: Option<String>,
    pub quote: Option<String>,
    pub relations: Vec<(String, String)>,
    pub links: Vec<(String, String)>,
}

impl ExtractedFact {
    /// The output shape, in zod's declaration order and with absent fields
    /// omitted — the same JSON the Node schema would have produced.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entries = vec![
            ("content".to_owned(), Value::String(self.content.clone())),
            ("category".to_owned(), Value::String(self.category.clone())),
        ];
        if let Some(subject) = &self.subject {
            entries.push(("subject".to_owned(), Value::String(subject.clone())));
        }
        if let Some(confidence) = self.confidence {
            entries.push(("confidence".to_owned(), num(confidence)));
        }
        if let Some(entity_ref) = &self.entity_ref {
            entries.push(("entityRef".to_owned(), Value::String(entity_ref.clone())));
        }
        if let Some(attributes) = &self.structured_attributes {
            entries.push((
                "structuredAttributes".to_owned(),
                Value::Object(
                    attributes
                        .iter()
                        .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                        .collect(),
                ),
            ));
        }
        if let Some(tags) = &self.tags {
            entries.push((
                "tags".to_owned(),
                Value::Array(tags.iter().map(|tag| Value::String(tag.clone())).collect()),
            ));
        }
        if let Some(when) = &self.when {
            entries.push(("when".to_owned(), Value::String(when.clone())));
        }
        if let Some(valid_at) = &self.valid_at {
            entries.push(("validAt".to_owned(), Value::String(valid_at.clone())));
        }
        if let Some(quote) = &self.quote {
            entries.push(("quote".to_owned(), Value::String(quote.clone())));
        }
        Value::Object(entries.into_iter().collect())
    }
}

/// What a judge says about one candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Durability {
    pub keep: bool,
    pub reason: String,
}

/// The seam a worker plugs a durability check into; the engine writes
/// without one.
pub trait Judge: Send + Sync {
    fn judge<'a>(
        &'a self,
        fact: &'a ExtractedFact,
        fragment: Option<&'a str>,
    ) -> TransportFuture<'a, Durability>;
}

/// Where a direct write says its fact came from. Extraction leaves it empty
/// and reads the same things off each fact and the batch's turns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Provenance {
    pub sources: Vec<ProvenanceSource>,
    pub links: Vec<MemoryLink>,
    /// Stored source turns the sources name.
    pub turn_ids: Vec<String>,
}

/// The persist request.
#[derive(Clone, Debug, Default)]
pub struct PersistRequest {
    pub facts: Vec<ExtractedFact>,
    pub namespace: String,
    /// Every namespace the write reads. Dedupe and contradiction detection run
    /// over all of them; supersession only ever closes a record in `namespace`.
    pub namespaces: Vec<String>,
    /// `<machine>/<harness>` of the writing agent.
    pub agent: Option<String>,
    pub session_key: String,
    pub source: String,
    /// Set for an import; every fact in the batch came from the same document.
    pub document_ref: Option<String>,
    pub chunk_hash: Option<String>,
    /// When the batch's turns were said; the persist instant otherwise.
    pub observed_at: Option<String>,
    /// Where the batch's session worked; set on each memory it writes.
    pub workspace: Option<String>,
    /// The batch's source turns as `(id, text)`; a fact links to the one it came from.
    pub turns: Vec<(String, String)>,
    /// Caller-supplied sources and links, set on every memory the batch writes.
    pub provenance: Provenance,
    /// Authenticated provenance actor, stamped onto every memory the batch writes.
    pub actor: Option<bfm_core::access::Actor>,
}

/// The dependencies the write path runs with. `S` is the concrete store: the
/// `StorageLike` trait answers `impl Future`, which is not object-safe.
pub struct PersistDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub vectors: Option<&'a dyn VectorIndex>,
    pub embeddings: Option<&'a dyn Embeddings>,
    pub never_store: Vec<NeverStoreRule>,
    pub semantic_dedup_threshold: f64,
    pub importance_threshold: Option<f64>,
    pub judge: Option<&'a dyn Judge>,
    pub vocab: &'a Vocabulary,
    pub judge_fragment: Option<&'a str>,
    pub now: &'a (dyn Fn() -> String + Sync),
}

/// `persistFacts`.
#[allow(clippy::too_many_lines)]
pub async fn persist_facts<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    request: &PersistRequest,
    log: &mut (dyn FnMut(PersistLogRecord) + Send),
) -> Result<PersistOutcome, String> {
    let vocab = deps.vocab;
    let mut outcome = PersistOutcome::default();
    let mut corpus: Vec<MemoryFile> = Vec::new();
    for namespace in if request.namespaces.is_empty() {
        vec![request.namespace.clone()]
    } else {
        request.namespaces.clone()
    } {
        let memories = deps
            .storage
            .read_all_memories(Some(&namespace))
            .await
            .map_err(|error| error.to_string())?;
        corpus.extend(memories.into_iter().filter(|memory| {
            is_current(
                &memory.frontmatter,
                bfm_core::temporal::parse_instant(&(deps.now)()).unwrap_or(f64::NAN),
            )
        }));
    }
    let own = |memory: &MemoryFile| -> bool {
        memory.frontmatter.get("namespace").and_then(Value::as_str)
            == Some(request.namespace.as_str())
    };
    // Keyed rather than a set: a caller needs to know which record already
    // holds the claim, not merely that one does.
    let mut by_hash: BTreeMap<String, String> = BTreeMap::new();
    for memory in &corpus {
        by_hash.insert(
            compute_hash(&memory.content),
            memory.frontmatter.id().unwrap_or_default().to_owned(),
        );
    }

    for fact in &request.facts {
        let screen = screen_fact(fact, request, &deps.never_store);
        if !screen.store {
            let reason = if screen
                .reason
                .as_deref()
                .is_some_and(|reason| reason.starts_with("never-store"))
            {
                "never_store"
            } else {
                "credential"
            };
            reject(
                deps,
                log,
                &mut outcome,
                &fact.content,
                reason,
                screen.reason.as_deref().unwrap_or(""),
                None,
            );
            continue;
        }

        let hash = compute_hash(&fact.content);
        if let Some(kept_id) = by_hash.get(&hash) {
            let kept_id = kept_id.clone();
            reject(
                deps,
                log,
                &mut outcome,
                &fact.content,
                "duplicate",
                "exact content match",
                Some(&kept_id),
            );
            bump_recurrence(deps, request, &kept_id).await;
            continue;
        }

        let verdict = match deps.judge {
            Some(judge) => judge.judge(fact, deps.judge_fragment).await,
            None => Durability {
                keep: true,
                reason: "judge disabled".to_owned(),
            },
        };
        if !verdict.keep {
            reject(
                deps,
                log,
                &mut outcome,
                &fact.content,
                "judge",
                &verdict.reason,
                None,
            );
            continue;
        }

        let importance = score_importance_in(
            &fact.content,
            &fact.category,
            vocab,
            fact.tags.as_deref().unwrap_or(&[]),
        );
        let floor = deps.importance_threshold.unwrap_or(0.0);
        if importance.score < floor {
            let detail = format!(
                "{} < {}",
                render_number(importance.score),
                render_number(floor)
            );
            reject(
                deps,
                log,
                &mut outcome,
                &fact.content,
                "importance",
                &detail,
                None,
            );
            continue;
        }

        if let Some((kept_id, detail)) = semantic_duplicate(deps, &fact.content).await {
            reject(
                deps,
                log,
                &mut outcome,
                &fact.content,
                "semantic_duplicate",
                &detail,
                Some(&kept_id),
            );
            bump_recurrence(deps, request, &kept_id).await;
            continue;
        }

        let at = (deps.now)();
        let mut links = Vec::new();
        if let Some(def) = vocab.edge_for(EdgeRole::Contradiction) {
            let candidate = frontmatter_for(fact, request, vocab, &at);
            let other_corpus: Vec<_> = corpus
                .iter()
                .filter(|memory| !own(memory))
                .cloned()
                .collect();
            links.extend(
                plan_contradictions(&candidate, &other_corpus)
                    .iter()
                    .filter_map(|plan| {
                        plan.predecessor
                            .frontmatter
                            .id()
                            .map(|id| MemoryLink::new(&def.name, id))
                    }),
            );
        }

        links.extend(
            fact.links
                .iter()
                .filter(|(kind, _)| vocab.is_link(kind))
                .map(|(kind, target)| MemoryLink::new(kind.clone(), target.clone())),
        );
        // A link the caller wrote says more than one the plan derived, so it
        // replaces the derived link to the same record.
        for link in &request.provenance.links {
            links.retain(|l| (&l.kind, &l.target_id) != (&link.kind, &link.target_id));
            links.push(link.clone());
        }
        let mut turn_ids =
            crate::sources::link_turns(&fact.content, fact.quote.as_deref(), &request.turns);
        for id in &request.provenance.turn_ids {
            if !turn_ids.contains(id) {
                turn_ids.push(id.clone());
            }
        }
        let mut sources: Vec<ProvenanceSource> = fact
            .quote
            .iter()
            .map(|quote| ProvenanceSource {
                session_key: request.session_key.clone(),
                turn_id: None,
                observed_at: request.observed_at.clone().unwrap_or_else(|| at.clone()),
                quote: quote.clone(),
                char_start: None,
                char_end: None,
                origin: SourceOrigin::default(),
            })
            .collect();
        sources.extend(request.provenance.sources.iter().cloned());

        let mut envelope = compose_memory_envelope_in(
            &MemoryWriteInput {
                content: fact.content.clone(),
                category: fact.category.clone(),
                source: request.source.clone(),
                namespace: request.namespace.clone(),
                importance: Some(importance.clone()),
                agent: request.agent.clone(),
                workspace: request.workspace.clone(),
                links: if links.is_empty() { None } else { Some(links) },
                confidence: fact.confidence,
                subject: fact.subject.clone(),
                entity_ref: fact.entity_ref.clone(),
                document_ref: request.document_ref.clone(),
                chunk_hash: request.chunk_hash.clone(),
                structured_attributes: fact.structured_attributes.clone(),
                tags: fact.tags.clone(),
                valid_at: fact.valid_at.clone(),
                observed_at: request.observed_at.clone(),
                source_turn_ids: Some(turn_ids),
                sources: (!sources.is_empty()).then_some(sources),
                actor: request.actor.clone(),
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: at.clone(),
                session_key: request.session_key.clone(),
            },
            ComposeOptions { salvage: true },
            vocab,
        )
        .map_err(|error| error.message)?;

        if !fact.relations.is_empty() {
            envelope.frontmatter.set(
                "relations",
                Value::Array(
                    fact.relations
                        .iter()
                        .map(|(ty, target)| {
                            Value::Object(
                                vec![
                                    ("type".to_owned(), Value::String(ty.clone())),
                                    ("target".to_owned(), Value::String(target.clone())),
                                ]
                                .into_iter()
                                .collect(),
                            )
                        })
                        .collect(),
                ),
            );
        }

        let path = deps
            .storage
            .write_memory(sealed_to_memory_write(&envelope))
            .await
            .map_err(|error| error.to_string())?;
        let file = MemoryFile {
            locator: path.to_string_lossy().into_owned(),
            frontmatter: envelope.frontmatter.clone(),
            content: envelope.content.clone(),
        };
        outcome.written.push(file.clone());
        log(PersistLogRecord {
            verdict: "written".to_owned(),
            content: fact.content.clone(),
            detail: None,
            kept_id: None,
            memory_id: envelope.frontmatter.id().map(str::to_owned),
        });
        // Only now, after the write succeeded.
        by_hash.insert(
            hash,
            envelope.frontmatter.id().unwrap_or_default().to_owned(),
        );
        index_vector(deps, &file).await;
        corpus.push(file);

        let own_corpus: Vec<MemoryFile> = corpus
            .iter()
            .filter(|memory| own(memory))
            .cloned()
            .collect();
        for plan in plan_supersession(&envelope.frontmatter, &own_corpus) {
            let Some(predecessor_id) = plan.predecessor.frontmatter.id().map(str::to_owned) else {
                continue;
            };
            let patch = supersession_patch(
                envelope.frontmatter.id().unwrap_or_default(),
                &plan.invalid_at,
            );
            deps.storage
                .update_memory(&predecessor_id, &patch, &[])
                .await
                .map_err(|error| error.to_string())?;
            outcome.superseded.push(predecessor_id);
        }
    }
    Ok(outcome)
}

fn screen_fact(
    fact: &ExtractedFact,
    request: &PersistRequest,
    never_store: &[NeverStoreRule],
) -> ScrubVerdict {
    let check = |s: &str| screen_content(s, never_store);
    let v = check(&fact.content);
    if !v.store {
        return v;
    }
    let v = check(&fact.category);
    if !v.store {
        return v;
    }
    for opt in [
        fact.subject.as_deref(),
        fact.entity_ref.as_deref(),
        fact.when.as_deref(),
        fact.valid_at.as_deref(),
        fact.quote.as_deref(),
        request.agent.as_deref(),
        request.workspace.as_deref(),
        Some(request.session_key.as_str()),
        request.observed_at.as_deref(),
        request.document_ref.as_deref(),
        request.chunk_hash.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let v = check(opt);
        if !v.store {
            return v;
        }
    }
    if let Some(attrs) = &fact.structured_attributes {
        for (k, val) in attrs {
            let v = check(k);
            if !v.store {
                return v;
            }
            let v = check(val);
            if !v.store {
                return v;
            }
        }
    }
    if let Some(tags) = &fact.tags {
        for tag in tags {
            let v = check(tag);
            if !v.store {
                return v;
            }
        }
    }
    for (kind, target) in fact.relations.iter().chain(fact.links.iter()) {
        let v = check(kind);
        if !v.store {
            return v;
        }
        let v = check(target);
        if !v.store {
            return v;
        }
    }
    for src in &request.provenance.sources {
        for s in [
            Some(src.session_key.as_str()),
            Some(src.quote.as_str()),
            Some(src.observed_at.as_str()),
            src.turn_id.as_deref(),
            src.origin.kind.as_deref(),
            src.origin.id.as_deref(),
            src.origin.url.as_deref(),
            src.origin.title.as_deref(),
            src.origin.author.as_deref(),
            src.origin.channel.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let v = check(s);
            if !v.store {
                return v;
            }
        }
    }
    for link in &request.provenance.links {
        for s in [
            Some(link.kind.as_str()),
            Some(link.target_id.as_str()),
            link.label.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let v = check(s);
            if !v.store {
                return v;
            }
        }
    }
    ScrubVerdict {
        store: true,
        reason: None,
    }
}

/// The candidate's frontmatter view for the contradiction plan (the persisted
/// envelope is composed later; these are the fields the plan reads).
fn frontmatter_for(
    fact: &ExtractedFact,
    request: &PersistRequest,
    vocab: &Vocabulary,
    at: &str,
) -> bfm_core::types::MemoryFrontmatter {
    let category = if vocab.accepts_category(&fact.category) {
        fact.category.as_str()
    } else {
        vocab.fallback()
    };
    let mut frontmatter = bfm_core::types::MemoryFrontmatter::new(
        "mem-candidate",
        category,
        at,
        at,
        request.source.clone(),
        request.namespace.clone(),
    );
    if let Some(entity_ref) = &fact.entity_ref {
        frontmatter.set("entityRef", entity_ref.clone());
    }
    if let Some(attributes) = &fact.structured_attributes {
        frontmatter.set(
            "structuredAttributes",
            Value::Object(
                attributes
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect(),
            ),
        );
    }
    if let Some(valid_at) = &fact.valid_at {
        frontmatter.set("valid_at", valid_at.clone());
    }
    frontmatter.set("created", at.to_owned());
    frontmatter
}

fn render_number(value: f64) -> String {
    num(value).to_string()
}

/// `supersessionPatch(successorId, invalidAt)` with its default cause.
fn supersession_patch(successor_id: &str, invalid_at: &str) -> MemoryPatch {
    let mut patch = MemoryPatch::new();
    patch.set("status", "superseded");
    patch.set("supersededBy", successor_id.to_owned());
    patch.set("supersededAt", invalid_at.to_owned());
    patch.set("invalid_at", invalid_at.to_owned());
    patch.set("supersessionCause", "direct");
    patch
}

fn reject<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    log: &mut (dyn FnMut(PersistLogRecord) + Send),
    outcome: &mut PersistOutcome,
    content: &str,
    reason: &str,
    detail: &str,
    kept_id: Option<&str>,
) {
    let _ = deps;
    outcome.rejected.push(RejectedFact {
        content: content.to_owned(),
        reason: reason.to_owned(),
        detail: detail.to_owned(),
        kept_id: kept_id.map(str::to_owned),
    });
    log(PersistLogRecord {
        verdict: reason.to_owned(),
        content: content.to_owned(),
        detail: Some(detail.to_owned()),
        kept_id: kept_id.map(str::to_owned),
        memory_id: None,
    });
}

/// A duplicate verdict is repetition of a claim the store already holds, so it
/// counts against the keeper. Only observed writes count: an import re-run and
/// an operator restatement are not recurrence, and a write never bumps a record
/// of another namespace. A failed counter write is noise, not a lost fact.
async fn bump_recurrence<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    request: &PersistRequest,
    kept_id: &str,
) {
    if request.source != "observe" {
        return;
    }
    let Ok(Some(kept)) = deps.storage.get_memory_by_id(kept_id, None).await else {
        return;
    };
    let now_ms = bfm_core::temporal::parse_instant(&(deps.now)()).unwrap_or(f64::NAN);
    if !is_current(&kept.frontmatter, now_ms)
        || kept.frontmatter.get("namespace").and_then(Value::as_str)
            != Some(request.namespace.as_str())
    {
        return;
    }
    let _ = deps.storage.record_recurrence(kept_id, &(deps.now)()).await;
}

/// `semanticDuplicate`: degrade rather than fail the write — dedup is a quality
/// check, not a correctness one, and a lost memory is unrecoverable.
async fn semantic_duplicate<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    content: &str,
) -> Option<(String, String)> {
    let (vectors, embeddings) = (deps.vectors?, deps.embeddings?);
    let query = embeddings
        .embed(
            std::slice::from_ref(&content.to_owned()),
            crate::embeddings::EmbedOpts::default(),
        )
        .await
        .ok()?;
    let query = query.first()?;
    let hits = vectors.search(query, 1).await.ok()?;
    let (id, score) = hits.first()?;
    if *score >= deps.semantic_dedup_threshold {
        return Some((id.clone(), format!("cosine {:.3} against {id}", score)));
    }
    None
}

/// `indexVector`: a memory that is stored but not yet vectorised is
/// recoverable; a write that failed because its vector could not be made is
/// not.
async fn index_vector<S: StorageLike>(deps: &PersistDeps<'_, S>, file: &MemoryFile) {
    let (Some(vectors), Some(embeddings)) = (deps.vectors, deps.embeddings) else {
        return;
    };
    let Ok(result) = embeddings
        .embed(
            std::slice::from_ref(&file.content),
            crate::embeddings::EmbedOpts::default(),
        )
        .await
    else {
        return;
    };
    let Some(vector) = result.first() else {
        return;
    };
    let Some(id) = file.frontmatter.id() else {
        return;
    };
    let _ = vectors
        .upsert(&[(id.to_owned(), file.content.clone(), vector.clone())])
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sanitize::never_store_rule;

    fn clean_fact() -> ExtractedFact {
        ExtractedFact {
            content: "Deployments run on Tuesdays.".to_owned(),
            category: "operational".to_owned(),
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
        }
    }

    fn clean_source() -> ProvenanceSource {
        ProvenanceSource {
            session_key: "s1".to_owned(),
            turn_id: None,
            observed_at: "2026-06-01T00:00:00.000Z".to_owned(),
            quote: String::new(),
            char_start: None,
            char_end: None,
            origin: SourceOrigin::default(),
        }
    }

    #[test]
    fn screen_fact_covers_category_and_full_sources_links() {
        let rules = vec![never_store_rule("TOP_SECRET_ALPHA").unwrap_or_else(|e| panic!("{e}"))];

        let mut fact = clean_fact();
        fact.category = "TOP_SECRET_ALPHA".to_owned();
        assert!(
            !screen_fact(&fact, &PersistRequest::default(), &rules).store,
            "fact.category must be screened"
        );

        let fact = clean_fact();
        let mut req = PersistRequest::default();
        let mut src = clean_source();
        src.origin.title = Some("Spec TOP_SECRET_ALPHA".to_owned());
        req.provenance.sources.push(src);
        assert!(
            !screen_fact(&fact, &req, &rules).store,
            "ProvenanceSource.origin fields must be screened"
        );

        let mut req_link = PersistRequest::default();
        let mut link = MemoryLink::new("relation", "mem-123");
        link.label = Some("TOP_SECRET_ALPHA".to_owned());
        req_link.provenance.links.push(link);
        assert!(
            !screen_fact(&fact, &req_link, &rules).store,
            "MemoryLink.label must be screened"
        );
    }
}
