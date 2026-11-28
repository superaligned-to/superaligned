//! The recall pipeline: one ranking call, then associate, substitute, pack.
//!
//! The whole pipeline runs server-side and returns packed context. The agent
//! never traverses anything.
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

use std::collections::{BTreeSet, HashSet};

use crate::core::entity_alias::AliasTable;
use crate::core::entity_index::EntityIndex;
use crate::core::graph::traverse::{GraphView, TraversalHit, TraversalOptions};
use crate::core::rank::{
    DroppedCandidate, FieldBoost, RankDeps, RankError, RankRequest, Ranked, Ranking, Weights, rank,
    rejection,
};
use crate::core::search::port::{SearchBackend, SearchHit};
use crate::core::source::MemorySource;
use crate::core::temporal::{is_derived, iso_instant, parse_instant};
use crate::core::types::MemoryFile;
use crate::core::vocab::Vocabulary;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::entity_recall::{build_entity_section, build_entity_section_indexed};
use crate::memory::recall_bind::{BindInput, BindVerdict, analyse_bind};
use crate::memory::recall_budget::{
    AssembleResult, Budget, SectionBucket, SectionChunk, assemble_sections,
};
use crate::memory::recall_sections::SectionId;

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

/// How deep diversification selects: the cap, else by budget.
#[must_use]
pub fn mmr_depth(limit: Option<i64>, budget_tokens: i64) -> i64 {
    limit.unwrap_or_else(|| budget_width(budget_tokens))
}

/// A result-cap setting as a cap: zero or less means none.
#[must_use]
pub fn cap_of(limit: i64) -> Option<i64> {
    (limit > 0).then_some(limit)
}

/// A boost, not a filter: work in one repository still recalls what was
/// learned in another, but a memory from this one wins a near tie.
const SAME_WORKSPACE: f64 = 1.3;

/// The weights memory recall ranks under.
#[must_use]
pub fn weights(mmr_lambda: f64, workspace: Option<&str>) -> Weights {
    Weights {
        importance: 0.5,
        unscored: 0.4,
        recency: 0.3,
        recency_days: 30.0,
        undated: 0.5,
        mmr_lambda,
        boosts: workspace
            .map(|here| FieldBoost {
                field: "workspace".to_owned(),
                value: here.to_owned(),
                factor: SAME_WORKSPACE,
            })
            .into_iter()
            .collect(),
    }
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
pub struct Scored {
    pub id: String,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecallResult {
    pub context: String,
    pub truncated: bool,
    pub included_memories: Vec<crate::memory::recall_budget::IncludedMemory>,
    pub omitted: Vec<SectionId>,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    pub seed_count: usize,
    /// Candidates the traversal added on top of the seeds.
    pub expanded_count: usize,
    pub trace: Option<RecallTrace>,
    pub bind: Option<BindVerdict>,
}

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

/// What packing reads beside the ranking it is handed.
pub struct PackDeps<'a> {
    pub source: &'a dyn MemorySource,
    pub graph: Option<&'a GraphView>,
    pub graph_options: Option<GraphRecallOptions>,
    /// The profile text for the request's namespace, already read.
    pub profile: Option<&'a str>,
    /// Where the alias table lives. Absent means every name resolves to itself.
    pub aliases: Option<&'a AliasTable>,
    pub entities: Option<&'a EntityIndex>,
    pub vocab: &'a Vocabulary,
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

fn english_day(d: chrono::NaiveDate) -> String {
    use chrono::Datelike as _;
    format!(
        "{} {} {} {}",
        d.format("%A"),
        d.day(),
        d.format("%B"),
        d.year()
    )
}

fn day_label(key: &str) -> String {
    chrono::NaiveDate::parse_from_str(key, "%Y-%m-%d").map_or_else(|_| key.to_owned(), english_day)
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

/// Ranks and packs in one call. `turns` packs the source turns of the winning
/// memories, and the turns that matched the prompt themselves, ahead of the
/// memories.
pub fn recall(
    deps: RecallDeps<'_>,
    request: &RecallRequest,
    turns: Option<&TurnSeeds<'_>>,
) -> Result<RecallResult, RankError> {
    let ranking = rank(
        RankDeps {
            source: deps.source,
            search: deps.search,
            now_ms: deps.now_ms,
            graph: deps.graph,
            aliases: deps.aliases,
            communities: None,
        },
        &RankRequest {
            prompt: request.prompt.clone(),
            namespace: request.namespace.clone(),
            namespaces: request.namespaces.clone(),
            as_of_ms: request.as_of_ms,
            width: seed_width(request.limit, request.budget_tokens),
            depth: mmr_depth(request.limit, request.budget_tokens),
            include_derived: request.include_derived,
            graph: deps.graph_options,
            weights: weights(deps.mmr_lambda, request.workspace.as_deref()),
            community_weight: None,
        },
    )?;
    let deps = PackDeps {
        source: deps.source,
        graph: deps.graph,
        graph_options: deps.graph_options,
        profile: deps.profile,
        aliases: deps.aliases,
        entities: deps.entities,
        vocab: deps.vocab,
    };
    Ok(pack(&deps, request, ranking, turns))
}

/// The stages after the ranking: thread neighbours, conclusions in place of
/// their evidence, sections and the budget.
#[must_use]
pub fn pack(
    deps: &PackDeps<'_>,
    request: &RecallRequest,
    ranking: Ranking,
    turns: Option<&TurnSeeds<'_>>,
) -> RecallResult {
    let Ranking {
        lexical,
        vector,
        merged,
        walk,
        telemetry,
        dropped,
        ranked: scored,
        picked: diversified,
        degraded,
        degraded_reason,
        expanded_count,
        as_of_ms,
    } = ranking;
    let namespaces = request
        .namespaces
        .clone()
        .unwrap_or_else(|| vec![request.namespace.clone()]);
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

    let seed_count = merged.len();
    let trace = if request.trace {
        Some(RecallTrace {
            lexical,
            vector,
            merged,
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

    RecallResult {
        context: assembled.context,
        truncated: assembled.truncated,
        included_memories: assembled.included_memories,
        omitted: assembled.omitted,
        degraded,
        degraded_reason,
        seed_count,
        expanded_count,
        trace,
        bind,
    }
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
    use crate::core::graph::store::build_view;
    use crate::core::vocab::{EdgeDef, EdgeRole};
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
