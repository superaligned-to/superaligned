//! The ranking call: seed search, merge, traverse, filter, boost, diversify.
//!
//! One call returns the ranked candidates and what each stage did. The weights
//! are the request's; what becomes of the candidates is the caller's.
//!
//! Filtering precedes capping. Capping first fills the caller's depth with
//! results that policy would have discarded.
//!
//! The alias table is provided by the caller, so this module never reads a
//! file or a clock: the call is pure over an injected corpus and an injected
//! `now`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::Value;

use crate::core::entity_alias::{AliasTable, normalize_entity};
use crate::core::graph::traverse::{
    GraphView, TraversalHit, TraversalOptions, TraversalTelemetry, empty_telemetry, traverse,
};
use crate::core::graph::types::{ENTITY_PREFIX, NodeKind};
use crate::core::search::bm25::words;
use crate::core::search::community::{CommunityMap, boost_by_community};
use crate::core::search::port::{SearchBackend, SearchHit, SearchOutcome, SearchQuery};
use crate::core::source::MemorySource;
use crate::core::temporal::{is_current, is_derived, parse_instant};
use crate::core::types::MemoryFile;

const ARTIFACT_PREFIXES: [&str; 2] = ["artifacts/", "work/"];

/// A multiplier on every candidate whose frontmatter `field` holds `value`.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldBoost {
    pub field: String,
    pub value: String,
    pub factor: f64,
}

/// The weights one ranking runs under. None has a default here: the caller
/// supplies every one.
#[derive(Clone, Debug, PartialEq)]
pub struct Weights {
    /// How far a memory's importance score lifts its relevance.
    pub importance: f64,
    /// The importance of a memory that carries no score.
    pub unscored: f64,
    /// How far recency lifts relevance.
    pub recency: f64,
    /// The age in days at which the recency term has halved.
    pub recency_days: f64,
    /// The recency of a memory with no readable creation instant.
    pub undated: f64,
    /// MMR's trade between relevance (1.0) and diversity (0.0).
    pub mmr_lambda: f64,
    pub boosts: Vec<FieldBoost>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankRequest {
    pub prompt: String,
    /// The write namespace: what the search keys on when no read set is given.
    pub namespace: String,
    /// The namespaces to read, defaulting to `[namespace]`. A hit from any
    /// namespace in the set is kept.
    pub namespaces: Option<Vec<String>>,
    /// the instant the run is pinned to; the caller's `now` when absent.
    pub as_of_ms: Option<f64>,
    /// How many candidates the seed search draws.
    pub width: i64,
    /// How many candidates diversification keeps.
    pub depth: i64,
    /// Conclusions the store drew are excluded unless a caller asks for them.
    ///
    /// The default is out rather than in because of a loop the marking alone
    /// cannot close: an agent that receives a conclusion and restates it in a
    /// later turn produces an ordinary observed memory whose content is a
    /// conclusion, and nothing downstream can tell afterwards. A default that
    /// has already leaked cannot be tightened; one that is closed can be
    /// opened.
    pub include_derived: bool,
    /// Traversal knobs, minus the instant, which every ranking supplies
    /// itself. Absent, the seeds are ranked without a walk.
    pub graph: Option<TraversalOptions>,
    pub weights: Weights,
    /// Optional weight boosting candidates that share a community with top
    /// seeds when [`RankDeps::communities`] is supplied.
    pub community_weight: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DroppedCandidate {
    pub id: String,
    pub reason: String,
}

/// What each candidate is ranked by: the record and its boosted score.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranked {
    pub file: MemoryFile,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RankError {
    pub message: String,
}

impl RankError {
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for RankError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for RankError {}

/// Everything a ranking reads. The graph is passed as the *view* for the
/// request's read set: the service resolves and caches it through
/// `graph::store::GraphStore`, which owns the revision purge, and a ranking
/// works fully without one (seeds only).
pub struct RankDeps<'a> {
    pub source: &'a dyn MemorySource,
    pub search: &'a mut dyn SearchBackend,
    /// The injected clock. Every instant this call needs comes from here or
    /// from the request; a query about the past is still a read in the present.
    pub now_ms: f64,
    pub graph: Option<&'a GraphView>,
    /// Where the alias table lives. Absent means every name resolves to itself.
    pub aliases: Option<&'a AliasTable>,
    /// Optional derived community partition for one `(run_id, level)` used when
    /// [`RankRequest::community_weight`] is positive.
    pub communities: Option<&'a CommunityMap>,
}

/// What one search produced, plus the instant the run is pinned to.
#[derive(Clone, Debug, PartialEq)]
pub struct SeedOutcome {
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    /// Resolved once, so every later stage reads the same instant.
    pub as_of_ms: f64,
}

/// What one ranking produced: the candidates and what each stage did.
#[derive(Clone, Debug, PartialEq)]
pub struct Ranking {
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<SearchHit>,
    pub merged: Vec<SearchHit>,
    pub walk: Vec<TraversalHit>,
    pub telemetry: TraversalTelemetry,
    pub dropped: Vec<DroppedCandidate>,
    /// Every candidate that survived filtering, best first.
    pub ranked: Vec<Ranked>,
    /// The diversified head of `ranked`, at most `depth` long.
    pub picked: Vec<Ranked>,
    pub degraded: bool,
    pub degraded_reason: Option<String>,
    /// Candidates the traversal added on top of the seeds.
    pub expanded_count: usize,
    /// The instant the run was pinned to.
    pub as_of_ms: f64,
}

/// The seed stage: one search, one pinned instant. A total search failure is an
/// error, not an empty ranking: a caller must be able to tell an outage from a
/// corpus with nothing relevant in it.
pub fn seed_stage(
    deps: &mut RankDeps<'_>,
    request: &RankRequest,
) -> Result<SeedOutcome, RankError> {
    let outcome = deps.search.search(&SearchQuery {
        text: request.prompt.clone(),
        namespace: request.namespace.clone(),
        namespaces: request.namespaces.clone(),
        limit: request.width,
    });
    match outcome {
        SearchOutcome::Err { error } => Err(RankError::new(error)),
        SearchOutcome::Ok(ok) => Ok(SeedOutcome {
            lexical: ok.lexical,
            vector: ok.vector,
            degraded: ok.degraded,
            degraded_reason: ok.degraded_reason,
            as_of_ms: request.as_of_ms.unwrap_or(deps.now_ms),
        }),
    }
}

/// Widens the seed set by walking the graph. Traversal produces hundreds and
/// ranking narrows to tens; keeping them apart is what lets hop depth vary at
/// a fixed depth and be measured.
///
/// Seeds keep their own scores. A node the traversal also reached never loses
/// its seed relevance to a decayed path score.
#[must_use]
pub fn expand_via_graph(
    graph: Option<&GraphView>,
    graph_options: Option<&TraversalOptions>,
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

    let options = TraversalOptions {
        as_of_ms,
        ..*graph_options
    };
    let traversal_seeds: Vec<crate::core::graph::traverse::Seed> = seeds
        .iter()
        .map(|hit| crate::core::graph::traverse::Seed {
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

/// Why a record may not be ranked for this read set and instant, or `None`.
#[must_use]
pub fn rejection(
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

#[must_use]
pub fn is_generic_recall_excluded(memory_path: &str) -> bool {
    ARTIFACT_PREFIXES.iter().any(|prefix| {
        memory_path.contains(&format!("/{prefix}")) || memory_path.starts_with(prefix)
    })
}

/// The relevance boost: importance and recency. Use is not a term: a caller
/// counts the access it serves, so ranking on the count would make the next
/// ranking depend on this one.
#[must_use]
pub fn boost(file: &MemoryFile, base: f64, now_ms: f64, weights: &Weights) -> f64 {
    let importance = match file
        .frontmatter
        .get("importance")
        .and_then(|value| value.get("score"))
    {
        // A score that is not a number reads as NaN, not as the unscored
        // default.
        Some(value) => value.as_f64().unwrap_or(f64::NAN),
        None => weights.unscored,
    };
    let age_days = match file.frontmatter.created().and_then(parse_instant) {
        Some(created) => ((now_ms - created) / (24.0 * 60.0 * 60.0 * 1000.0)).max(0.0),
        None => f64::NAN,
    };
    let recency = if age_days.is_finite() {
        1.0 / (1.0 + age_days / weights.recency_days)
    } else {
        weights.undated
    };
    base * (1.0 + weights.importance * importance + weights.recency * recency)
}

fn matched(file: &MemoryFile, boosts: &[FieldBoost]) -> f64 {
    boosts
        .iter()
        .filter(|b| {
            file.frontmatter.get(&b.field).and_then(Value::as_str) == Some(b.value.as_str())
        })
        .map(|b| b.factor)
        .product()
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

/// Runs the seed search and every stage after it in one call.
pub fn rank(mut deps: RankDeps<'_>, request: &RankRequest) -> Result<Ranking, RankError> {
    let seeded = seed_stage(&mut deps, request)?;
    Ok(rank_seeded(&deps, request, seeded))
}

/// The stages after the seed search: merge, traverse, filter, boost, diversify.
#[must_use]
pub fn rank_seeded(deps: &RankDeps<'_>, request: &RankRequest, seeded: SeedOutcome) -> Ranking {
    let as_of_ms = seeded.as_of_ms;
    let namespaces = request
        .namespaces
        .clone()
        .unwrap_or_else(|| vec![request.namespace.clone()]);
    let raw_seeds = merge_hits(&seeded.lexical, &seeded.vector);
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
        request.graph.as_ref(),
        &[raw_seeds.as_slice(), named.as_slice()].concat(),
        as_of_ms,
        Some(&mut walk),
        Some(&mut telemetry),
    );
    seeds.retain(|hit| {
        deps.graph
            .and_then(|graph| graph.nodes.get(&hit.id))
            .is_none_or(|node| node.kind != NodeKind::Entity)
    });
    if let (Some(map), Some(cw)) = (deps.communities, request.community_weight)
        && cw.is_finite()
        && cw > 0.0
    {
        seeds = boost_by_community(&seeds, &raw_seeds, map, cw);
    }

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

    let mut ranked: Vec<Ranked> = seeds
        .iter()
        .filter_map(|hit| {
            let file = by_id.get(&hit.id)?;
            Some(Ranked {
                score: boost(file, hit.score, as_of_ms, &request.weights)
                    * matched(file, &request.weights.boosts),
                file: file.clone(),
            })
        })
        .collect();
    // `sort((a, b) => b.score - a.score)` in Node is a stable sort, so equal
    // scores keep the seed order.
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let picked = diversify(&ranked, request.weights.mmr_lambda, request.depth);

    Ranking {
        expanded_count: seeds.len().saturating_sub(raw_seeds.len()),
        lexical: seeded.lexical,
        vector: seeded.vector,
        merged: raw_seeds,
        walk,
        telemetry,
        dropped,
        ranked,
        picked,
        degraded: seeded.degraded,
        degraded_reason: seeded.degraded_reason,
        as_of_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::json::num;
    use crate::core::search::local::LocalSearchBackend;
    use crate::core::source::MapSource;
    use crate::core::types::MemoryFrontmatter;

    const MAR: &str = "2026-03-01T00:00:00.000Z";
    const JUL_MS: f64 = 1_783_814_400_000.0; // 2026-07-09
    const APR_MS: f64 = 1_775_001_600_000.0; // 2026-04-01

    fn mem(id: &str, content: &str, namespace: &str, over: &[(&str, Value)]) -> MemoryFile {
        let mut frontmatter = MemoryFrontmatter::new(id, "fact", MAR, MAR, "test", namespace);
        for (key, value) in over {
            frontmatter.set(*key, value.clone());
        }
        MemoryFile {
            locator: format!("{namespace}/memories/2026-03-01/{id}.md"),
            frontmatter,
            content: content.to_owned(),
        }
    }

    fn weights() -> Weights {
        Weights {
            importance: 0.5,
            unscored: 0.4,
            recency: 0.3,
            recency_days: 30.0,
            undated: 0.5,
            mmr_lambda: 0.7,
            boosts: Vec::new(),
        }
    }

    fn request(weights: Weights) -> RankRequest {
        RankRequest {
            prompt: "staging port".to_owned(),
            namespace: "team".to_owned(),
            namespaces: None,
            as_of_ms: None,
            width: 30,
            depth: 10,
            include_derived: false,
            graph: None,
            weights,
            community_weight: None,
        }
    }

    fn ranked(files: &[MemoryFile], request: &RankRequest) -> Ranking {
        let mut source = MapSource::new();
        for file in files {
            source.push(file.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            communities: None,
        };
        rank(deps, request).unwrap_or_else(|err| panic!("{err}"))
    }

    fn ids(list: &[Ranked]) -> Vec<&str> {
        list.iter()
            .map(|entry| entry.file.frontmatter.id().unwrap_or_default())
            .collect()
    }

    fn hit(id: &str, score: f64) -> SearchHit {
        SearchHit {
            id: id.to_owned(),
            score,
        }
    }

    #[test]
    fn a_ranking_filters_before_it_cuts_to_depth_and_names_what_it_dropped() {
        let files: Vec<MemoryFile> = (0..6)
            .map(|index| {
                let over = if index < 4 {
                    vec![("status", "superseded".into()), ("invalid_at", MAR.into())]
                } else {
                    Vec::new()
                };
                mem(
                    &format!("s{index}"),
                    &format!("staging port note number {index}"),
                    "team",
                    &over,
                )
            })
            .collect();
        let got = ranked(
            &files,
            &RankRequest {
                depth: 2,
                ..request(weights())
            },
        );
        assert_eq!(got.merged.len(), 6);
        assert_eq!(got.dropped.len(), 4);
        assert!(
            got.dropped
                .iter()
                .all(|dropped| dropped.reason == "not current as of instant")
        );
        let mut picked = ids(&got.picked);
        picked.sort_unstable();
        assert_eq!(picked, ["s4", "s5"]);
        assert_eq!(got.ranked.len(), 2);
        assert_eq!(got.expanded_count, 0);
        assert_eq!(got.as_of_ms, JUL_MS);
    }

    #[test]
    fn a_field_boost_wins_a_tie_and_filters_nothing() {
        let files = [
            mem(
                "elsewhere",
                "The staging port is 8080.",
                "team",
                &[("site", "harbor".into())],
            ),
            mem(
                "here",
                "The staging port is 8080.",
                "team",
                &[("site", "atlas".into())],
            ),
        ];
        let boosted = |value: &str| {
            ranked(
                &files,
                &request(Weights {
                    boosts: vec![FieldBoost {
                        field: "site".to_owned(),
                        value: value.to_owned(),
                        factor: 1.3,
                    }],
                    ..weights()
                }),
            )
        };
        assert_eq!(
            ids(&ranked(&files, &request(weights())).ranked)[0],
            "elsewhere"
        );
        let here = boosted("atlas");
        assert_eq!(ids(&here.ranked), ["here", "elsewhere"]);
        assert_eq!(here.ranked[0].score, here.ranked[1].score * 1.3);
        assert_eq!(ids(&boosted("harbor").ranked)[0], "elsewhere");
        assert_eq!(boosted("other").ranked.len(), 2);
    }

    #[test]
    fn a_short_or_unnamed_entity_never_seeds() {
        let files = [mem(
            "x",
            "unrelated words",
            "team",
            &[("entityRef", "ui".into())],
        )];
        let view =
            crate::core::graph::store::build_view(&files, None, &crate::core::vocab::FIXTURE);
        assert!(entity_seeds(&view, "fix the ui", None).is_empty());
        assert!(entity_seeds(&view, "nothing named here", None).is_empty());
    }

    #[test]
    fn recall_without_a_graph_returns_the_seeds_unchanged() {
        let seeds = vec![hit("a", 1.0), hit("b", 0.5)];
        assert_eq!(
            expand_via_graph(None, None, &seeds, JUL_MS, None, None),
            seeds
        );
    }

    #[test]
    fn merging_scales_bm25_into_the_cosine_range() {
        let merged = merge_hits(&[hit("a", 40.0)], &[hit("b", 0.9)]);
        assert_eq!(merged, [hit("a", 1.0), hit("b", 0.9)]);
    }

    #[test]
    fn merging_rewards_agreement_and_scales_the_top_hit_to_one() {
        let merged = merge_hits(
            &[hit("a", 40.0), hit("b", 30.0)],
            &[hit("b", 0.9), hit("c", 0.8)],
        );
        let order: Vec<&str> = merged.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(order, ["b", "a", "c"]);
        let top = 0.75 + 0.9;
        assert!((merged[0].score - 1.0).abs() < 1e-12);
        assert!((merged[1].score - 1.0 / top).abs() < 1e-12);
        assert!((merged[2].score - 0.8 / top).abs() < 1e-12);
    }

    #[test]
    fn merging_counts_an_id_once_per_side_at_its_best_score() {
        let merged = merge_hits(&[hit("a", 10.0), hit("a", 2.0), hit("b", 1.0)], &[]);
        assert_eq!(merged, [hit("a", 1.0), hit("b", 0.1)]);
    }

    #[test]
    fn merge_order_is_deterministic_including_ties() {
        let a = merge_hits(&[hit("zulu", 1.0), hit("alpha", 1.0)], &[]);
        assert_eq!(
            a.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(),
            ["alpha", "zulu"]
        );
        let b = merge_hits(&[hit("alpha", 1.0), hit("zulu", 1.0)], &[]);
        assert_eq!(a, b);
    }

    #[test]
    fn boost_lifts_important_and_recent_memories() {
        let w = weights();
        let plain_file = mem("x", "x", "team", &[]);
        let plain = boost(&plain_file, 1.0, APR_MS, &w);
        let scored = mem(
            "x",
            "x",
            "team",
            &[(
                "importance",
                serde_json::from_str::<Value>(
                    "{\"score\":1,\"level\":\"critical\",\"reasons\":[]}",
                )
                .unwrap_or(Value::Null),
            )],
        );
        let important = boost(&scored, 1.0, APR_MS, &w);
        assert!(important > plain);
        assert_eq!(
            boost(
                &mem("x", "x", "team", &[("accessCount", num(20.0))]),
                1.0,
                APR_MS,
                &w
            ),
            plain
        );
        // The recency term falls with age: March is closer to April than to
        // July.
        assert!(boost(&plain_file, 1.0, APR_MS, &w) > boost(&plain_file, 1.0, JUL_MS, &w));
    }

    #[test]
    fn the_boost_terms_follow_the_request_weights() {
        let flat = Weights {
            importance: 0.0,
            recency: 0.0,
            ..weights()
        };
        let scored = mem(
            "x",
            "x",
            "team",
            &[(
                "importance",
                serde_json::from_str::<Value>("{\"score\":1}").unwrap_or(Value::Null),
            )],
        );
        assert_eq!(boost(&scored, 0.8, APR_MS, &flat), 0.8);
        let plain = mem("x", "x", "team", &[]);
        let lifted = Weights {
            unscored: 1.0,
            ..weights()
        };
        assert_eq!(
            boost(&plain, 1.0, APR_MS, &lifted),
            boost(&scored, 1.0, APR_MS, &weights())
        );
    }

    #[test]
    fn diversification_prefers_a_different_memory_over_a_near_duplicate() {
        let ranked = vec![
            Ranked {
                file: mem(
                    "a",
                    "the staging cluster runs on port three thousand",
                    "team",
                    &[],
                ),
                score: 1.0,
            },
            Ranked {
                file: mem(
                    "b",
                    "the staging cluster runs on port three thousand also",
                    "team",
                    &[],
                ),
                score: 0.99,
            },
            Ranked {
                file: mem(
                    "c",
                    "the billing service uses a completely different stack",
                    "team",
                    &[],
                ),
                score: 0.8,
            },
        ];
        let picked = diversify(&ranked, 0.5, 2);
        assert_eq!(
            ids(&picked),
            ["a", "c"],
            "the near-duplicate is skipped for the diverse one"
        );
    }

    #[test]
    fn a_zero_limit_diversifies_to_nothing() {
        assert!(diversify(&[], 0.7, 0).is_empty());
    }

    #[test]
    fn community_weight_lifts_candidates_sharing_a_community_with_top_seed() {
        let mut source = MapSource::new();
        source.push(mem("top", "staging port primary", "team", &[]));
        source.push(mem("peer", "staging note secondary", "team", &[]));
        source.push(mem("other", "staging note isolated", "team", &[]));
        let mut search = LocalSearchBackend::new(&source);
        let communities = CommunityMap::from_members([
            ("top".into(), 0),
            ("peer".into(), 0),
            ("other".into(), 1),
        ]);
        let seeded = SeedOutcome {
            lexical: vec![hit("top", 10.0), hit("other", 5.0), hit("peer", 4.0)],
            vector: Vec::new(),
            degraded: false,
            degraded_reason: None,
            as_of_ms: JUL_MS,
        };
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            communities: Some(&communities),
        };
        let without = rank_seeded(&deps, &request(weights()), seeded.clone());
        assert_eq!(ids(&without.ranked), ["top", "other", "peer"]);

        let with_boost = rank_seeded(
            &deps,
            &RankRequest {
                community_weight: Some(0.5),
                ..request(weights())
            },
            seeded,
        );
        assert_eq!(ids(&with_boost.ranked), ["top", "peer", "other"]);
    }
}
