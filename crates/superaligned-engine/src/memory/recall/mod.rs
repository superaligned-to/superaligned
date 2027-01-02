use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::core::entity_alias::AliasTable;
use crate::core::entity_index::EntityIndex;
use crate::core::graph::traverse::{GraphView, TraversalHit, TraversalOptions};
use crate::core::graph::types::{ENTITY_PREFIX, NodeInterval, NodeKind, RELATION, entity_node_id};
use crate::core::graph::validity::is_edge_valid_as_of;
use crate::core::rank::{
    DroppedCandidate, FieldBoost, RankDeps, RankError, RankRequest, Ranked, Ranking, ScopeIndex,
    Weights, entity_admitted_in_scope, rank, rejection_with_scope,
};
use crate::core::search::bm25::count_query_words;
use crate::core::search::port::{SearchBackend, SearchHit};
use crate::core::source::MemorySource;
use crate::core::temporal::{effective_invalid_at, is_derived, iso_instant, parse_instant};
use crate::core::types::{MemoryFile, MemoryStatus, SourceNode};
use crate::core::vocab::{DEFAULT_BASE_IMPORTANCE, EdgeRole, Vocabulary};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::entity_recall::{
    build_entity_section_indexed_where, build_entity_section_where,
};
use crate::memory::recall_budget::{
    AssembleResult, Budget, SectionBucket, SectionChunk, assemble_sections,
};
use crate::memory::recall_sections::SectionId;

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
        unscored: DEFAULT_BASE_IMPORTANCE,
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
        type_decay: true,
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
    pub include_derived: bool,
    pub include_archived: bool,
    pub workspace: Option<String>,
    pub strict_workspace: bool,
    pub min_relevance: f64,
    pub principal: Option<String>,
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
            include_derived: false,
            include_archived: false,
            workspace: None,
            strict_workspace: true,
            min_relevance: 0.0,
            principal: None,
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

    #[must_use]
    pub fn with_workspace(mut self, workspace: impl Into<String>) -> Self {
        self.workspace = Some(workspace.into());
        self
    }

    #[must_use]
    pub fn with_strict_workspace(mut self, strict_workspace: bool) -> Self {
        self.strict_workspace = strict_workspace;
        self
    }

    #[must_use]
    pub fn with_include_archived(mut self, include_archived: bool) -> Self {
        self.include_archived = include_archived;
        self
    }

    #[must_use]
    pub fn with_min_relevance(mut self, min_relevance: f64) -> Self {
        self.min_relevance = min_relevance;
        self
    }

    #[must_use]
    pub fn with_principal(mut self, principal: impl Into<String>) -> Self {
        self.principal = Some(principal.into());
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RecallTrace {
    pub query_words: usize,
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
    pub matched_words: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecalledRelation {
    pub edge: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_label: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallTelemetry {
    pub tokens_injected: usize,
    pub filtered_by_threshold: usize,
    pub filtered_by_workspace: usize,
    pub filtered_by_archived: usize,
    pub filtered_by_budget: usize,
    #[serde(default)]
    pub filtered_by_similarity: usize,
    #[serde(default)]
    pub filtered_by_ratio_gate: usize,
    #[serde(default)]
    pub vector_used: bool,
    #[serde(default)]
    pub vector_degraded: bool,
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
    pub telemetry: RecallTelemetry,
    pub playbook_ids: Vec<String>,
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
    pub aliases: Option<&'a AliasTable>,
    pub entities: Option<&'a EntityIndex>,
    pub scope_index: Option<&'a ScopeIndex>,
    pub vocab: &'a Vocabulary,
    pub admit: Option<&'a dyn Fn(&MemoryFile) -> bool>,
}

#[must_use]
pub fn written_in_session(file: &MemoryFile, session: &str) -> bool {
    let fm = &file.frontmatter;
    fm.get("threadId")
        .and_then(Value::as_str)
        .is_some_and(|t| t.trim() == session)
        || fm
            .get("sources")
            .and_then(Value::as_array)
            .is_some_and(|sources| {
                sources.iter().any(|src| {
                    src.get("sessionKey")
                        .and_then(Value::as_str)
                        .is_some_and(|k| k.trim() == session)
                })
            })
}

#[must_use]
pub fn admits_task_scope(file: &MemoryFile, session_key: Option<&str>) -> bool {
    let is_task = file
        .frontmatter
        .scope()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("task"));
    if !is_task {
        return true;
    }
    let Some(session) = session_key.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    written_in_session(file, session)
}

fn normalize_role_token(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .split_once(':')
        .filter(|(k, _)| k.eq_ignore_ascii_case("role"))
        .map_or(trimmed, |(_, v)| v.trim());
    (!stripped.is_empty()).then_some(stripped)
}

#[must_use]
pub fn admits_role(file: &MemoryFile, agent_id: Option<&str>) -> bool {
    let caller = agent_id.and_then(normalize_role_token);
    let Some(tags) = file.frontmatter.get("tags").and_then(Value::as_array) else {
        return true;
    };
    let mut roles = tags
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|t| {
            t.trim()
                .split_once(':')
                .filter(|(k, _)| k.eq_ignore_ascii_case("role"))
                .map(|(_, v)| v.trim())
                .filter(|r| !r.is_empty())
        })
        .peekable();
    roles.peek().is_none() || roles.any(|r| caller.is_some_and(|c| c.eq_ignore_ascii_case(r)))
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

struct RelationContext<'a> {
    source: &'a dyn MemorySource,
    graph: Option<&'a GraphView>,
    walked_pairs: &'a HashSet<(&'a str, &'a str)>,
    admitted_ids: &'a HashSet<&'a str>,
    resolve: Option<&'a dyn Fn(&str) -> String>,
    scope_index: &'a ScopeIndex,
    aliases: Option<&'a AliasTable>,
    admit: &'a dyn Fn(&MemoryFile) -> bool,
    workspace: Option<&'a str>,
    strict_workspace: bool,
    include_archived: bool,
    vocab: &'a Vocabulary,
    as_of_ms: f64,
}

fn relations_for_memory(file: &MemoryFile, ctx: &RelationContext<'_>) -> Vec<RecalledRelation> {
    let Some(view) = ctx.graph else {
        return Vec::new();
    };
    let Some(id) = file.frontmatter.id().filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let memory_admitted = |mem_id: &str| {
        ctx.admitted_ids.contains(mem_id)
            || ctx
                .source
                .get_memory_by_id(mem_id)
                .is_some_and(|file| (ctx.admit)(&file))
    };
    let target_admitted = |other: &str| match view.nodes.get(other).map(|n| n.kind) {
        Some(NodeKind::Memory) => memory_admitted(other),
        Some(NodeKind::Entity) => entity_admitted_in_scope(
            view,
            other,
            ctx.scope_index,
            ctx.aliases,
            ctx.workspace,
            ctx.strict_workspace,
            ctx.include_archived,
            ctx.as_of_ms,
        ),
        None if other.starts_with(ENTITY_PREFIX) => entity_admitted_in_scope(
            view,
            other,
            ctx.scope_index,
            ctx.aliases,
            ctx.workspace,
            ctx.strict_workspace,
            ctx.include_archived,
            ctx.as_of_ms,
        ),
        None => true,
    };
    let mut candidates: Vec<(u8, bool, f64, RecalledRelation)> = Vec::new();

    for edge in view.adjacency.get(id).map_or(&[][..], Vec::as_slice) {
        if is_noisy_edge(ctx.vocab, &edge.kind, edge.label.as_deref()) {
            continue;
        }
        if edge.from != id && !edge.bidirectional {
            continue;
        }
        if !is_edge_valid_as_of(
            edge,
            &interval_of(view, &edge.from),
            &interval_of(view, &edge.to),
            ctx.as_of_ms,
        ) {
            continue;
        }
        if edge
            .origin
            .as_deref()
            .is_some_and(|origin| origin != id && !memory_admitted(origin))
        {
            continue;
        }
        let other = if edge.from == id {
            edge.to.as_str()
        } else {
            edge.from.as_str()
        };
        if other == id || !target_admitted(other) {
            continue;
        }
        let edge_name = edge.label.as_deref().unwrap_or(edge.kind.as_str());
        let walked = ctx.walked_pairs.contains(&(id, other));
        let score = edge.weight_of() * edge.confidence;
        candidates.push((
            edge_priority(edge_name, false, walked),
            !walked,
            score,
            make_relation(edge_name, other),
        ));
    }

    if let Some(entity_ref) = entity_ref_of(file) {
        let entity_id = entity_node_id(entity_ref, ctx.resolve);
        for edge in view
            .adjacency
            .get(&entity_id)
            .map_or(&[][..], Vec::as_slice)
        {
            let Some(label) = edge.label.as_deref() else {
                continue;
            };
            if is_noisy_edge(ctx.vocab, &edge.kind, Some(label)) {
                continue;
            }
            if edge.from != entity_id {
                continue;
            }
            if !is_edge_valid_as_of(
                edge,
                &interval_of(view, &edge.from),
                &interval_of(view, &edge.to),
                ctx.as_of_ms,
            ) {
                continue;
            }
            if edge
                .origin
                .as_deref()
                .is_some_and(|origin| origin != id && !memory_admitted(origin))
            {
                continue;
            }
            let other = edge.to.as_str();
            if other == entity_id || !target_admitted(other) {
                continue;
            }
            let origin_match = edge.origin.as_deref() == Some(id);
            let walked = ctx.walked_pairs.contains(&(entity_id.as_str(), other));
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
    let scope_index =
        ScopeIndex::from_corpus(deps.source, &request.namespace, deps.graph, deps.aliases);
    let ranking = rank(
        RankDeps {
            source: deps.source,
            search: deps.search,
            now_ms: deps.now_ms,
            graph: deps.graph,
            aliases: deps.aliases,
            scope_index: Some(&scope_index),
        },
        &RankRequest {
            prompt: request.prompt.clone(),
            namespace: request.namespace.clone(),
            as_of_ms: request.as_of_ms,
            width: seed_width(request.limit, request.budget_tokens),
            depth: mmr_depth(request.limit, request.budget_tokens),
            include_derived: request.include_derived,
            include_archived: request.include_archived,
            filter_candidates: true,
            suppress_contradictions: false,
            workspace: request.workspace.clone(),
            strict_workspace: request.strict_workspace,
            min_relevance: request.min_relevance,
            principal: request.principal.clone(),
            saved_turns: crate::core::rank::SavedTurns::Keep,
            graph: deps.graph_options,
            weights: weights(deps.mmr_lambda, request.workspace.as_deref()),
        },
    )?;
    let deps = PackDeps {
        source: deps.source,
        graph: deps.graph,
        aliases: deps.aliases,
        entities: deps.entities,
        scope_index: Some(&scope_index),
        vocab: deps.vocab,
        admit: None,
    };
    Ok(pack(&deps, request, ranking, sources))
}

fn build_telemetry(
    dropped: &[DroppedCandidate],
    tokens_injected: usize,
    filtered_by_budget: usize,
    vector_used: bool,
    vector_degraded: bool,
) -> RecallTelemetry {
    let mut filtered_by_threshold = 0usize;
    let mut filtered_by_workspace = 0usize;
    let mut filtered_by_archived = 0usize;
    let mut filtered_by_similarity = 0usize;
    for item in dropped {
        match item.reason.as_str() {
            "below_relevance_threshold" => filtered_by_threshold += 1,
            "workspace_scope" => filtered_by_workspace += 1,
            "archived" | "dormant" => filtered_by_archived += 1,
            "below_similarity_threshold" => filtered_by_similarity += 1,
            _ => {}
        }
    }
    RecallTelemetry {
        tokens_injected,
        filtered_by_threshold,
        filtered_by_workspace,
        filtered_by_archived,
        filtered_by_budget,
        filtered_by_similarity,
        filtered_by_ratio_gate: 0,
        vector_used,
        vector_degraded,
    }
}

fn walked_pairs_of(walk: &[TraversalHit]) -> HashSet<(&str, &str)> {
    let mut pairs: HashSet<(&str, &str)> = HashSet::new();
    for hit in walk {
        if let Some(from) = hit.from.as_deref() {
            pairs.insert((from, hit.id.as_str()));
            pairs.insert((hit.id.as_str(), from));
        }
    }
    pairs
}

fn build_trace(
    request: &RecallRequest,
    lexical: Vec<SearchHit>,
    merged: Vec<SearchHit>,
    walk: Vec<TraversalHit>,
    dropped: Vec<DroppedCandidate>,
    scored: &[Ranked],
    selected: &[Ranked],
) -> Option<RecallTrace> {
    if !request.trace {
        return None;
    }
    let score_of = |entry: &Ranked| {
        let id = entry.file.frontmatter.id().unwrap_or_default().to_owned();
        Scored {
            matched_words: merged
                .iter()
                .find(|hit| hit.id == id)
                .and_then(|hit| hit.matched_words),
            id,
            score: entry.score,
        }
    };
    let ranked = scored.iter().map(score_of).collect();
    let selected = selected.iter().map(score_of).collect();
    Some(RecallTrace {
        query_words: count_query_words(&request.prompt, request.min_relevance <= 0.0),
        lexical,
        merged,
        walk,
        dropped,
        ranked,
        selected,
    })
}

fn select_within_budget(entries: &[Ranked], budget: Budget) -> (Vec<usize>, bool) {
    if budget.chars == 0 || budget.tokens == 0 {
        return (Vec::new(), true);
    }
    let mut chosen = Vec::new();
    let mut used_chars = 0;
    let mut used_tokens = 0;
    let mut truncated = false;
    for (idx, entry) in entries.iter().enumerate() {
        let chars = entry.file.content.chars().count();
        let tokens = crate::memory::ctxpack::estimate_tokens(&entry.file.content);
        if used_chars + chars > budget.chars || used_tokens + tokens > budget.tokens {
            truncated = true;
            continue;
        }
        used_chars += chars;
        used_tokens += tokens;
        chosen.push(idx);
    }
    (chosen, truncated)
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
        vector_used,
        vector_degraded,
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

    let scope_index = match deps.scope_index {
        Some(existing) => Cow::Borrowed(existing),
        None => Cow::Owned(ScopeIndex::from_corpus(
            deps.source,
            &request.namespace,
            deps.graph,
            deps.aliases,
        )),
    };

    let resolver = deps
        .aliases
        .map(|table| move |reference: &str| table.resolve(reference));
    let resolve = resolver.as_ref().map(|f| f as &dyn Fn(&str) -> String);
    let blocked_ids: HashSet<&str> = dropped
        .iter()
        .filter(|d| {
            matches!(
                d.reason.as_str(),
                "contradicted" | "candidate_uncorroborated"
            )
        })
        .map(|d| d.id.as_str())
        .collect();
    let entity_admit = |file: &MemoryFile| {
        if file
            .frontmatter
            .id()
            .is_some_and(|id| blocked_ids.contains(id))
            || file.frontmatter.status() == Some(MemoryStatus::Candidate)
            || deps.admit.is_some_and(|pred| !pred(file))
        {
            return false;
        }
        rejection_with_scope(
            file,
            &request.namespace,
            as_of_ms,
            false,
            request.workspace.as_deref(),
            request.strict_workspace,
            request.include_archived,
            Some(&scope_index),
            deps.aliases,
        )
        .is_none()
    };
    let seed_files: Vec<MemoryFile> = selected.iter().map(|entry| entry.file.clone()).collect();
    let entities = if let Some(index) = deps.entities {
        build_entity_section_indexed_where(
            deps.vocab,
            index,
            deps.source,
            &seed_files,
            as_of_ms,
            resolve,
            &displaced,
            Some(&entity_admit),
        )
    } else {
        let part = deps.source.memories(&request.namespace);
        let corpus: Vec<&MemoryFile> = part.iter().map(Arc::as_ref).collect();
        build_entity_section_where(
            deps.vocab,
            &corpus,
            &seed_files,
            as_of_ms,
            resolve,
            &displaced,
            Some(&entity_admit),
        )
    };
    if !entities.is_empty() {
        buckets.push(SectionBucket::new(
            SectionId::Entities,
            vec![SectionChunk::text(entities)],
        ));
    }

    let walked_pairs = walked_pairs_of(&walk);
    let scored_ids: HashSet<&str> = scored
        .iter()
        .filter_map(|entry| entry.file.frontmatter.id())
        .collect();
    let admit = |file: &MemoryFile| {
        let id = file.frontmatter.id().unwrap_or_default();
        if (!id.is_empty() && blocked_ids.contains(id))
            || (file.frontmatter.status() == Some(MemoryStatus::Candidate)
                && !scored_ids.contains(id))
            || deps.admit.is_some_and(|pred| !pred(file))
        {
            return false;
        }
        rejection_with_scope(
            file,
            &request.namespace,
            as_of_ms,
            request.include_derived,
            request.workspace.as_deref(),
            request.strict_workspace,
            request.include_archived,
            Some(&scope_index),
            deps.aliases,
        )
        .is_none()
    };

    let chunks_for =
        |picked: &[Ranked]| -> (Vec<SectionChunk>, BTreeMap<String, Vec<RecalledRelation>>) {
            let mut admitted_ids = scored_ids.clone();
            for entry in picked {
                if let Some(id) = entry.file.frontmatter.id() {
                    admitted_ids.insert(id);
                }
            }
            let rel_ctx = RelationContext {
                source: deps.source,
                graph: deps.graph,
                walked_pairs: &walked_pairs,
                admitted_ids: &admitted_ids,
                resolve,
                scope_index: &scope_index,
                aliases: deps.aliases,
                admit: &admit,
                workspace: request.workspace.as_deref(),
                strict_workspace: request.strict_workspace,
                include_archived: request.include_archived,
                vocab: deps.vocab,
                as_of_ms,
            };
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
                    let rels = relations_for_memory(&entry.file, &rel_ctx);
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

    let cap = request.limit.and_then(|n| usize::try_from(n).ok());
    let neighbour_admit = |file: &MemoryFile| {
        admit(file)
            && (request.min_relevance <= 0.0
                || file
                    .frontmatter
                    .id()
                    .is_some_and(|id| scored_ids.contains(id)))
    };
    let grouped =
        |picked: &[Ranked]| with_neighbours(picked, deps.graph, deps.source, &neighbour_admit, cap);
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
    let initial_grouped = grouped(&selected);
    let mut candidate_count = initial_grouped.len();
    let (memory_chunks, mut relations) = chunks_for(&initial_grouped);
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
        let fallback_grouped = grouped(&diversified);
        candidate_count = fallback_grouped.len();
        let (rebuilt, rebuilt_rels) = rebuild(&buckets, &fallback_grouped);
        assembled = assemble_sections(&rebuilt, budget);
        relations = rebuilt_rels;
    }

    let final_ids: BTreeSet<&str> = assembled
        .included_memories
        .iter()
        .map(|memory| memory.id.as_str())
        .collect();
    relations.retain(|id, _| final_ids.contains(id.as_str()));

    let tokens_injected = crate::memory::ctxpack::estimate_tokens(&assembled.context);
    let filtered_by_budget = candidate_count.saturating_sub(assembled.included_memories.len());
    let telemetry = build_telemetry(
        &dropped,
        tokens_injected,
        filtered_by_budget,
        vector_used,
        vector_degraded,
    );

    let seed_count = merged.len();
    let trace = build_trace(request, lexical, merged, walk, dropped, &scored, &selected);

    RecallResult {
        context: assembled.context,
        truncated: assembled.truncated,
        included_memories: assembled.included_memories,
        omitted: assembled.omitted,
        seed_count,
        expanded_count,
        trace,
        relations,
        telemetry,
        playbook_ids: Vec::new(),
    }
}

#[must_use]
pub fn pack_without_context(
    deps: &PackDeps<'_>,
    request: &RecallRequest,
    ranking: Ranking,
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
        vector_used,
        vector_degraded,
    } = ranking;
    let selected = substitute_derived(&diversified);
    let scope_index = match deps.scope_index {
        Some(existing) => Cow::Borrowed(existing),
        None => Cow::Owned(ScopeIndex::from_corpus(
            deps.source,
            &request.namespace,
            deps.graph,
            deps.aliases,
        )),
    };
    let blocked_ids: HashSet<&str> = dropped
        .iter()
        .filter(|d| {
            matches!(
                d.reason.as_str(),
                "contradicted" | "candidate_uncorroborated"
            )
        })
        .map(|d| d.id.as_str())
        .collect();
    let scored_ids: HashSet<&str> = scored
        .iter()
        .filter_map(|entry| entry.file.frontmatter.id())
        .collect();
    let admit = |file: &MemoryFile| {
        let id = file.frontmatter.id().unwrap_or_default();
        if (!id.is_empty() && blocked_ids.contains(id))
            || (file.frontmatter.status() == Some(MemoryStatus::Candidate)
                && !scored_ids.contains(id))
            || deps.admit.is_some_and(|pred| !pred(file))
        {
            return false;
        }
        rejection_with_scope(
            file,
            &request.namespace,
            as_of_ms,
            request.include_derived,
            request.workspace.as_deref(),
            request.strict_workspace,
            request.include_archived,
            Some(&scope_index),
            deps.aliases,
        )
        .is_none()
    };
    let cap = request.limit.and_then(|n| usize::try_from(n).ok());
    let neighbour_admit = |file: &MemoryFile| {
        admit(file)
            && (request.min_relevance <= 0.0
                || file
                    .frontmatter
                    .id()
                    .is_some_and(|id| scored_ids.contains(id)))
    };
    let grouped =
        |picked: &[Ranked]| with_neighbours(picked, deps.graph, deps.source, &neighbour_admit, cap);
    let budget = Budget {
        chars: usize::try_from(request.budget_chars).unwrap_or(0),
        tokens: usize::try_from(request.budget_tokens).unwrap_or(0),
    };

    let mut entries = grouped(&selected);
    let (mut chosen_idx, mut truncated) = select_within_budget(&entries, budget);
    let packed_ids: BTreeSet<&str> = chosen_idx
        .iter()
        .filter_map(|&i| entries.get(i)?.file.frontmatter.id())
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
        entries = grouped(&diversified);
        let (rebuilt_idx, rebuilt_truncated) = select_within_budget(&entries, budget);
        chosen_idx = rebuilt_idx;
        truncated = rebuilt_truncated;
    }

    let resolver = deps
        .aliases
        .map(|table| move |reference: &str| table.resolve(reference));
    let resolve = resolver.as_ref().map(|f| f as &dyn Fn(&str) -> String);
    let walked_pairs = walked_pairs_of(&walk);
    let mut admitted_ids: HashSet<&str> = scored
        .iter()
        .filter_map(|entry| entry.file.frontmatter.id())
        .collect();
    for entry in &entries {
        if let Some(id) = entry.file.frontmatter.id() {
            admitted_ids.insert(id);
        }
    }
    let rel_ctx = RelationContext {
        source: deps.source,
        graph: deps.graph,
        walked_pairs: &walked_pairs,
        admitted_ids: &admitted_ids,
        resolve,
        scope_index: &scope_index,
        aliases: deps.aliases,
        admit: &admit,
        workspace: request.workspace.as_deref(),
        strict_workspace: request.strict_workspace,
        include_archived: request.include_archived,
        vocab: deps.vocab,
        as_of_ms,
    };
    let mut included_memories = Vec::with_capacity(chosen_idx.len());
    let mut relations: BTreeMap<String, Vec<RecalledRelation>> = BTreeMap::new();
    let mut tokens_injected = 0usize;
    for idx in chosen_idx {
        let Some(entry) = entries.get(idx) else {
            continue;
        };
        tokens_injected += crate::memory::ctxpack::estimate_tokens(&entry.file.content);
        let id = entry.file.frontmatter.id().unwrap_or_default();
        included_memories.push(crate::memory::recall_budget::IncludedMemory {
            id: id.to_owned(),
            locator: entry.file.locator.clone(),
        });
        if !id.is_empty() {
            let rels = relations_for_memory(&entry.file, &rel_ctx);
            if !rels.is_empty() {
                relations.insert(id.to_owned(), rels);
            }
        }
    }

    let filtered_by_budget = entries.len().saturating_sub(included_memories.len());
    let telemetry = build_telemetry(
        &dropped,
        tokens_injected,
        filtered_by_budget,
        vector_used,
        vector_degraded,
    );

    let seed_count = merged.len();
    let trace = build_trace(request, lexical, merged, walk, dropped, &scored, &selected);

    RecallResult {
        context: String::new(),
        truncated,
        included_memories,
        omitted: Vec::new(),
        seed_count,
        expanded_count,
        trace,
        relations,
        telemetry,
        playbook_ids: Vec::new(),
    }
}

pub(crate) mod channels;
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

#[cfg(test)]
#[test]
fn pack_without_context_skips_entity_scan_and_preserves_memories_relations_and_budgets() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::core::graph::store::build_view;
    use crate::core::search::local::LocalSearchBackend;
    use fixtures::{JUL_MS, mem, source_of};

    struct CountingSource {
        inner: crate::core::source::MapSource,
        lookups: AtomicUsize,
    }

    impl MemorySource for CountingSource {
        fn get_memory_by_id(&self, id: &str) -> Option<MemoryFile> {
            self.lookups.fetch_add(1, Ordering::Relaxed);
            self.inner.get_memory_by_id(id)
        }

        fn read_all_memories(&self, namespace: &str) -> Vec<MemoryFile> {
            self.inner.read_all_memories(namespace)
        }

        fn memories(&self, namespace: &str) -> std::borrow::Cow<'_, [Arc<MemoryFile>]> {
            self.inner.memories(namespace)
        }
    }

    let links_m1 = serde_json::json!([{"kind": "supports", "targetId": "m2"}]);
    let mut files = vec![
        mem(
            "m1",
            "checkout service retries synchronous payments",
            "team",
            &[("entityRef", "superaligned".into()), ("links", links_m1)],
        ),
        mem(
            "m2",
            "checkout service uses idempotency keys",
            "team",
            &[("entityRef", "superaligned".into())],
        ),
    ];
    for i in 0..50 {
        files.push(mem(
            &format!("hub-{i:02}"),
            &format!("unrelated hub fact {i}"),
            "team",
            &[("entityRef", "superaligned".into())],
        ));
    }

    let inner = source_of(&files);
    let index = EntityIndex::build(files.iter(), &crate::memory::entity_recall::default_resolve);
    let view = build_view(&files, None, &crate::memory::FIXTURE);
    let source = CountingSource {
        inner,
        lookups: AtomicUsize::new(0),
    };
    let req = RecallRequest::new("checkout service retries", "team")
        .with_limit(5)
        .with_budget(4000, 1000);
    let mut search = LocalSearchBackend::new(&source);
    let ranking = rank(
        RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: Some(&view),
            aliases: None,
            scope_index: None,
        },
        &RankRequest {
            prompt: req.prompt.clone(),
            namespace: req.namespace.clone(),
            as_of_ms: req.as_of_ms,
            width: seed_width(req.limit, req.budget_tokens),
            depth: mmr_depth(req.limit, req.budget_tokens),
            include_derived: req.include_derived,
            include_archived: req.include_archived,
            filter_candidates: true,
            suppress_contradictions: false,
            workspace: req.workspace.clone(),
            strict_workspace: req.strict_workspace,
            min_relevance: req.min_relevance,
            principal: req.principal.clone(),
            saved_turns: crate::core::rank::SavedTurns::Keep,
            graph: None,
            weights: weights(0.7, None),
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));

    source.lookups.store(0, Ordering::Relaxed);
    let no_ctx = pack_without_context(
        &PackDeps {
            source: &source,
            graph: Some(&view),
            aliases: None,
            entities: Some(&index),
            scope_index: None,
            vocab: &crate::memory::FIXTURE,
            admit: None,
        },
        &req,
        ranking.clone(),
    );
    assert_eq!(no_ctx.context, "");
    assert!(no_ctx.omitted.is_empty());
    assert_eq!(
        source.lookups.load(Ordering::Relaxed),
        0,
        "pack_without_context must not read entity cards"
    );
    let ids: Vec<&str> = no_ctx
        .included_memories
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert!(ids.contains(&"m1"), "{ids:?}");
    assert!(
        no_ctx.relations.get("m1").is_some_and(|rels| rels
            .iter()
            .any(|r| r.edge == "supports" && r.target == "m2")),
        "{:?}",
        no_ctx.relations
    );

    let tight_req = req.with_budget(50, 15);
    let tight = pack_without_context(
        &PackDeps {
            source: &source,
            graph: Some(&view),
            aliases: None,
            entities: Some(&index),
            scope_index: None,
            vocab: &crate::memory::FIXTURE,
            admit: None,
        },
        &tight_req,
        ranking,
    );
    assert_eq!(tight.context, "");
    assert!(tight.truncated);
    assert_eq!(tight.included_memories.len(), 1);
}

#[cfg(test)]
#[test]
fn pack_without_context_honors_derived_substitution_and_thread_neighbours() {
    use crate::core::graph::store::build_view;
    use crate::core::search::local::LocalSearchBackend;
    use fixtures::{JUL_MS, mem, source_of};

    let files = vec![
        mem(
            "obs1",
            "shipping goes out on friday",
            "team",
            &[("threadId", "t1".into())],
        ),
        mem(
            "obs2",
            "cargo manifest closes at noon",
            "team",
            &[("threadId", "t1".into())],
        ),
        mem(
            "concluded",
            "shipping happens weekly on friday after manifest lock",
            "team",
            &[("derivedFrom", serde_json::json!(["obs1"]))],
        ),
    ];
    let source = source_of(&files);
    let view = build_view(&files, None, &crate::memory::FIXTURE);
    let mut req = RecallRequest::new("shipping friday", "team")
        .with_limit(5)
        .with_budget(4000, 1000);
    req.include_derived = true;
    let mut search = LocalSearchBackend::new(&source);
    let ranking = rank(
        RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: Some(&view),
            aliases: None,
            scope_index: None,
        },
        &RankRequest {
            prompt: req.prompt.clone(),
            namespace: req.namespace.clone(),
            as_of_ms: req.as_of_ms,
            width: seed_width(req.limit, req.budget_tokens),
            depth: mmr_depth(req.limit, req.budget_tokens),
            include_derived: req.include_derived,
            include_archived: req.include_archived,
            filter_candidates: true,
            suppress_contradictions: false,
            workspace: req.workspace.clone(),
            strict_workspace: req.strict_workspace,
            min_relevance: req.min_relevance,
            principal: req.principal.clone(),
            saved_turns: crate::core::rank::SavedTurns::Keep,
            graph: None,
            weights: weights(0.7, None),
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let deps = PackDeps {
        source: &source,
        graph: Some(&view),
        aliases: None,
        entities: None,
        scope_index: None,
        vocab: &crate::memory::FIXTURE,
        admit: None,
    };
    let substituted = pack_without_context(&deps, &req, ranking.clone());
    let sub_ids: Vec<&str> = substituted
        .included_memories
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert!(sub_ids.contains(&"concluded"), "{sub_ids:?}");
    assert!(!sub_ids.contains(&"obs1"), "{sub_ids:?}");

    let tight_req = req.with_budget(30, 10);
    let fallback = pack_without_context(&deps, &tight_req, ranking);
    let fb_ids: Vec<&str> = fallback
        .included_memories
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert!(fb_ids.contains(&"obs1"), "{fb_ids:?}");
    assert!(!fb_ids.contains(&"concluded"), "{fb_ids:?}");

    let neighbour_req = RecallRequest::new("shipping friday", "team")
        .with_limit(5)
        .with_budget(4000, 1000);
    let mut search2 = LocalSearchBackend::new(&source);
    let ranking2 = rank(
        RankDeps {
            source: &source,
            search: &mut search2,
            now_ms: JUL_MS,
            graph: Some(&view),
            aliases: None,
            scope_index: None,
        },
        &RankRequest {
            prompt: neighbour_req.prompt.clone(),
            namespace: neighbour_req.namespace.clone(),
            as_of_ms: neighbour_req.as_of_ms,
            width: seed_width(neighbour_req.limit, neighbour_req.budget_tokens),
            depth: mmr_depth(neighbour_req.limit, neighbour_req.budget_tokens),
            include_derived: false,
            include_archived: false,
            filter_candidates: true,
            suppress_contradictions: false,
            workspace: None,
            strict_workspace: true,
            min_relevance: 0.0,
            principal: None,
            saved_turns: crate::core::rank::SavedTurns::Keep,
            graph: None,
            weights: weights(0.7, None),
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let with_sib = pack_without_context(&deps, &neighbour_req, ranking2);
    let sib_ids: Vec<&str> = with_sib
        .included_memories
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert!(sib_ids.contains(&"obs1"), "{sib_ids:?}");
    assert!(sib_ids.contains(&"obs2"), "{sib_ids:?}");
}

#[cfg(test)]
#[test]
fn unscored_memory_does_not_outrank_scored_plain_fact_at_equal_relevance_and_recency() {
    use crate::core::rank::boost;
    use fixtures::{APR_MS, mem};

    let w = weights(0.7, None);
    let unscored = mem("m-unscored", "staging port is 4000", "team", &[]);
    let scored_fact = mem(
        "m-scored",
        "staging port is 4000",
        "team",
        &[(
            "importance",
            serde_json::json!({"score": 0.35, "level": "low", "reasons": []}),
        )],
    );
    let unscored_score = boost(&unscored, 1.0, APR_MS, &w);
    let scored_score = boost(&scored_fact, 1.0, APR_MS, &w);
    assert!(
        unscored_score <= scored_score,
        "unscored ({unscored_score}) must not outrank scored fact ({scored_score})"
    );
    assert!((unscored_score - scored_score).abs() < 1e-12);
}
