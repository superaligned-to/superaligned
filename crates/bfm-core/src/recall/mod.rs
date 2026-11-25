//! The recall pipeline: seed search, merge, filter, associate, boost,
//! diversify, pack.
//!
//! The whole pipeline runs server-side and returns packed context. The agent
//! never traverses anything.
//!
//! Filtering precedes capping. Capping first fills the user-facing budget with
//! results that policy would have discarded.
//!
//! Two Node responsibilities stay on the service side, because each is I/O
//! or a write:
//!
//! - **Access counting.** `includedMemories` is what reached the context, and
//!   the caller records access for exactly those ids — unless it is replaying
//!   on an agent's behalf, where an operator's look is not the agent's use
//!   (`request.count_access` is that decision; it changes nothing here).
//!   A failure to record costs the signal, never the answer.
//! - **The profile text** and the **alias table**: both are provided by the
//!   caller, so this module never reads a file or a clock.
//!
//! The pipeline itself is pure over an injected corpus and an injected `now`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::entity_alias::{AliasTable, normalize_entity};
use crate::entity_recall::{EntityIndex, build_entity_section, build_entity_section_indexed};
use crate::graph::traverse::{
    GraphView, TraversalHit, TraversalOptions, TraversalTelemetry, empty_telemetry, traverse,
};
use crate::graph::types::{ENTITY_PREFIX, NodeKind, is_entity_node};
use crate::recall_bind::{BindInput, BindVerdict, analyse_bind};
use crate::recall_budget::{
    AssembleResult, Budget, SectionBucket, SectionChunk, assemble_sections,
};
use crate::recall_sections::SectionId;
use crate::search::bm25::words;
use crate::search::port::{SearchBackend, SearchHit, SearchOutcome, SearchQuery};
use crate::source::MemorySource;
use crate::temporal::{is_current, is_derived, iso_instant, parse_instant};
use crate::types::MemoryFile;
use crate::vocab::Vocabulary;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    Hook,
    Aclp,
    Mcp,
}

#[must_use]
pub fn skipped(prompt: &str) -> bool {
    let p = prompt.trim();
    p.is_empty() || p.starts_with("<task-notification")
}

/// The best query cosine, against a memory or a source turn, when it is under
/// `floor`: a prompt whose closest memory or turn is that far away has nothing
/// to recall, so a prompt-time caller injects nothing. No vector evidence, or a
/// zero floor, never abstains.
#[must_use]
pub fn abstain_below(trace: &RecallTrace, turn_vector: &[SearchHit], floor: f64) -> Option<f64> {
    if floor <= 0.0 {
        return None;
    }

    let best = trace
        .vector
        .iter()
        .chain(turn_vector)
        .map(|hit| hit.score)
        .reduce(f64::max)?;

    (best < floor).then_some(best)
}

const ARTIFACT_PREFIXES: [&str; 2] = ["artifacts/", "work/"];

/// How many candidates a budget-filled recall draws: the search width and the
/// MMR depth when no result cap is set.
#[must_use]
pub fn budget_width(budget_tokens: i64) -> i64 {
    (budget_tokens / 16).clamp(30, 300)
}

/// How wide the search runs: three per result under a cap, else by budget.
#[must_use]
pub fn seed_width(limit: Option<i64>, budget_tokens: i64) -> i64 {
    match limit {
        Some(n) => (n * 3).max(n),
        None => budget_width(budget_tokens),
    }
}

/// A result-cap setting as a cap: zero or less means none.
#[must_use]
pub fn cap_of(limit: i64) -> Option<i64> {
    (limit > 0).then_some(limit)
}

/// Traversal knobs, minus the instant, which every recall supplies itself.
pub type GraphRecallOptions = TraversalOptions;

#[derive(Clone, Debug, PartialEq)]
pub struct RecallRequest {
    pub prompt: String,
    /// The write namespace: what queues and the profile key on.
    pub namespace: String,
    /// The namespaces to read, defaulting to `[namespace]`. A hit from any
    /// namespace in the set is kept.
    pub namespaces: Option<Vec<String>>,
    /// the instant the run is pinned to; the caller's `now` when absent.
    pub as_of_ms: Option<f64>,
    /// A cap on packed memories. Absent, the token budget alone decides.
    pub limit: Option<i64>,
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
    /// The repository or directory the caller works in; a memory captured
    /// there ranks above an equal one from elsewhere.
    pub workspace: Option<String>,
}

impl RecallRequest {
    #[must_use]
    pub fn new(prompt: impl Into<String>, namespace: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            namespace: namespace.into(),
            namespaces: None,
            as_of_ms: None,
            limit: None,
            budget_chars: 4000,
            budget_tokens: 1000,
            trace: false,
            bind: false,
            count_access: None,
            include_derived: false,
            workspace: None,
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
        self.limit = Some(limit);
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
    pub entities: Option<&'a EntityIndex>,
    pub vocab: &'a Vocabulary,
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
    seed_stage_width(
        deps,
        request,
        seed_width(request.limit, request.budget_tokens),
    )
}

/// The seed stage at an explicit search width, for a sweep that searches once
/// for its widest combination.
pub fn seed_stage_width(
    deps: &mut RecallDeps<'_>,
    request: &RecallRequest,
    width: i64,
) -> Result<SeedOutcome, RecallError> {
    let outcome = deps.search.search(&SearchQuery {
        text: request.prompt.clone(),
        namespace: request.namespace.clone(),
        namespaces: request.namespaces.clone(),
        limit: width,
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

/// Sums the two halves, lexical scaled to its top hit and cosine as is, then
/// scales the sum so the best hit is 1.0. A hit both halves found outranks one
/// only BM25 found, and the score gaps inside each half survive; rank fusion
/// threw those gaps away and lost recall on the labelled sets.
#[must_use]
pub fn merge_hits(lexical: &[SearchHit], vector: &[SearchHit]) -> Vec<SearchHit> {
    let top_lexical = lexical.iter().map(|hit| hit.score).fold(0.0, f64::max);
    let mut fused: BTreeMap<String, f64> = BTreeMap::new();
    for (list, scale) in [(lexical, top_lexical), (vector, 1.0)] {
        let mut best: BTreeMap<&str, f64> = BTreeMap::new();
        for hit in list {
            let score = if scale > 0.0 { hit.score / scale } else { 0.0 };
            let prior = best.entry(hit.id.as_str()).or_insert(score);
            *prior = prior.max(score);
        }
        for (id, score) in best {
            *fused.entry(id.to_owned()).or_insert(0.0) += score;
        }
    }
    let top = fused.values().copied().fold(0.0, f64::max);
    let mut out: Vec<SearchHit> = fused
        .into_iter()
        .map(|(id, score)| SearchHit {
            id,
            score: if top > 0.0 { score / top } else { 0.0 },
        })
        .collect();
    out.sort_by(by_score_then_id);
    out
}

fn by_score_then_id(a: &SearchHit, b: &SearchHit) -> std::cmp::Ordering {
    b.score
        .partial_cmp(&a.score)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| a.id.cmp(&b.id))
}

/// Entity nodes the prompt names, by their own spelling or by an alias that
/// resolves to them. A name shared by many memories says less about which ones
/// matter, so the seed score falls with the entity's degree.
#[must_use]
pub fn entity_seeds(
    graph: &GraphView,
    prompt: &str,
    aliases: Option<&AliasTable>,
) -> Vec<SearchHit> {
    let lowered = prompt.to_lowercase();
    let query = words(&lowered);
    let mut names: Vec<String> = graph
        .nodes
        .values()
        .filter(|node| node.kind == NodeKind::Entity)
        .filter_map(|node| node.id.strip_prefix(ENTITY_PREFIX).map(str::to_owned))
        .collect();
    if let Some(table) = aliases {
        names.extend(table.entries().iter().map(|e| normalize_entity(&e.from)));
    }
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for name in names.iter().filter(|name| named_in(&query, name)) {
        let canon = aliases.map_or_else(|| name.clone(), |table| table.resolve(name));
        let id = format!("{ENTITY_PREFIX}{canon}");
        if graph.nodes.contains_key(&id) {
            ids.insert(id);
        }
    }
    ids.into_iter()
        .map(|id| {
            let degree = graph.adjacency.get(&id).map_or(1, Vec::len).max(1);
            SearchHit {
                score: 1.0 / (1.0 + (degree as f64).ln()),
                id,
            }
        })
        .collect()
}

fn named_in(query: &[&str], name: &str) -> bool {
    let bare = name.rsplit_once(':').map_or(name, |(_, rest)| rest);
    [name, bare].into_iter().any(|n| {
        let toks = words(n);
        toks.iter().any(|t| t.chars().count() > 2) && query.windows(toks.len()).any(|w| w == toks)
    })
}

fn rejection(
    file: &MemoryFile,
    namespaces: &[String],
    as_of_ms: f64,
    include_derived: bool,
) -> Option<&'static str> {
    let ns = file
        .frontmatter
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !namespaces.iter().any(|n| n == ns) {
        return Some("other namespace");
    }
    if is_generic_recall_excluded(&file.locator) {
        return Some("artifact path");
    }
    if !is_current(&file.frontmatter, as_of_ms) {
        return Some("not current as of instant");
    }
    if !include_derived && is_derived(&file.frontmatter) {
        return Some("derived");
    }
    None
}

/// Each memory followed by its adjacent turns from the same thread, the group
/// in time order, so a fact arrives with the detail and date its neighbours
/// carry.
fn with_neighbours(
    picked: &[Ranked],
    graph: Option<&GraphView>,
    source: &dyn MemorySource,
    admit: &dyn Fn(&MemoryFile) -> bool,
) -> Vec<Ranked> {
    let Some(graph) = graph else {
        return picked.to_vec();
    };
    let Some(thread_kind) = graph.thread_kind.as_deref() else {
        return picked.to_vec();
    };
    let mut seen: HashSet<String> = picked
        .iter()
        .filter_map(|r| r.file.frontmatter.id().map(str::to_owned))
        .collect();
    let mut out: Vec<Ranked> = Vec::with_capacity(picked.len());
    for winner in picked {
        let id = winner.file.frontmatter.id().unwrap_or_default();
        let mut group = vec![winner.clone()];
        for edge in graph.adjacency.get(id).map_or(&[][..], Vec::as_slice) {
            if edge.kind != thread_kind || edge.label.is_some() || edge.confidence < ADJACENT_TURN {
                continue;
            }
            let other = if edge.from == id {
                &edge.to
            } else {
                &edge.from
            };
            if seen.contains(other) {
                continue;
            }
            let Some(file) = source.get_memory_by_id(other).filter(|f| admit(f)) else {
                continue;
            };
            seen.insert(other.clone());
            group.push(Ranked {
                file,
                score: winner.score,
            });
        }
        group.sort_by_key(|r| r.file.frontmatter.created().map(str::to_owned));
        out.extend(group);
    }
    out
}

/// Confidence of turns one step apart in a thread.
const ADJACENT_TURN: f64 = 0.5;

fn day(at: Option<&str>) -> Option<String> {
    parse_instant(at?.trim())
        .and_then(iso_instant)
        .map(|iso| iso.chars().take(10).collect())
}

/// The day a memory is listed under (when it happened, else when it was said) and, when
/// those differ, the day it was said.
fn days_of(file: &MemoryFile) -> (Option<String>, Option<String>) {
    let fm = &file.frontmatter;
    let happened = day(fm.valid_at());
    let said = day(fm.get("observedAt").and_then(Value::as_str)).or_else(|| day(fm.created()));
    match (happened, said) {
        (Some(h), Some(s)) if h != s => (Some(h), Some(s)),
        (Some(h), _) => (Some(h), None),
        (None, s) => (s, None),
    }
}

fn day_label(key: &str) -> String {
    chrono::NaiveDate::parse_from_str(key, "%Y-%m-%d")
        .map_or_else(|_| key.to_owned(), bfm_reldate::english_day)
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

/// A boost, not a filter: work in one repository still recalls what was
/// learned in another, but a memory from this one wins a near tie.
const SAME_WORKSPACE: f64 = 1.3;

fn here(file: &MemoryFile, workspace: Option<&str>) -> f64 {
    match (
        workspace,
        file.frontmatter.get("workspace").and_then(Value::as_str),
    ) {
        (Some(want), Some(got)) if want == got => SAME_WORKSPACE,
        _ => 1.0,
    }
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
    let mut interned: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let toks: Vec<Vec<u32>> = ranked
        .iter()
        .map(|r| {
            let mut ids: Vec<u32> = content_tokens(&r.file.content)
                .into_iter()
                .map(|token| {
                    let next = interned.len() as u32;
                    *interned.entry(token).or_insert(next)
                })
                .collect();
            ids.sort_unstable();
            ids
        })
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
            let overlap = sorted_overlap(&toks[c], &toks[p]);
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

fn sorted_overlap(a: &[u32], b: &[u32]) -> usize {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                n += 1;
                i += 1;
                j += 1;
            }
        }
    }
    n
}

fn content_tokens(content: &str) -> Vec<String> {
    let lowered = content.to_lowercase();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    for token in words(&lowered) {
        if token.chars().count() > 2 && seen.insert(token) {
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
        if let Some(Value::Array(items)) = entry.file.frontmatter.get("derivedFrom") {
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
    assembly_sourced(deps, request, seed_outcome, keep, None)
}

/// `assembly_kept` with the source turns of the winning memories, and the
/// turns that matched the prompt themselves, packed ahead of the memories.
pub fn assembly_sourced(
    deps: &RecallDeps<'_>,
    request: &RecallRequest,
    seed_outcome: &SeedOutcome,
    keep: Option<&BTreeSet<String>>,
    turns: Option<&TurnSeeds<'_>>,
) -> Result<RecallResult, RecallError> {
    let outcome = seed_outcome;
    let as_of_ms = seed_outcome.as_of_ms;
    let namespaces = request
        .namespaces
        .clone()
        .unwrap_or_else(|| vec![request.namespace.clone()]);
    let raw_seeds = merge_hits(&outcome.lexical, &outcome.vector);
    let named = deps
        .graph
        .map(|graph| entity_seeds(graph, &request.prompt, deps.aliases))
        .unwrap_or_default();
    let mut walk: Vec<TraversalHit> = named
        .iter()
        .map(|hit| TraversalHit {
            id: hit.id.clone(),
            score: hit.score,
            hops: 0,
            via: None,
            from: None,
        })
        .collect();
    let mut telemetry = empty_telemetry();
    let mut seeds = expand_via_graph(
        deps.graph,
        deps.graph_options.as_ref(),
        &[raw_seeds.as_slice(), named.as_slice()].concat(),
        as_of_ms,
        Some(&mut walk),
        Some(&mut telemetry),
    );
    seeds.retain(|hit| !is_entity_node(&hit.id));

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
        if let Some(reason) = rejection(&file, &namespaces, as_of_ms, request.include_derived) {
            dropped.push(DroppedCandidate {
                id: hit.id.clone(),
                reason: reason.to_owned(),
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
                score: boost(file, hit.score, as_of_ms) * here(file, request.workspace.as_deref()),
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
    let depth = request
        .limit
        .unwrap_or_else(|| budget_width(request.budget_tokens));
    let diversified = diversify(&pool, deps.mmr_lambda, depth);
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

    let resolver = deps
        .aliases
        .map(|table| move |reference: &str| table.resolve(reference));
    let resolve = resolver.as_ref().map(|f| f as &dyn Fn(&str) -> String);
    let seed_files: Vec<MemoryFile> = selected.iter().map(|entry| entry.file.clone()).collect();
    let entities = if let Some(index) = deps.entities {
        build_entity_section_indexed(
            deps.vocab,
            index,
            deps.source,
            &seed_files,
            as_of_ms,
            resolve,
            &displaced,
        )
    } else {
        let parts: Vec<std::borrow::Cow<'_, [MemoryFile]>> = namespaces
            .iter()
            .map(|namespace| deps.source.memories(namespace))
            .collect();
        let corpus: Vec<&MemoryFile> = parts.iter().flat_map(|part| part.iter()).collect();
        build_entity_section(
            deps.vocab,
            &corpus,
            &seed_files,
            as_of_ms,
            resolve,
            &displaced,
        )
    };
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
                let (listed, said) = days_of(&entry.file);
                let said = said.map_or_else(String::new, |s| format!("(said {}) ", day_label(&s)));
                let concluded = if is_derived(&entry.file.frontmatter) {
                    "(concluded) "
                } else {
                    ""
                };
                let chunk = SectionChunk::memory(
                    format!("- {said}{concluded}{}", entry.file.content),
                    entry.file.frontmatter.id().unwrap_or_default(),
                    entry.file.locator.clone(),
                );
                match listed {
                    Some(key) => {
                        let label = day_label(&key);
                        chunk.on_day(key, label)
                    }
                    None => chunk,
                }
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

    let admit = |file: &MemoryFile| {
        rejection(file, &namespaces, as_of_ms, request.include_derived).is_none()
            && keep.is_none_or(|k| file.frontmatter.id().is_some_and(|id| k.contains(id)))
    };
    let grouped = |picked: &[Ranked]| with_neighbours(picked, deps.graph, deps.source, &admit);
    let budget = Budget {
        chars: usize::try_from(request.budget_chars).unwrap_or(0),
        tokens: usize::try_from(request.budget_tokens).unwrap_or(0),
    };
    if let Some(seeds) = turns {
        let chunks = sources::source_chunks(&selected, seeds, budget.tokens);
        if !chunks.is_empty() {
            buckets.push(SectionBucket::new(SectionId::Transcript, chunks));
        }
    }
    let memory_chunks = chunks_for(&grouped(&selected));
    if !memory_chunks.is_empty() {
        buckets.push(SectionBucket::new(SectionId::Memories, memory_chunks));
    }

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
        assembled = assemble_sections(&rebuild(&buckets, &grouped(&diversified)), budget);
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

mod sources;
pub use sources::TurnSeeds;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
#[test]
fn neighbours_use_the_graphs_thread_role() {
    use crate::graph::store::build_view;
    use crate::vocab::{EdgeDef, EdgeRole};
    use fixtures::{mem, source_of};

    let files = [
        mem("a", "first", "team", &[("threadId", "s".into())]),
        mem("b", "second", "team", &[("threadId", "s".into())]),
    ];
    let source = source_of(&files);
    let picked = [Ranked {
        file: files[0].clone(),
        score: 0.9,
    }];
    let vocab = Vocabulary::new(
        Vec::new(),
        "",
        Vec::new(),
        vec![EdgeDef {
            name: "nearby".to_owned(),
            weight: 0.25,
            timeless: true,
            role: EdgeRole::Thread,
        }],
    )
    .unwrap_or_else(|err| panic!("{err}"));
    let view = build_view(&files, None, &vocab);
    let grouped = with_neighbours(&picked, Some(&view), &source, &|_| true);
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[1].file.frontmatter.id(), Some("b"));

    let open = build_view(&files, None, &Vocabulary::default());
    assert_eq!(
        with_neighbours(&picked, Some(&open), &source, &|_| true),
        picked
    );
}
