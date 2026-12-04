use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::core::entity_alias::AliasTable;
use crate::core::entity_index::EntityIndex;
use crate::core::graph::traverse::{GraphView, TraversalHit, TraversalOptions};
use crate::core::graph::types::{ENTITY_PREFIX, NodeInterval, RELATION, entity_node_id};
use crate::core::graph::validity::is_edge_valid_as_of;
use crate::core::rank::{
    DroppedCandidate, FieldBoost, RankDeps, RankError, RankRequest, Ranked, Ranking, Weights, rank,
    rejection,
};
use crate::core::search::port::{SearchBackend, SearchHit};
use crate::core::source::MemorySource;
use crate::core::temporal::{effective_invalid_at, is_derived, iso_instant, parse_instant};
use crate::core::types::{MemoryFile, SourceNode};
use crate::core::vocab::{EdgeRole, Vocabulary};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::entity_recall::{build_entity_section, build_entity_section_indexed};
use crate::memory::recall_budget::{
    AssembleResult, Budget, SectionBucket, SectionChunk, assemble_sections,
};
use crate::memory::recall_sections::SectionId;

#[must_use]
pub fn skipped(prompt: &str) -> bool {
    let p = prompt.trim();
    p.is_empty() || p.starts_with("<task-notification")
}

#[must_use]
pub fn abstain_below(trace: &RecallTrace, floor: f64) -> Option<Option<f64>> {
    match trace.lexical.iter().map(|hit| hit.score).reduce(f64::max) {
        None => Some(None),
        Some(best) => (best < floor).then_some(Some(best)),
    }
}

#[must_use]
pub fn budget_width(budget_tokens: i64) -> i64 {
    (budget_tokens / 16).clamp(30, 300)
}

#[must_use]
pub fn seed_width(limit: Option<i64>, budget_tokens: i64) -> i64 {
    match limit {
        Some(n) => (n * 3).max(n),
        None => budget_width(budget_tokens),
    }
}

#[must_use]
pub fn mmr_depth(limit: Option<i64>, budget_tokens: i64) -> i64 {
    limit.unwrap_or_else(|| budget_width(budget_tokens))
}

#[must_use]
pub fn cap_of(limit: i64) -> Option<i64> {
    (limit > 0).then_some(limit)
}

const SAME_WORKSPACE: f64 = 1.3;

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

pub type GraphRecallOptions = TraversalOptions;

#[derive(Clone, Debug, PartialEq)]
pub struct RecallRequest {
    pub prompt: String,
    pub namespace: String,
    pub as_of_ms: Option<f64>,
    pub limit: Option<i64>,
    pub budget_chars: i64,
    pub budget_tokens: i64,
    pub trace: bool,
    pub count_access: Option<bool>,
    pub include_derived: bool,
    pub workspace: Option<String>,
}

impl RecallRequest {
    #[must_use]
    pub fn new(prompt: impl Into<String>, namespace: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            namespace: namespace.into(),
            as_of_ms: None,
            limit: None,
            budget_chars: 4000,
            budget_tokens: 1000,
            trace: false,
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

#[derive(Clone, Debug, PartialEq)]
pub struct RecallTrace {
    pub lexical: Vec<SearchHit>,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecalledRelation {
    pub edge: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecallResult {
    pub context: String,
    pub truncated: bool,
    pub included_memories: Vec<crate::memory::recall_budget::IncludedMemory>,
    pub omitted: Vec<SectionId>,
    pub seed_count: usize,
    pub expanded_count: usize,
    pub trace: Option<RecallTrace>,
    pub relations: BTreeMap<String, Vec<RecalledRelation>>,
}

pub struct RecallDeps<'a> {
    pub source: &'a dyn MemorySource,
    pub search: &'a mut dyn SearchBackend,
    pub mmr_lambda: f64,
    pub now_ms: f64,
    pub graph: Option<&'a GraphView>,
    pub graph_options: Option<GraphRecallOptions>,
    pub aliases: Option<&'a AliasTable>,
    pub entities: Option<&'a EntityIndex>,
    pub vocab: &'a Vocabulary,
}

pub struct PackDeps<'a> {
    pub source: &'a dyn MemorySource,
    pub graph: Option<&'a GraphView>,
    pub graph_options: Option<GraphRecallOptions>,
    pub aliases: Option<&'a AliasTable>,
    pub entities: Option<&'a EntityIndex>,
    pub vocab: &'a Vocabulary,
}

fn with_neighbours(
    picked: &[Ranked],
    graph: Option<&GraphView>,
    source: &dyn MemorySource,
    admit: &dyn Fn(&MemoryFile) -> bool,
    limit: Option<usize>,
) -> Vec<Ranked> {
    let winners = match limit {
        Some(n) => &picked[..picked.len().min(n)],
        None => picked,
    };
    let Some(graph) = graph else {
        return winners.to_vec();
    };
    let Some(thread_kind) = graph.thread_kind.as_deref() else {
        return winners.to_vec();
    };
    let mut spare = limit.map(|n| n.saturating_sub(winners.len()));
    let by_id: HashMap<&str, &Ranked> = winners
        .iter()
        .filter_map(|r| r.file.frontmatter.id().map(|id| (id, r)))
        .collect();
    let mut emitted: HashSet<String> = HashSet::with_capacity(winners.len());
    let mut out: Vec<Ranked> = Vec::with_capacity(winners.len());
    for winner in winners {
        let id = winner.file.frontmatter.id().unwrap_or_default();
        if !emitted.insert(id.to_owned()) {
            continue;
        }
        let mut group = vec![winner.clone()];
        let mut candidates: Vec<MemoryFile> = Vec::new();
        let mut seen_candidates: HashSet<String> = HashSet::new();
        for edge in graph.adjacency.get(id).map_or(&[][..], Vec::as_slice) {
            if edge.kind != thread_kind || edge.label.is_some() || edge.confidence < ADJACENT_TURN {
                continue;
            }
            let other = if edge.from == id {
                &edge.to
            } else {
                &edge.from
            };
            if seen_candidates.insert(other.clone())
                && let Some(file) = by_id
                    .get(other.as_str())
                    .map(|r| r.file.clone())
                    .or_else(|| source.get_memory_by_id(other))
            {
                candidates.push(file);
            }
        }
        for sibling in source.adjacent_thread_memories(&winner.file) {
            let sib_id = sibling.frontmatter.id().unwrap_or_default();
            if !sib_id.is_empty() && seen_candidates.insert(sib_id.to_owned()) {
                candidates.push(sibling);
            }
        }
        for file in candidates {
            let other = file.frontmatter.id().unwrap_or_default();
            if other.is_empty() || emitted.contains(other) {
                continue;
            }
            if let Some(existing) = by_id.get(other) {
                emitted.insert(other.to_owned());
                group.push((*existing).clone());
                continue;
            }
            if spare == Some(0) {
                continue;
            }
            if !admit(&file) {
                continue;
            }
            emitted.insert(other.to_owned());
            if let Some(s) = &mut spare {
                *s -= 1;
            }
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

const ADJACENT_TURN: f64 = 0.5;
const MAX_RELATIONS_PER_MEMORY: usize = 2;
const MIN_ONTOLOGY_BUDGET_CHARS: i64 = 1000;
const MIN_ONTOLOGY_BUDGET_TOKENS: i64 = 250;

fn entity_ref_of(file: &MemoryFile) -> Option<&str> {
    file.frontmatter
        .get("entityRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[must_use]
pub fn ontology_summary(vocab: &Vocabulary) -> Option<String> {
    let mut lines = Vec::new();
    let categories: Vec<&str> = vocab.categories().iter().map(|c| c.name.as_str()).collect();
    if !categories.is_empty() {
        lines.push(format!("Categories: {}", categories.join(", ")));
    }
    let entities: Vec<String> = vocab
        .entities()
        .iter()
        .map(|e| {
            if e.actor {
                format!("{} (actor)", e.prefix)
            } else {
                e.prefix.clone()
            }
        })
        .collect();
    if !entities.is_empty() {
        lines.push(format!("Entities: {}", entities.join(", ")));
    }
    let mut edges: Vec<&str> = Vec::new();
    for e in vocab.edges() {
        if matches!(e.role, EdgeRole::Mention | EdgeRole::Thread)
            || e.name == "source"
            || e.name == RELATION
        {
            continue;
        }
        if !edges.contains(&e.name.as_str()) {
            edges.push(e.name.as_str());
        }
    }
    if !edges.is_empty() {
        lines.push(format!("Edges: {}", edges.join(", ")));
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

fn memory_tag(file: &MemoryFile) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(cat) = file
        .frontmatter
        .category_name()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(cat.to_owned());
    }
    if let Some(id) = file
        .frontmatter
        .id()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(format!("id:{id}"));
    }
    if let Some(entity_ref) = entity_ref_of(file) {
        parts.push(format!("about {entity_ref}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("[{}] ", parts.join(" | "))
    }
}

fn is_noisy_edge(vocab: &Vocabulary, kind: &str, label: Option<&str>) -> bool {
    let effective = label.unwrap_or(kind);
    if matches!(effective, "co_occurs" | "source" | "about") {
        return true;
    }
    if label.is_none() {
        if vocab
            .edge_for(EdgeRole::Mention)
            .is_some_and(|def| def.name == kind)
        {
            return true;
        }
        if vocab
            .edge_for(EdgeRole::Thread)
            .is_some_and(|def| def.name == kind)
        {
            return true;
        }
    }
    false
}

fn interval_of(view: &GraphView, id: &str) -> NodeInterval {
    let Some(node) = view.nodes.get(id) else {
        return NodeInterval::default();
    };
    NodeInterval {
        valid_at: node.valid_at.clone(),
        invalid_at: node.invalid_at.clone(),
    }
}

fn edge_priority(edge_name: &str, origin_match: bool, walked: bool) -> u8 {
    if matches!(
        edge_name,
        "contradicts" | "corrects" | "supersedes" | "supports" | "elaborates"
    ) {
        return 0;
    }
    if origin_match {
        return 1;
    }
    if walked
        || matches!(
            edge_name,
            "depends_on" | "part_of" | "affects" | "blocks" | "owned_by"
        )
    {
        return 2;
    }
    3
}

fn make_relation(edge_name: &str, target: &str) -> RecalledRelation {
    let target_label = target
        .strip_prefix(ENTITY_PREFIX)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    RecalledRelation {
        edge: edge_name.to_owned(),
        target: target.to_owned(),
        target_label,
    }
}

fn relations_for_memory(
    file: &MemoryFile,
    graph: Option<&GraphView>,
    walked_pairs: &HashSet<(&str, &str)>,
    resolve: Option<&dyn Fn(&str) -> String>,
    vocab: &Vocabulary,
    as_of_ms: f64,
) -> Vec<RecalledRelation> {
    let Some(view) = graph else {
        return Vec::new();
    };
    let Some(id) = file.frontmatter.id().filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let mut candidates: Vec<(u8, bool, f64, RecalledRelation)> = Vec::new();

    for edge in view.adjacency.get(id).map_or(&[][..], Vec::as_slice) {
        if is_noisy_edge(vocab, &edge.kind, edge.label.as_deref()) {
            continue;
        }
        if edge.from != id && !edge.bidirectional {
            continue;
        }
        if !is_edge_valid_as_of(
            edge,
            &interval_of(view, &edge.from),
            &interval_of(view, &edge.to),
            as_of_ms,
        ) {
            continue;
        }
        let other = if edge.from == id {
            edge.to.as_str()
        } else {
            edge.from.as_str()
        };
        if other == id {
            continue;
        }
        let edge_name = edge.label.as_deref().unwrap_or(edge.kind.as_str());
        let walked = walked_pairs.contains(&(id, other));
        let score = edge.weight_of() * edge.confidence;
        candidates.push((
            edge_priority(edge_name, false, walked),
            !walked,
            score,
            make_relation(edge_name, other),
        ));
    }

    if let Some(entity_ref) = entity_ref_of(file) {
        let entity_id = entity_node_id(entity_ref, resolve);
        for edge in view
            .adjacency
            .get(&entity_id)
            .map_or(&[][..], Vec::as_slice)
        {
            let Some(label) = edge.label.as_deref() else {
                continue;
            };
            if is_noisy_edge(vocab, &edge.kind, Some(label)) {
                continue;
            }
            if edge.from != entity_id {
                continue;
            }
            if !is_edge_valid_as_of(
                edge,
                &interval_of(view, &edge.from),
                &interval_of(view, &edge.to),
                as_of_ms,
            ) {
                continue;
            }
            let other = edge.to.as_str();
            if other == entity_id {
                continue;
            }
            let origin_match = edge.origin.as_deref() == Some(id);
            let walked = walked_pairs.contains(&(entity_id.as_str(), other));
            let score = edge.weight_of() * edge.confidence;
            candidates.push((
                edge_priority(label, origin_match, walked),
                !walked,
                score,
                make_relation(label, other),
            ));
        }
    }

    candidates.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| b.2.total_cmp(&a.2))
            .then_with(|| a.3.edge.cmp(&b.3.edge))
            .then_with(|| a.3.target.cmp(&b.3.target))
    });

    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (_, _, _, rel) in candidates {
        if seen.insert((rel.edge.clone(), rel.target.clone())) {
            out.push(rel);
            if out.len() >= MAX_RELATIONS_PER_MEMORY {
                break;
            }
        }
    }
    out
}

fn day(at: Option<&str>) -> Option<String> {
    parse_instant(at?.trim())
        .and_then(iso_instant)
        .map(|iso| iso.chars().take(10).collect())
}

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

pub fn recall(
    deps: RecallDeps<'_>,
    request: &RecallRequest,
    sources: Option<&[SourceNode]>,
) -> Result<RecallResult, RankError> {
    let ranking = rank(
        RankDeps {
            source: deps.source,
            search: deps.search,
            now_ms: deps.now_ms,
            graph: deps.graph,
            aliases: deps.aliases,
        },
        &RankRequest {
            prompt: request.prompt.clone(),
            namespace: request.namespace.clone(),
            as_of_ms: request.as_of_ms,
            width: seed_width(request.limit, request.budget_tokens),
            depth: mmr_depth(request.limit, request.budget_tokens),
            include_derived: request.include_derived,
            graph: deps.graph_options,
            weights: weights(deps.mmr_lambda, request.workspace.as_deref()),
        },
    )?;
    let deps = PackDeps {
        source: deps.source,
        graph: deps.graph,
        graph_options: deps.graph_options,
        aliases: deps.aliases,
        entities: deps.entities,
        vocab: deps.vocab,
    };
    Ok(pack(&deps, request, ranking, sources))
}

#[must_use]
pub fn pack(
    deps: &PackDeps<'_>,
    request: &RecallRequest,
    ranking: Ranking,
    sources: Option<&[SourceNode]>,
) -> RecallResult {
    let Ranking {
        lexical,
        merged,
        walk,
        dropped,
        ranked: scored,
        picked: diversified,
        expanded_count,
        as_of_ms,
    } = ranking;
    let selected = substitute_derived(&diversified);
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
    if !selected.is_empty()
        && request.budget_chars >= MIN_ONTOLOGY_BUDGET_CHARS
        && request.budget_tokens >= MIN_ONTOLOGY_BUDGET_TOKENS
        && let Some(summary) = ontology_summary(deps.vocab)
    {
        buckets.push(SectionBucket::new(
            SectionId::Ontology,
            vec![SectionChunk::text(summary)],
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
        let part = deps.source.memories(&request.namespace);
        let corpus: Vec<&MemoryFile> = part.iter().collect();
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

    let mut walked_pairs: HashSet<(&str, &str)> = HashSet::new();
    for hit in &walk {
        if let Some(from) = hit.from.as_deref() {
            walked_pairs.insert((from, hit.id.as_str()));
            walked_pairs.insert((hit.id.as_str(), from));
        }
    }

    let chunks_for =
        |picked: &[Ranked]| -> (Vec<SectionChunk>, BTreeMap<String, Vec<RecalledRelation>>) {
            let mut relations: BTreeMap<String, Vec<RecalledRelation>> = BTreeMap::new();
            let chunks = picked
                .iter()
                .map(|entry| {
                    let (listed, said) = days_of(&entry.file);
                    let meta = memory_tag(&entry.file);
                    let said =
                        said.map_or_else(String::new, |s| format!("(said {}) ", day_label(&s)));
                    let ended = if request.as_of_ms.is_some() {
                        day(effective_invalid_at(&entry.file.frontmatter))
                            .map_or_else(String::new, |d| format!("(ended {}) ", day_label(&d)))
                    } else {
                        String::new()
                    };
                    let concluded = if is_derived(&entry.file.frontmatter) {
                        "(concluded) "
                    } else {
                        ""
                    };
                    let rels = relations_for_memory(
                        &entry.file,
                        deps.graph,
                        &walked_pairs,
                        resolve,
                        deps.vocab,
                        as_of_ms,
                    );
                    let mut text =
                        format!("- {meta}{said}{ended}{concluded}{}", entry.file.content);
                    for rel in &rels {
                        let target = rel.target_label.as_deref().unwrap_or(rel.target.as_str());
                        text.push_str(&format!("\n  -> {} {target}", rel.edge));
                    }
                    let id = entry.file.frontmatter.id().unwrap_or_default();
                    if !id.is_empty() && !rels.is_empty() {
                        relations.insert(id.to_owned(), rels);
                    }
                    let chunk = SectionChunk::memory(text, id, entry.file.locator.clone());
                    match listed {
                        Some(key) => {
                            let label = day_label(&key);
                            chunk.on_day(key, label)
                        }
                        None => chunk,
                    }
                })
                .collect();
            (chunks, relations)
        };

    let rebuild = |buckets: &[SectionBucket],
                   picked: &[Ranked]|
     -> (Vec<SectionBucket>, BTreeMap<String, Vec<RecalledRelation>>) {
        let mut next: Vec<SectionBucket> = buckets
            .iter()
            .filter(|bucket| bucket.id != SectionId::Memories)
            .cloned()
            .collect();
        let (chunks, rels) = chunks_for(picked);
        if !chunks.is_empty() {
            next.push(SectionBucket::new(SectionId::Memories, chunks));
        }
        (next, rels)
    };

    let admit = |file: &MemoryFile| {
        rejection(file, &request.namespace, as_of_ms, request.include_derived).is_none()
    };
    let cap = request.limit.and_then(|n| usize::try_from(n).ok());
    let grouped = |picked: &[Ranked]| with_neighbours(picked, deps.graph, deps.source, &admit, cap);
    let budget = Budget {
        chars: usize::try_from(request.budget_chars).unwrap_or(0),
        tokens: usize::try_from(request.budget_tokens).unwrap_or(0),
    };
    if let Some(nodes) = sources {
        let chunks = sources::source_chunks(&selected, nodes, budget.tokens);
        if !chunks.is_empty() {
            buckets.push(SectionBucket::new(SectionId::Transcript, chunks));
        }
    }
    let (memory_chunks, mut relations) = chunks_for(&grouped(&selected));
    if !memory_chunks.is_empty() {
        buckets.push(SectionBucket::new(SectionId::Memories, memory_chunks));
    }

    let mut assembled: AssembleResult = assemble_sections(&buckets, budget);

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
        let (rebuilt, rebuilt_rels) = rebuild(&buckets, &grouped(&diversified));
        assembled = assemble_sections(&rebuilt, budget);
        relations = rebuilt_rels;
    }

    let final_ids: BTreeSet<&str> = assembled
        .included_memories
        .iter()
        .map(|memory| memory.id.as_str())
        .collect();
    relations.retain(|id, _| final_ids.contains(id.as_str()));

    let seed_count = merged.len();
    let trace = if request.trace {
        Some(RecallTrace {
            lexical,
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
        seed_count,
        expanded_count,
        trace,
        relations,
    }
}

mod sources;
pub use sources::SOURCE_RADIUS;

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
    let grouped = with_neighbours(&picked, Some(&view), &source, &|_| true, None);
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[1].file.frontmatter.id(), Some("b"));

    let capped = with_neighbours(&picked, Some(&view), &source, &|_| true, Some(1));
    assert_eq!(capped.len(), 1);
    assert_eq!(capped[0].file.frontmatter.id(), Some("a"));

    let open = build_view(&files, None, &Vocabulary::default());
    assert_eq!(
        with_neighbours(&picked, Some(&open), &source, &|_| true, None),
        picked
    );
}
