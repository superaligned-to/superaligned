//! Candidate facts become stored memories.
//!
//! Ported from `apps/server/src/persist.ts`. The order is
//! load-bearing: screen, then judge, then dedupe, then write, then supersede.
//! The content hash index is only touched after a write succeeds, so a
//! rejected candidate leaves no phantom entry to suppress a later real one.
//!
//! The semantic-duplicate and vector-index steps take an optional
//! [`VectorIndex`]; without one (the extract-only tests, and any deployment
//! with embeddings disabled) they degrade exactly as the Node path does when
//! `vectors`/`embeddings` are absent.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use memory_core::category_vocab::CategoryVocab;
use memory_core::content_hash::compute_hash;
use memory_core::js_json::JsonValue;
use memory_core::supersession::{plan_contradictions, plan_supersession};
use memory_core::temporal::is_current;
use memory_core::types::{MemoryFile, MemoryLink, MemoryLinkKind};
use memory_core::write_envelope::{
    ComposeOptions, EnvelopeContext, MemoryWriteInput, compose_memory_envelope_in,
    sealed_to_memory_write,
};
use memory_store::port::{MemoryPatch, StorageLike};

use crate::costs::with_cost_stage;
use crate::embeddings::{Embeddings, cosine};
use crate::extraction::ExtractedFact;
use crate::judge::{JudgeOptions, judge_fact_durability};
use crate::llm::LlmClient;
use crate::sanitize::{NeverStoreRule, screen_content};
use memory_core::importance::score_importance_in;

/// The verdict vocabulary the write path emits (the journal's, composed from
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
pub struct PersistJournalRecord {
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

/// The persist request.
#[derive(Clone, Debug, Default)]
pub struct PersistRequest {
    pub facts: Vec<ExtractedFact>,
    pub namespace: String,
    /// The tier's read set: the namespace written plus, under private scope,
    /// the shared one. Dedupe and contradiction detection run over all of it;
    /// supersession only ever closes a record in `namespace`.
    pub namespaces: Vec<String>,
    /// `<machine>/<harness>` of the writing agent; set on private writes only.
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
}

/// The dependencies the write path runs with. `S` is the concrete store: the
/// `StorageLike` trait answers `impl Future`, which is not object-safe.
pub struct PersistDeps<'a, S: StorageLike> {
    pub storage: &'a S,
    pub client: &'a LlmClient,
    pub vectors: Option<&'a dyn VectorIndex>,
    pub embeddings: Option<&'a dyn Embeddings>,
    pub never_store: Vec<NeverStoreRule>,
    pub semantic_dedup_threshold: f64,
    pub importance_threshold: Option<f64>,
    pub judge_enabled: Option<bool>,
    pub categories: Option<&'a CategoryVocab>,
    pub judge_fragment: Option<&'a str>,
    pub now: &'a (dyn Fn() -> String + Sync),
}

/// `persistFacts`.
#[allow(clippy::too_many_lines)]
pub async fn persist_facts<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    request: &PersistRequest,
    journal: &mut (dyn FnMut(PersistJournalRecord) + Send),
) -> Result<PersistOutcome, String> {
    let vocab = deps.categories.cloned().unwrap_or_default();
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
                memory_core::temporal::parse_instant(&(deps.now)()).unwrap_or(f64::NAN),
            )
        }));
    }
    let own = |memory: &MemoryFile| -> bool {
        memory
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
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
        let screen = screen_content(&fact.content, &deps.never_store);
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
                journal,
                &mut outcome,
                &fact.content,
                reason,
                screen.reason.as_deref().unwrap_or(""),
                None,
            )
            .await;
            continue;
        }

        let hash = compute_hash(&fact.content);
        if let Some(kept_id) = by_hash.get(&hash) {
            let kept_id = kept_id.clone();
            reject(
                deps,
                journal,
                &mut outcome,
                &fact.content,
                "duplicate",
                "exact content match",
                Some(&kept_id),
            )
            .await;
            bump_recurrence(deps, request, &kept_id).await;
            continue;
        }

        let verdict = with_cost_stage(
            "judge",
            judge_fact_durability(
                deps.client,
                fact,
                &JudgeOptions {
                    enabled: deps.judge_enabled,
                    signal: None,
                    fragment: deps.judge_fragment.map(str::to_owned),
                },
            ),
        )
        .await;
        if !verdict.keep {
            reject(
                deps,
                journal,
                &mut outcome,
                &fact.content,
                "judge",
                &verdict.reason,
                None,
            )
            .await;
            continue;
        }

        let importance = score_importance_in(
            &fact.content,
            &fact.category,
            &vocab,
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
                journal,
                &mut outcome,
                &fact.content,
                "importance",
                &detail,
                None,
            )
            .await;
            continue;
        }

        if let Some((kept_id, detail)) = semantic_duplicate(deps, &fact.content).await {
            reject(
                deps,
                journal,
                &mut outcome,
                &fact.content,
                "semantic_duplicate",
                &detail,
                Some(&kept_id),
            )
            .await;
            bump_recurrence(deps, request, &kept_id).await;
            continue;
        }

        let at = (deps.now)();
        // A claim another tier already holds is linked, never closed: closing
        // writes `supersededBy` on that record, and a private write leaves
        // shared untouched.
        let mut candidate_frontmatter = frontmatter_for(fact, request, &vocab, &at);
        let _ = &mut candidate_frontmatter;
        let mut links: Vec<MemoryLink> = plan_contradictions(
            &candidate_frontmatter,
            &corpus
                .iter()
                .filter(|memory| !own(memory))
                .cloned()
                .collect::<Vec<_>>(),
        )
        .iter()
        .filter_map(|plan| {
            plan.predecessor.frontmatter.id().map(|id| MemoryLink {
                kind: MemoryLinkKind::Contradicts,
                target_id: id.to_owned(),
            })
        })
        .collect();

        links.extend(fact.links.iter().filter_map(|(kind, target)| {
            MemoryLinkKind::parse(kind).map(|kind| MemoryLink {
                kind,
                target_id: target.clone(),
            })
        }));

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
                source_turn_ids: Some(crate::sources::link_turns(
                    &fact.content,
                    fact.quote.as_deref(),
                    &request.turns,
                )),
                sources: fact.quote.as_ref().map(|quote| {
                    vec![memory_core::types::ProvenanceSource {
                        session_key: request.session_key.clone(),
                        turn_id: None,
                        observed_at: request.observed_at.clone().unwrap_or_else(|| at.clone()),
                        quote: quote.clone(),
                        char_start: None,
                        char_end: None,
                    }]
                }),
                ..MemoryWriteInput::default()
            },
            &EnvelopeContext {
                now: at.clone(),
                session_key: request.session_key.clone(),
            },
            ComposeOptions { salvage: true },
            &vocab,
        )
        .map_err(|error| error.message)?;

        if !fact.relations.is_empty() {
            envelope.frontmatter.set(
                "relations",
                JsonValue::Array(
                    fact.relations
                        .iter()
                        .map(|(ty, target)| {
                            JsonValue::Object(vec![
                                ("type".to_owned(), JsonValue::String(ty.clone())),
                                ("target".to_owned(), JsonValue::String(target.clone())),
                            ])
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
        journal(PersistJournalRecord {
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

/// The candidate's frontmatter view for the contradiction plan (the persisted
/// envelope is composed later; these are the fields the plan reads).
fn frontmatter_for(
    fact: &ExtractedFact,
    request: &PersistRequest,
    vocab: &CategoryVocab,
    at: &str,
) -> memory_core::types::MemoryFrontmatter {
    let category = if vocab.knows(&fact.category) {
        fact.category.as_str()
    } else {
        "fact"
    };
    let mut frontmatter = memory_core::types::MemoryFrontmatter::new_named(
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
            JsonValue::Object(
                attributes
                    .iter()
                    .map(|(key, value)| (key.clone(), JsonValue::String(value.clone())))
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
    JsonValue::Number(value).to_display_string()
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

async fn reject<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    journal: &mut (dyn FnMut(PersistJournalRecord) + Send),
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
    journal(PersistJournalRecord {
        verdict: reason.to_owned(),
        content: content.to_owned(),
        detail: Some(detail.to_owned()),
        kept_id: kept_id.map(str::to_owned),
        memory_id: None,
    });
}

/// A duplicate verdict is repetition of a claim the store already holds, so it
/// counts against the keeper. Only observed writes count: an import re-run and
/// an operator restatement are not recurrence, and a private write never bumps
/// a shared record it lost to. A failed counter write is noise, not a lost
/// fact.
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
    let now_ms = memory_core::temporal::parse_instant(&(deps.now)()).unwrap_or(f64::NAN);
    if !is_current(&kept.frontmatter, now_ms)
        || kept
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            != Some(request.namespace.as_str())
    {
        return;
    }
    let _ = deps.storage.record_recurrence(kept_id, &(deps.now)()).await;
}

/// `semanticDuplicate`: degrade rather than fail the write — dedup is a quality
/// gate, not a correctness one, and a lost memory is unrecoverable.
async fn semantic_duplicate<S: StorageLike>(
    deps: &PersistDeps<'_, S>,
    content: &str,
) -> Option<(String, String)> {
    let (vectors, embeddings) = (deps.vectors?, deps.embeddings?);
    let query = with_cost_stage(
        "embed: write",
        embeddings.embed(
            std::slice::from_ref(&content.to_owned()),
            crate::embeddings::EmbedOpts::default(),
        ),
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
    let Ok(result) = with_cost_stage(
        "embed: write",
        embeddings.embed(
            std::slice::from_ref(&file.content),
            crate::embeddings::EmbedOpts::default(),
        ),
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

/// Cosine similarity, exposed for parity with the Node `persist.ts` export.
#[must_use]
pub fn cosine_of(a: &[f64], b: &[f64]) -> f64 {
    cosine(a, b)
}
