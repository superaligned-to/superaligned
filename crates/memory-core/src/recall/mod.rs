//! The recall pipeline: seed search, merge, filter, associate, boost,
//! diversify, pack (ported from `apps/server/src/recall.ts`).
//!
//! The whole pipeline runs server-side and returns packed context. The agent
//! never traverses anything.
//!
//! Filtering precedes capping. Capping first fills the user-facing budget with
//! results that policy would have discarded.
//!
//! Three Node responsibilities stay on the service side, because each is I/O
//! or a write:
//!
//! - **Access counting.** `includedMemories` is what reached the context, and
//!   the caller records access for exactly those ids — unless it is replaying
//!   on an agent's behalf, where an operator's look is not the agent's use
//!   (`request.count_access` is that decision; it changes nothing here).
//!   A failure to record costs the signal, never the answer.
//! - **The janitor notice**, read from the ledger and carried on the result
//!   rather than inside the assembled context: the section set is frozen at
//!   five on purpose, and an agent's token budget should not pay for a notice
//!   meant for the person watching.
//! - **The profile text** and the **alias table**: both are provided by the
//!   caller, so this module never reads a file or a clock.
//!
//! The pipeline itself is pure over an injected corpus and an injected `now`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::entity_alias::AliasTable;
use crate::entity_recall::build_entity_section;
use crate::graph::traverse::{
    GraphView, TraversalHit, TraversalOptions, TraversalTelemetry, empty_telemetry, traverse,
};
use crate::js_json::JsonValue;
use crate::js_text::{js_length, js_to_lowercase, split_on_non_word};
use crate::recall_bind::{BindInput, BindVerdict, analyse_bind};
use crate::recall_budget::{
    AssembleResult, Budget, SectionBucket, SectionChunk, assemble_sections,
};
use crate::recall_sections::SectionId;
use crate::search::port::{SearchBackend, SearchHit, SearchOutcome, SearchQuery};
use crate::source::MemorySource;
use crate::temporal::{is_current, is_derived, parse_instant};
use crate::types::MemoryFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    Hook,
    Aclp,
    Mcp,
}

#[must_use]
pub fn gated(prompt: &str) -> bool {
    let p = prompt.trim();
    p.is_empty() || p.starts_with("<task-notification")
}

const ARTIFACT_PREFIXES: [&str; 2] = ["artifacts/", "work/"];

/// How wide the search runs for a given result cap.
#[must_use]
pub fn seed_width(limit: i64) -> i64 {
    (limit * 3).max(limit)
}

/// Traversal knobs, minus the instant, which every recall supplies itself.
pub type GraphRecallOptions = TraversalOptions;

/// What the caller read off the janitor ledger, when it was recent.
#[derive(Clone, Debug, PartialEq)]
pub struct JanitorNotice {
    pub at: String,
    pub run_id: String,
    pub archived: u64,
    pub entity_merges: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecallRequest {
    pub prompt: String,
    /// The write namespace: what journals, the profile and the janitor notice
    /// key on.
    pub namespace: String,
    /// The namespaces to read, defaulting to `[namespace]`. A hit from any
    /// namespace in the set is kept.
    pub namespaces: Option<Vec<String>>,
    /// the instant the run is pinned to; the caller's `now` when absent.
    pub as_of_ms: Option<f64>,
    pub limit: i64,
    pub budget_chars: i64,
    pub budget_tokens: i64,
    /// Collect the per-stage record. Costs an object per candidate, so it is
    /// opt-in rather than always collected.
    pub trace: bool,
    /// Ask which ceiling decided the result. Independent of `trace`.
    pub bind: bool,
    /// False for a replay on an agent's behalf. The service applies it when it
    /// records access; the pipeline itself only reports what was included.
    pub count_access: Option<bool>,
    /// Conclusions the store drew are excluded unless a caller asks for them.
    ///
    /// The default is out rather than in because of a loop the marking alone
    /// cannot close: an agent that receives a conclusion and restates it in a
    /// later turn produces an ordinary observed memory whose content is a
    /// conclusion, and nothing downstream can tell afterwards. A default that
    /// has already leaked cannot be tightened; one that is closed can be
    /// opened.
    pub include_derived: bool,
}

impl RecallRequest {
    #[must_use]
    pub fn new(prompt: impl Into<String>, namespace: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            namespace: namespace.into(),
            namespaces: None,
            as_of_ms: None,
            limit: 10,
            budget_chars: 4000,
            budget_tokens: 1000,
            trace: false,
            bind: false,
            count_access: None,
            include_derived: false,
        }
    }

    #[must_use]
    pub fn with_budget(mut self, chars: i64, tokens: i64) -> Self {
        self.budget_chars = chars;
        self.budget_tokens = tokens;
        self
    }

    #[must_use]
    pub fn with_limit(mut self, limit: i64) -> Self {
        self.limit = limit;
        self
    }
}

/// The trace: what each stage of a recall did, in order.
#[derive(Clone, Debug, PartialEq)]
pub struct RecallTrace {
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
    pub merged: Vec<SearchHit>,
    pub walk: Vec<TraversalHit>,
    pub dropped: Vec<DroppedCandidate>,
    pub ranked: Vec<Scored>,
    pub selected: Vec<Scored>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DroppedCandidate {
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scored {
    pub id: String,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecallResult {
    pub context: String,
    pub truncated: bool,
    pub included_memories: Vec<crate::recall_budget::IncludedMemory>,
    pub omitted: Vec<SectionId>,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    pub seed_count: usize,
    /// Candidates the traversal added on top of the seeds.
    pub expanded_count: usize,
    pub trace: Option<RecallTrace>,
    pub bind: Option<BindVerdict>,
}

/// The alias resolver a recall filters through, boxed so it can be handed to
/// the entity section as one borrowed trait object.
type Resolver = Box<dyn Fn(&str) -> String>;

/// What each candidate is ranked by: the record and its boosted score.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranked {
    pub file: MemoryFile,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallError {
    pub message: String,
}

impl RecallError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for RecallError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RecallError {}

/// Everything a recall reads. The graph is passed as the *view* for the
/// request's read set: the service resolves and caches it through
/// `graph::store::GraphStore`, which owns the revision purge, and a recall
/// works fully without one (seeds only).
pub struct RecallDeps<'a> {
    pub source: &'a dyn MemorySource,
    pub search: &'a mut dyn SearchBackend,
    pub mmr_lambda: f64,
    /// The injected clock. Every instant this pipeline needs comes from here or
    /// from the request; a query about the past is still a read in the present.
    pub now_ms: f64,
    pub graph: Option<&'a GraphView>,
    pub graph_options: Option<GraphRecallOptions>,
    /// The profile text for the request's namespace, already read.
    pub profile: Option<&'a str>,
    /// Where the alias table lives. Absent means every name resolves to itself.
    pub aliases: Option<&'a AliasTable>,
}

/// What one search produced, plus the instant the run is pinned to.
///
/// Split out so the stages after it can run again without searching again. A
/// sweep re-enters assembly once per parameter combination; re-searching would
/// cost an embedding per combination and, worse, would let the instant drift
/// between runs that are supposed to be comparable.
#[derive(Clone, Debug, PartialEq)]
pub struct SeedOutcome {
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    /// Resolved once, so re-running assembly is deterministic.
    pub as_of_ms: f64,
}

/// The seed stage: one search, one pinned instant. A total search failure is an
/// error, not empty context: a caller must be able to tell an outage from a
/// corpus with nothing relevant in it.
pub fn seed_stage(
    deps: &mut RecallDeps<'_>,
    request: &RecallRequest,
) -> Result<SeedOutcome, RecallError> {
    let outcome = deps.search.search(&SearchQuery {
        text: request.prompt.clone(),
        namespace: request.namespace.clone(),
        namespaces: request.namespaces.clone(),
        limit: seed_width(request.limit),
    });
    match outcome {
        SearchOutcome::Err { error } => Err(RecallError::new(error)),
        SearchOutcome::Ok(ok) => Ok(SeedOutcome {
            lexical: ok.lexical,
            vector: ok.vector,
            degraded: ok.degraded,
            degraded_reason: ok.degraded_reason,
            as_of_ms: request.as_of_ms.unwrap_or(deps.now_ms),
        }),
    }
}

/// Widens the seed set by walking the graph. This is the first of three stages
/// kept separate on purpose: traversal produces hundreds, ranking narrows to
/// tens, packing lands on a handful. Keeping them apart is what lets hop depth
/// vary at a fixed token budget and be measured.
///
/// Seeds keep their own scores. A node the traversal also reached never loses
/// its seed relevance to a decayed path score.
#[must_use]
pub fn expand_via_graph(
    graph: Option<&GraphView>,
    graph_options: Option<&GraphRecallOptions>,
    seeds: &[SearchHit],
    as_of_ms: f64,
    walk_sink: Option<&mut Vec<TraversalHit>>,
    telemetry: Option<&mut TraversalTelemetry>,
) -> Vec<SearchHit> {
    let (Some(graph), Some(graph_options)) = (graph, graph_options) else {
        return seeds.to_vec();
    };
    if graph_options.max_hops <= 0 || graph_options.beam_width == 0 {
        return seeds.to_vec();
    }
    if seeds.is_empty() {
        return seeds.to_vec();
    }

    let options = GraphRecallOptions {
        as_of_ms,
        ..*graph_options
    };
    let traversal_seeds: Vec<crate::graph::traverse::Seed> = seeds
        .iter()
        .map(|hit| crate::graph::traverse::Seed {
            id: hit.id.clone(),
            score: hit.score,
        })
        .collect();
    let hits = traverse(graph, &traversal_seeds, &options, telemetry);
    if let Some(sink) = walk_sink {
        sink.extend(hits.iter().cloned());
    }

    let mut merged: BTreeMap<String, f64> = BTreeMap::new();
    for hit in &hits {
        merged.insert(hit.id.clone(), hit.score);
    }
    for seed in seeds {
        let prior = merged.get(&seed.id).copied().unwrap_or(0.0);
        merged.insert(seed.id.clone(), prior.max(seed.score));
    }

    let mut out: Vec<SearchHit> = merged
        .into_iter()
        .map(|(id, score)| SearchHit { id, score })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// Merges the lexical and vector halves. Vector scores are cosine in `[0,1]`;
/// lexical are unbounded BM25. Normalising the lexical side keeps one from
/// swamping the other.
#[must_use]
pub fn merge_hits(lexical: &[SearchHit], vector: &[SearchHit]) -> Vec<SearchHit> {
    let mut best: BTreeMap<String, f64> = BTreeMap::new();
    for hit in lexical {
        let prior = best.get(&hit.id).copied().unwrap_or(0.0);
        best.insert(hit.id.clone(), prior.max(hit.score));
    }
    let max_lexical = {
        let max = lexical
            .iter()
            .map(|hit| hit.score)
            .fold(f64::NEG_INFINITY, f64::max)
            .max(0.0);
        if max == 0.0 { 1.0 } else { max }
    };
    for score in best.values_mut() {
        *score /= max_lexical;
    }
    for hit in vector {
        let prior = best.get(&hit.id).copied().unwrap_or(0.0);
        best.insert(hit.id.clone(), prior.max(hit.score));
    }
    let mut out: Vec<SearchHit> = best
        .into_iter()
        .map(|(id, score)| SearchHit { id, score })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

#[must_use]
pub fn is_generic_recall_excluded(memory_path: &str) -> bool {
    ARTIFACT_PREFIXES.iter().any(|prefix| {
        memory_path.contains(&format!("/{prefix}")) || memory_path.starts_with(prefix)
    })
}

/// The relevance boost: importance and recency. Use is not a term: recall
/// counts the access it serves, so ranking on the count would make the next
/// recall depend on this one.
#[must_use]
pub fn boost(file: &MemoryFile, base: f64, now_ms: f64) -> f64 {
    let importance = match file
        .frontmatter
        .get("importance")
        .and_then(|value| value.get("score"))
    {
        // `fm.importance?.score ?? 0.4`: a value that is not a number reads as
        // NaN in Node, not as the default.
        Some(value) => value.as_f64().unwrap_or(f64::NAN),
        None => 0.4,
    };
    let age_days = match file.frontmatter.created().and_then(parse_instant) {
        Some(created) => ((now_ms - created) / (24.0 * 60.0 * 60.0 * 1000.0)).max(0.0),
        None => f64::NAN,
    };
    let recency = if age_days.is_finite() {
        1.0 / (1.0 + age_days / 30.0)
    } else {
        0.5
    };
    base * (1.0 + 0.5 * importance + 0.3 * recency)
}

/// Maximal marginal relevance over token overlap; no embeddings needed here.
///
/// The comparator is `value > bestValue` — a strict improvement wins, so equal
/// values keep the earlier candidate, and the incoming order is the rank order
/// the caller established.
#[must_use]
pub fn diversify(ranked: &[Ranked], lambda: f64, limit: i64) -> Vec<Ranked> {
    if limit <= 0 {
        return Vec::new();
    }
    let toks: Vec<HashSet<String>> = ranked
        .iter()
        .map(|r| content_tokens(&r.file.content).into_iter().collect())
        .collect();
    let mut sims: Vec<f64> = vec![0.0; ranked.len()];
    let mut remaining: Vec<usize> = (0..ranked.len()).collect();
    let mut chosen: Vec<usize> = Vec::new();

    while !remaining.is_empty() && (chosen.len() as i64) < limit {
        let mut best_index = 0usize;
        let mut best_value = f64::NEG_INFINITY;
        for (index, &c) in remaining.iter().enumerate() {
            let value = lambda * ranked[c].score - (1.0 - lambda) * sims[c];
            if value > best_value {
                best_value = value;
                best_index = index;
            }
        }
        let p = remaining.remove(best_index);
        chosen.push(p);
        for &c in &remaining {
            let overlap = toks[c].iter().filter(|t| toks[p].contains(*t)).count();
            let union = toks[c].len() + toks[p].len() - overlap;
            let sim = if union == 0 {
                0.0
            } else {
                overlap as f64 / union as f64
            };
            sims[c] = sims[c].max(sim);
        }
    }
    chosen.into_iter().map(|i| ranked[i].clone()).collect()
}

/// `content.toLowerCase().split(/[^\p{L}\p{N}]+/u)`, unique, longer than two
/// UTF-16 code units.
fn content_tokens(content: &str) -> Vec<String> {
    let lowered = js_to_lowercase(content);
    let mut out: Vec<String> = Vec::new();
    for token in split_on_non_word(&lowered) {
        if js_length(token) > 2 && !out.iter().any(|seen| seen == token) {
            out.push(token.to_owned());
        }
    }
    out
}

/// A conclusion replaces its evidence in the context; it never joins it.
///
/// `assembleSections` admits memories whole or not at all under a fixed token
/// budget, and a summary outranks its own inputs on relevance — so left alone,
/// consolidation would push real observations out of the context while their
/// status stayed `active`. That is a visibility change achieved by writing,
/// invisible to the ledger and to the state diagram. Dropping the cited inputs
/// when the summary is admitted keeps the trade explicit: you get the
/// conclusion instead of its parts, not as well as some of them.
#[must_use]
pub fn substitute_derived(selected: &[Ranked]) -> Vec<Ranked> {
    let mut superseded: BTreeSet<String> = BTreeSet::new();
    for entry in selected {
        if let Some(JsonValue::Array(items)) = entry.file.frontmatter.get("derivedFrom") {
            for item in items {
                if let Some(id) = item.as_str() {
                    superseded.insert(id.to_owned());
                }
            }
        }
    }
    if superseded.is_empty() {
        return selected.to_vec();
    }
    selected
        .iter()
        .filter(|entry| {
            !entry
                .file
                .frontmatter
                .id()
                .is_some_and(|id| superseded.contains(id))
        })
        .cloned()
        .collect()
}

/// Runs search and assembly in one call.
pub fn recall(
    mut deps: RecallDeps<'_>,
    request: &RecallRequest,
) -> Result<RecallResult, RecallError> {
    let outcome = seed_stage(&mut deps, request)?;
    assembly_stage(&deps, request, &outcome)
}

/// The stages after the seed search, re-runnable without searching again.
pub fn assembly_stage(
    deps: &RecallDeps<'_>,
    request: &RecallRequest,
    seed_outcome: &SeedOutcome,
) -> Result<RecallResult, RecallError> {
    assembly_kept(deps, request, seed_outcome, None)
}

/// `assembly_stage` with the ranked list narrowed to `keep` before
/// diversifying; the trace still records the full ranked list.
pub fn assembly_kept(
    deps: &RecallDeps<'_>,
    request: &RecallRequest,
    seed_outcome: &SeedOutcome,
    keep: Option<&BTreeSet<String>>,
) -> Result<RecallResult, RecallError> {
    let outcome = seed_outcome;
    let as_of_ms = seed_outcome.as_of_ms;
    let namespaces = request
        .namespaces
        .clone()
        .unwrap_or_else(|| vec![request.namespace.clone()]);
    let raw_seeds = merge_hits(&outcome.lexical, &outcome.vector);
    let mut walk: Vec<TraversalHit> = Vec::new();
    let mut telemetry = empty_telemetry();
    let seeds = expand_via_graph(
        deps.graph,
        deps.graph_options.as_ref(),
        &raw_seeds,
        as_of_ms,
        Some(&mut walk),
        Some(&mut telemetry),
    );

    let mut dropped: Vec<DroppedCandidate> = Vec::new();
    let mut by_id: BTreeMap<String, MemoryFile> = BTreeMap::new();
    for hit in &seeds {
        let Some(file) = deps.source.get_memory_by_id(&hit.id) else {
            dropped.push(DroppedCandidate {
                id: hit.id.clone(),
                reason: "no such memory".to_owned(),
            });
            continue;
        };
        let file_namespace = file
            .frontmatter
            .get("namespace")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if !namespaces
            .iter()
            .any(|namespace| namespace == file_namespace)
        {
            dropped.push(DroppedCandidate {
                id: hit.id.clone(),
                reason: "other namespace".to_owned(),
            });
            continue;
        }
        if is_generic_recall_excluded(&file.locator) {
            dropped.push(DroppedCandidate {
                id: hit.id.clone(),
                reason: "artifact path".to_owned(),
            });
            continue;
        }
        if !is_current(&file.frontmatter, as_of_ms) {
            dropped.push(DroppedCandidate {
                id: hit.id.clone(),
                reason: "not current as of instant".to_owned(),
            });
            continue;
        }
        if !request.include_derived && is_derived(&file.frontmatter) {
            dropped.push(DroppedCandidate {
                id: hit.id.clone(),
                reason: "derived".to_owned(),
            });
            continue;
        }
        by_id.insert(hit.id.clone(), file);
    }

    let mut scored: Vec<Ranked> = seeds
        .iter()
        .filter_map(|hit| {
            let file = by_id.get(&hit.id)?;
            Some(Ranked {
                score: boost(file, hit.score, as_of_ms),
                file: file.clone(),
            })
        })
        .collect();
    // `sort((a, b) => b.score - a.score)` in Node is a stable sort, so equal
    // scores keep the seed order.
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let pool: std::borrow::Cow<'_, [Ranked]> = match keep {
        None => std::borrow::Cow::Borrowed(&scored),
        Some(k) => scored
            .iter()
            .filter(|r| r.file.frontmatter.id().is_some_and(|id| k.contains(id)))
            .cloned()
            .collect(),
    };
    let diversified = diversify(&pool, deps.mmr_lambda, request.limit);
    let selected = substitute_derived(&diversified);
    // What a conclusion displaced. The entities section reads the corpus
    // itself, so without this the evidence that stepped aside walks straight
    // back in as supporting text under the same entity.
    let kept: BTreeSet<&str> = selected
        .iter()
        .filter_map(|entry| entry.file.frontmatter.id())
        .collect();
    let displaced: BTreeSet<String> = diversified
        .iter()
        .filter_map(|entry| entry.file.frontmatter.id())
        .filter(|id| !kept.contains(id))
        .map(str::to_owned)
        .collect();

    let mut buckets: Vec<SectionBucket> = Vec::new();
    if let Some(profile) = deps.profile
        && !profile.trim().is_empty()
    {
        buckets.push(SectionBucket::new(
            SectionId::Profile,
            vec![SectionChunk::text(profile.trim())],
        ));
    }

    let parts: Vec<std::borrow::Cow<'_, [MemoryFile]>> = namespaces
        .iter()
        .map(|namespace| deps.source.memories(namespace))
        .collect();
    let corpus: Vec<&MemoryFile> = parts.iter().flat_map(|part| part.iter()).collect();
    let resolve: Option<Resolver> = deps.aliases.map(|table| {
        let table = table.clone();
        Box::new(move |reference: &str| table.resolve(reference)) as Resolver
    });
    let seed_files: Vec<MemoryFile> = selected.iter().map(|entry| entry.file.clone()).collect();
    let entities = build_entity_section(
        &corpus,
        &seed_files,
        as_of_ms,
        resolve.as_deref(),
        &displaced,
    );
    if !entities.is_empty() {
        buckets.push(SectionBucket::new(
            SectionId::Entities,
            vec![SectionChunk::text(entities)],
        ));
    }

    // Marked in the text itself, not only on the record. A reader that only
    // ever sees the assembled context is the one that would otherwise restate
    // a conclusion as an observation.
    let chunks_for = |picked: &[Ranked]| -> Vec<SectionChunk> {
        picked
            .iter()
            .map(|entry| {
                let prefix = if is_derived(&entry.file.frontmatter) {
                    "- (concluded) "
                } else {
                    "- "
                };
                SectionChunk::memory(
                    format!("{prefix}{}", entry.file.content),
                    entry.file.frontmatter.id().unwrap_or_default(),
                    entry.file.locator.clone(),
                )
            })
            .collect()
    };

    let rebuild = |buckets: &[SectionBucket], picked: &[Ranked]| -> Vec<SectionBucket> {
        let mut next: Vec<SectionBucket> = buckets
            .iter()
            .filter(|bucket| bucket.id != SectionId::Memories)
            .cloned()
            .collect();
        let chunks = chunks_for(picked);
        if !chunks.is_empty() {
            next.push(SectionBucket::new(SectionId::Memories, chunks));
        }
        next
    };

    let memory_chunks = chunks_for(&selected);
    if !memory_chunks.is_empty() {
        buckets.push(SectionBucket::new(SectionId::Memories, memory_chunks));
    }

    let budget = Budget {
        chars: request.budget_chars,
        tokens: request.budget_tokens,
    };
    let mut assembled: AssembleResult = assemble_sections(&buckets, budget);

    // Substitution happens before packing, so a conclusion can be cut by the
    // budget after its evidence has already stepped aside — leaving neither.
    // When that happens, re-pack from the unsubstituted set: the evidence
    // competing normally is strictly better than a context missing both.
    let packed_ids: BTreeSet<&str> = assembled
        .included_memories
        .iter()
        .map(|memory| memory.id.as_str())
        .collect();
    let lost_conclusion = selected.iter().any(|entry| {
        is_derived(&entry.file.frontmatter)
            && !entry
                .file
                .frontmatter
                .id()
                .is_some_and(|id| packed_ids.contains(id))
    });
    if lost_conclusion && selected.len() != diversified.len() {
        assembled = assemble_sections(&rebuild(&buckets, &diversified), budget);
    }

    let bind = if request.bind {
        Some(analyse_bind(&BindInput {
            limit: request.limit,
            budget_tokens: request.budget_tokens,
            min_score: deps
                .graph_options
                .as_ref()
                .map_or(0.0, |options| options.min_score),
            hop_decay: deps
                .graph_options
                .as_ref()
                .map_or(1.0, |options| options.hop_decay),
            max_hops: deps
                .graph_options
                .as_ref()
                .map_or(0, |options| options.max_hops),
            beam_width: deps
                .graph_options
                .as_ref()
                .map_or(0, |options| options.beam_width as i64),
            max_nodes: deps
                .graph_options
                .as_ref()
                .map_or(0, |options| options.max_nodes),
            ranked_count: scored.len(),
            selected_count: selected.len(),
            packed_count: assembled.included_memories.len(),
            truncated: assembled.truncated,
            scores: scored.iter().map(|entry| entry.score).collect(),
            telemetry,
        }))
    } else {
        None
    };

    let trace = if request.trace {
        Some(RecallTrace {
            lexical: outcome.lexical.clone(),
            vector: outcome.vector.clone(),
            merged: raw_seeds.clone(),
            walk,
            dropped,
            ranked: scored
                .iter()
                .map(|entry| Scored {
                    id: entry.file.frontmatter.id().unwrap_or_default().to_owned(),
                    score: entry.score,
                })
                .collect(),
            selected: selected
                .iter()
                .map(|entry| Scored {
                    id: entry.file.frontmatter.id().unwrap_or_default().to_owned(),
                    score: entry.score,
                })
                .collect(),
        })
    } else {
        None
    };

    Ok(RecallResult {
        context: assembled.context,
        truncated: assembled.truncated,
        included_memories: assembled.included_memories,
        omitted: assembled.omitted,
        degraded: outcome.degraded,
        degraded_reason: outcome.degraded_reason.clone(),
        seed_count: raw_seeds.len(),
        expanded_count: seeds.len().saturating_sub(raw_seeds.len()),
        trace,
        bind,
    })
}

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod tests;
