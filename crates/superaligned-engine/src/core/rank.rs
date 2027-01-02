use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;

use crate::core::entity_alias::{AliasTable, normalize_entity};
use crate::core::graph::traverse::{
    GraphView, TraversalHit, TraversalOptions, TraversalTelemetry, traverse,
};
use crate::core::graph::types::{ENTITY_PREFIX, GraphEdge, GraphNode, NodeInterval, NodeKind};
use crate::core::graph::validity::is_edge_valid_as_of;
use crate::core::search::bm25::{is_acknowledgement_prompt, query_terms, words};
use crate::core::search::port::{Credit, SearchBackend, SearchHit, SearchOutcome, SearchQuery};
use crate::core::search::vector::VectorHit;
use crate::core::source::MemorySource;
use crate::core::supersession::changes_value_of;
use crate::core::temporal::{
    effective_invalid_at, effective_valid_at, is_archived_or_retired, is_consolidated, is_derived,
    is_indexable, is_valid_as_of, parse_instant,
};
use crate::core::types::{MemoryFile, MemoryFrontmatter, MemoryOrigin, MemoryStatus};
use crate::core::vocab::default_decay_days;
use crate::store::port::EntityVectorHit;

mod admission;
mod turns;

use admission::name;
pub use admission::{Admission, AdmissionTable};
pub use turns::{SAVED_TURN, SavedTurns, saved_turn};

const ARTIFACT_PREFIXES: [&str; 2] = ["artifacts/", "work/"];
pub const DEFAULT_MIN_RELEVANCE: f64 = 0.42;
const RELATIVE_TAIL_RATIO: f64 = 0.25;
const RELEVANCE_DROP_RATIO: f64 = 0.35;
const ENTITY_FALLBACK_MAX_DEGREE: usize = 200;
const GROUP: &str = "openclaw:group:";
const NOT_CURRENT: &str = "not current as of instant";
const OUT_OF_SCOPE: &str = "workspace_scope";

fn resolve_entity_ref(entity_ref: &str, aliases: Option<&AliasTable>) -> String {
    let norm = normalize_entity(entity_ref);
    if norm.is_empty() {
        return String::new();
    }
    match aliases {
        Some(table) => table.resolve(&norm),
        None => norm,
    }
}

fn strip_project_prefix(value: &str) -> &str {
    value
        .strip_prefix("project:")
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(value)
}

#[must_use]
pub fn canonical_workspace(raw: &str, aliases: Option<&AliasTable>) -> String {
    let norm = normalize_entity(raw);
    if norm.is_empty() {
        return String::new();
    }
    let stripped = strip_project_prefix(&norm);
    let candidate = if let Some(table) = aliases {
        let direct = table.resolve(&norm);
        if direct != norm {
            direct
        } else {
            let prefixed = format!("project:{stripped}");
            let via_prefixed = table.resolve(&prefixed);
            if via_prefixed != prefixed {
                via_prefixed
            } else {
                table.resolve(stripped)
            }
        }
    } else {
        stripped.to_owned()
    };
    let unprefixed = strip_project_prefix(&candidate).to_owned();
    if let Some(table) = aliases {
        let settled = table.resolve(&unprefixed);
        return strip_project_prefix(&settled).to_owned();
    }
    unprefixed
}

fn entity_status_is_archived(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|raw| {
        let lowered = raw.trim().to_ascii_lowercase();
        matches!(lowered.as_str(), "archived" | "retired")
    })
}

fn attr_flag_is_true(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(raw)) => raw.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

#[must_use]
pub fn touches_archive(file: &MemoryFile) -> bool {
    is_archived_or_retired(&file.frontmatter) || marks_entity_archived(file)
}

fn marks_entity_archived(file: &MemoryFile) -> bool {
    if !is_indexable(&file.frontmatter) {
        return false;
    }
    if entity_status_is_archived(file.frontmatter.get("entityStatus"))
        || attr_flag_is_true(file.frontmatter.get("entityArchived"))
    {
        return true;
    }
    if let Some(Value::Object(attrs)) = file.frontmatter.get("structuredAttributes")
        && (entity_status_is_archived(attrs.get("entityStatus"))
            || attr_flag_is_true(attrs.get("entityArchived")))
    {
        return true;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ArchivalWindow {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
}

impl ArchivalWindow {
    fn from_frontmatter(fm: &MemoryFrontmatter) -> Option<Self> {
        let start_ms = match effective_valid_at(fm) {
            Some(raw) => Some(parse_instant(raw)? as i64),
            None => None,
        };
        let end_ms = effective_invalid_at(fm)
            .and_then(parse_instant)
            .map(|ms| ms as i64);
        Some(Self { start_ms, end_ms })
    }

    fn is_active_as_of(self, as_of_ms: f64) -> bool {
        if !as_of_ms.is_finite() {
            return self.end_ms.is_none();
        }
        let lower_ok = self.start_ms.is_none_or(|s| (s as f64) <= as_of_ms);
        let upper_ok = self.end_ms.is_none_or(|e| (e as f64) > as_of_ms);
        lower_ok && upper_ok
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct EntityState {
    total: usize,
    live: usize,
    windows: Vec<ArchivalWindow>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeIndex {
    known_projects: HashMap<String, usize>,
    entities: HashMap<String, EntityState>,
}

impl ScopeIndex {
    #[must_use]
    pub fn from_corpus(
        source: &dyn MemorySource,
        namespace: &str,
        graph: Option<&GraphView>,
        aliases: Option<&AliasTable>,
    ) -> Self {
        let mut index = Self::default();
        for node in graph.into_iter().flat_map(|view| view.nodes.values()) {
            index.shift_node(node, aliases, 1);
        }
        for file in source.memories(namespace).iter() {
            index.shift_memory(file, aliases, 1);
        }
        index
    }

    pub fn shift_node(&mut self, node: &GraphNode, aliases: Option<&AliasTable>, by: isize) {
        if node.kind == NodeKind::Entity
            && (node.subtype.as_deref() == Some("project")
                || node.id.starts_with("entity:project:"))
        {
            let raw = node.id.strip_prefix(ENTITY_PREFIX).unwrap_or(&node.id);
            self.shift_project(canonical_workspace(raw, aliases), by);
        }
    }

    pub fn shift_memory(&mut self, file: &MemoryFile, aliases: Option<&AliasTable>, by: isize) {
        if !is_indexable(&file.frontmatter) {
            return;
        }
        if let Some(ws) = name(&file.frontmatter, "workspace") {
            self.shift_project(canonical_workspace(ws, aliases), by);
        }
        let Some(eref) = name(&file.frontmatter, "entityRef") else {
            return;
        };
        let resolved = resolve_entity_ref(eref, aliases);
        if eref.to_ascii_lowercase().starts_with("project:") || resolved.starts_with("project:") {
            self.shift_project(canonical_workspace(&resolved, aliases), by);
        }
        if resolved.is_empty() {
            return;
        }
        let mut state = self.entities.remove(&resolved).unwrap_or_default();
        state.total = state.total.saturating_add_signed(by);
        if !is_archived_or_retired(&file.frontmatter) {
            state.live = state.live.saturating_add_signed(by);
        }
        if marks_entity_archived(file)
            && let Some(window) = ArchivalWindow::from_frontmatter(&file.frontmatter)
        {
            let at = state.windows.partition_point(|held| *held < window);
            if by > 0 {
                state.windows.insert(at, window);
            } else if state.windows.get(at) == Some(&window) {
                state.windows.remove(at);
            }
        }
        if state.total > 0 {
            self.entities.insert(resolved, state);
        }
    }

    fn shift_project(&mut self, name: String, by: isize) {
        if name.is_empty() {
            return;
        }
        let held = self.known_projects.get(&name).copied().unwrap_or_default();
        match held.saturating_add_signed(by) {
            0 => self.known_projects.remove(&name),
            left => self.known_projects.insert(name, left),
        };
    }

    fn is_known_project(&self, name: &str) -> bool {
        self.known_projects.contains_key(name)
    }

    fn is_archived_as_of(&self, key: &str, as_of_ms: f64) -> bool {
        self.entities.get(key).is_some_and(|state| {
            state.live == 0 || state.windows.iter().any(|w| w.is_active_as_of(as_of_ms))
        })
    }

    #[must_use]
    pub fn is_entity_archived(
        &self,
        entity_ref: &str,
        aliases: Option<&AliasTable>,
        as_of_ms: f64,
    ) -> bool {
        let canon = resolve_entity_ref(entity_ref, aliases);
        if canon.is_empty() {
            return false;
        }
        if self.is_archived_as_of(&canon, as_of_ms) {
            return true;
        }
        if let Some(bare) = canon
            .strip_prefix("project:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return self.is_archived_as_of(bare, as_of_ms);
        }
        if !canon.contains(':') {
            let prefixed = format!("project:{canon}");
            let resolved_prefixed = resolve_entity_ref(&prefixed, aliases);
            if self.is_archived_as_of(&prefixed, as_of_ms)
                || self.is_archived_as_of(&resolved_prefixed, as_of_ms)
            {
                return true;
            }
        }
        false
    }

    #[must_use]
    pub fn is_memory_entity_archived(
        &self,
        file: &MemoryFile,
        aliases: Option<&AliasTable>,
        as_of_ms: f64,
    ) -> bool {
        file.frontmatter
            .get("entityRef")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some_and(|eref| self.is_entity_archived(eref, aliases, as_of_ms))
    }
}

fn workspace_folder_name(workspace: &str) -> Option<&str> {
    let is_path = workspace.starts_with('/')
        || workspace.starts_with("~/")
        || workspace.get(1..3).is_some_and(|s| s == ":\\" || s == ":/");
    if !is_path {
        return None;
    }
    workspace
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty() && !part.ends_with(':'))
}

fn workspace_matches(candidate: &str, target: &str) -> bool {
    if candidate == target {
        return true;
    }
    if candidate.starts_with("openclaw:") || target.starts_with("openclaw:") {
        return false;
    }
    let (candidate, target) = match (
        workspace_folder_name(candidate),
        workspace_folder_name(target),
    ) {
        (Some(folder), None) => (folder, target),
        (None, Some(folder)) => (candidate, folder),
        _ => (candidate, target),
    };
    if candidate == target {
        return true;
    }
    candidate
        .strip_prefix(target)
        .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
}

fn user_level(file: &MemoryFile) -> bool {
    if file.frontmatter.scope() == Some("task") {
        return false;
    }
    matches!(file.frontmatter.scope(), Some("user" | "org"))
        || matches!(
            file.frontmatter.category_name(),
            Some("principle" | "preference" | "correction")
        )
}

fn project_workspace(
    file: &MemoryFile,
    scope_index: &ScopeIndex,
    aliases: Option<&AliasTable>,
) -> Option<String> {
    let entity_ref = file
        .frontmatter
        .get("entityRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let lowered = normalize_entity(entity_ref);
    let resolved = resolve_entity_ref(&lowered, aliases);
    let canon = canonical_workspace(&resolved, aliases);
    if lowered.starts_with("project:") || resolved.starts_with("project:") {
        return Some(canon);
    }
    (!resolved.contains(':') && scope_index.is_known_project(&canon)).then_some(canon)
}

fn cross_workspace_verdict(
    file: &MemoryFile,
    target: &str,
    scope_index: &ScopeIndex,
    aliases: Option<&AliasTable>,
) -> Option<bool> {
    let mem_ws = file
        .frontmatter
        .get("workspace")
        .and_then(Value::as_str)
        .map(|w| canonical_workspace(w, aliases));
    let grouped =
        target.starts_with(GROUP) || mem_ws.as_deref().is_some_and(|w| w.starts_with(GROUP));
    if grouped {
        return None;
    }
    let user = user_level(file);
    if !user && file.frontmatter.category_name() != Some("decision") {
        return None;
    }
    if let Some(ws) = project_workspace(file, scope_index, aliases) {
        return Some(workspace_matches(&ws, target));
    }
    user.then_some(true)
}

#[must_use]
pub fn workspace_admits(
    file: &MemoryFile,
    target_ws: &str,
    scope_index: &ScopeIndex,
    aliases: Option<&AliasTable>,
) -> bool {
    if target_ws.trim().is_empty() {
        return true;
    }
    let target = canonical_workspace(target_ws, aliases);
    if target.is_empty() {
        return false;
    }
    if let Some(verdict) = cross_workspace_verdict(file, &target, scope_index, aliases) {
        return verdict;
    }
    if let Some(mem_ws) = file
        .frontmatter
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return workspace_matches(&canonical_workspace(mem_ws, aliases), &target);
    }
    if target.starts_with(GROUP) {
        return false;
    }
    project_workspace(file, scope_index, aliases).is_none_or(|ws| workspace_matches(&ws, &target))
}

#[must_use]
pub fn workspace_admits_vector(
    file: &MemoryFile,
    target_ws: &str,
    scope_index: &ScopeIndex,
    aliases: Option<&AliasTable>,
) -> bool {
    if !workspace_admits(file, target_ws, scope_index, aliases) {
        return false;
    }
    if target_ws.trim().is_empty() {
        return true;
    }
    let target = canonical_workspace(target_ws, aliases);
    if target.is_empty() {
        return false;
    }
    if let Some(verdict) = cross_workspace_verdict(file, &target, scope_index, aliases) {
        return verdict;
    }
    if let Some(mem_ws) = file
        .frontmatter
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return workspace_matches(&canonical_workspace(mem_ws, aliases), &target);
    }
    if target.starts_with(GROUP) {
        return false;
    }
    if let Some(entity_ref) = file
        .frontmatter
        .get("entityRef")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let lowered = normalize_entity(entity_ref);
        let resolved = resolve_entity_ref(&lowered, aliases);
        if lowered == "user"
            || resolved == "user"
            || lowered.starts_with("person:")
            || resolved.starts_with("person:")
            || lowered.starts_with("workflow:")
            || resolved.starts_with("workflow:")
        {
            return true;
        }
        let canon = canonical_workspace(&resolved, aliases);
        return !canon.is_empty() && workspace_matches(&canon, &target);
    }
    false
}

#[expect(
    clippy::too_many_arguments,
    reason = "public entity scope predicate takes graph, scope index, alias table, and scoping flags"
)]
#[must_use]
pub fn entity_admitted_in_scope(
    graph: &GraphView,
    entity_id: &str,
    scope_index: &ScopeIndex,
    aliases: Option<&AliasTable>,
    workspace: Option<&str>,
    strict_workspace: bool,
    include_archived: bool,
    as_of_ms: f64,
) -> bool {
    let raw_name = entity_id.strip_prefix(ENTITY_PREFIX).unwrap_or(entity_id);
    let canon = resolve_entity_ref(raw_name, aliases);
    if canon.is_empty() {
        return false;
    }
    if !include_archived && scope_index.is_entity_archived(&canon, aliases, as_of_ms) {
        return false;
    }
    if strict_workspace
        && let Some(target_ws) = workspace
        && !target_ws.trim().is_empty()
    {
        let target = canonical_workspace(target_ws, aliases);
        if target.is_empty() {
            return false;
        }
        let subtype = graph
            .nodes
            .get(entity_id)
            .and_then(|node| node.subtype.as_deref());
        let is_project = raw_name.to_ascii_lowercase().starts_with("project:")
            || canon.starts_with("project:")
            || subtype == Some("project")
            || (!canon.contains(':')
                && scope_index.is_known_project(&canonical_workspace(&canon, aliases)));
        if is_project && !workspace_matches(&canonical_workspace(&canon, aliases), &target) {
            return false;
        }
    }
    true
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldBoost {
    pub field: String,
    pub value: String,
    pub factor: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Weights {
    pub importance: f64,
    pub unscored: f64,
    pub recency: f64,
    pub recency_days: f64,
    pub undated: f64,
    pub mmr_lambda: f64,
    pub boosts: Vec<FieldBoost>,
    pub type_decay: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankRequest {
    pub prompt: String,
    pub namespace: String,
    pub as_of_ms: Option<f64>,
    pub width: i64,
    pub depth: i64,
    pub include_derived: bool,
    pub include_archived: bool,
    pub filter_candidates: bool,
    pub suppress_contradictions: bool,
    pub workspace: Option<String>,
    pub strict_workspace: bool,
    pub min_relevance: f64,
    pub principal: Option<String>,
    pub saved_turns: SavedTurns,
    pub graph: Option<TraversalOptions>,
    pub weights: Weights,
}

impl RankRequest {
    fn target_workspace(&self) -> Option<&str> {
        self.strict_workspace
            .then_some(self.workspace.as_deref())
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DroppedCandidate {
    pub id: String,
    pub reason: String,
}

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

pub struct RankDeps<'a> {
    pub source: &'a dyn MemorySource,
    pub search: &'a mut dyn SearchBackend,
    pub now_ms: f64,
    pub graph: Option<&'a GraphView>,
    pub aliases: Option<&'a AliasTable>,
    pub scope_index: Option<&'a ScopeIndex>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SeedOutcome {
    pub lexical: Vec<SearchHit>,
    pub vector: Vec<VectorHit>,
    pub lexical_cosines: HashMap<String, f64>,
    pub entity_vector: Vec<EntityVectorHit>,
    pub min_cosine: f64,
    pub vector_used: bool,
    pub vector_degraded: bool,
    pub dropped: Vec<DroppedCandidate>,
    pub as_of_ms: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ranking {
    pub lexical: Vec<SearchHit>,
    pub merged: Vec<SearchHit>,
    pub walk: Vec<TraversalHit>,
    pub dropped: Vec<DroppedCandidate>,
    pub ranked: Vec<Ranked>,
    pub picked: Vec<Ranked>,
    pub expanded_count: usize,
    pub as_of_ms: f64,
    pub vector_used: bool,
    pub vector_degraded: bool,
}

#[must_use]
pub fn seed_rejection(
    file: &MemoryFile,
    as_of_ms: f64,
    include_archived: bool,
    filter_candidates: bool,
    target_ws: Option<&str>,
    scope: &ScopeIndex,
    aliases: Option<&AliasTable>,
) -> Option<&'static str> {
    if file.frontmatter.status() == Some(MemoryStatus::Forgotten) {
        return Some("forgotten");
    }
    if file.frontmatter.status() == Some(MemoryStatus::Archived) {
        return Some("archived");
    }
    if filter_candidates && file.frontmatter.status() == Some(MemoryStatus::Candidate) {
        return Some("candidate_uncorroborated");
    }
    if !include_archived && file.frontmatter.status() == Some(MemoryStatus::Dormant) {
        return Some("dormant");
    }
    if !include_archived
        && (is_archived_or_retired(&file.frontmatter)
            || scope.is_memory_entity_archived(file, aliases, as_of_ms))
    {
        return Some("archived");
    }
    if !is_valid_as_of(&file.frontmatter, as_of_ms) {
        return Some(NOT_CURRENT);
    }
    if let Some(ws) = target_ws
        && !workspace_admits(file, ws, scope, aliases)
    {
        return Some(OUT_OF_SCOPE);
    }
    None
}

#[must_use]
pub fn vector_seed_rejection(
    file: &MemoryFile,
    as_of_ms: f64,
    include_archived: bool,
    filter_candidates: bool,
    target_ws: Option<&str>,
    scope: &ScopeIndex,
    aliases: Option<&AliasTable>,
) -> Option<&'static str> {
    if let Some(reason) = seed_rejection(
        file,
        as_of_ms,
        include_archived,
        filter_candidates,
        target_ws,
        scope,
        aliases,
    ) {
        return Some(reason);
    }
    if let Some(ws) = target_ws
        && !workspace_admits_vector(file, ws, scope, aliases)
    {
        return Some(OUT_OF_SCOPE);
    }
    None
}

pub fn seed_stage(
    deps: &mut RankDeps<'_>,
    request: &RankRequest,
) -> Result<SeedOutcome, RankError> {
    let scope = match deps.scope_index {
        Some(existing) => Cow::Borrowed(existing),
        None => Cow::Owned(ScopeIndex::from_corpus(
            deps.source,
            &request.namespace,
            deps.graph,
            deps.aliases,
        )),
    };
    let table = AdmissionTable::build(&deps.source.memories(&request.namespace));
    let admission = Admission::new(&table, request, deps.now_ms, &scope, deps.aliases);
    seed_admitted(deps.search, request, &admission)
}

pub fn seed_admitted(
    search: &mut dyn SearchBackend,
    request: &RankRequest,
    admission: &Admission<'_>,
) -> Result<SeedOutcome, RankError> {
    let as_of_ms = admission.as_of_ms();
    if request.min_relevance > 0.0 && is_acknowledgement_prompt(&request.prompt) {
        return Ok(SeedOutcome {
            lexical: Vec::new(),
            vector: Vec::new(),
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: 0.0,
            vector_used: false,
            vector_degraded: false,
            dropped: Vec::new(),
            as_of_ms,
        });
    }
    let dropped: RefCell<Vec<DroppedCandidate>> = RefCell::new(Vec::new());
    let query = SearchQuery {
        text: request.prompt.clone(),
        namespace: request.namespace.clone(),
        limit: request.width,
        raw_terms: request.min_relevance <= 0.0,
    };
    let credit = |id: &str| {
        let Some(reason) = admission.seed_rejection(id) else {
            return Credit::Itself;
        };
        if !matches!(reason, "forgotten" | admission::UNKNOWN) {
            dropped.borrow_mut().push(DroppedCandidate {
                id: id.to_owned(),
                reason: reason.to_owned(),
            });
        }
        if reason == NOT_CURRENT {
            admission
                .current_successor(id)
                .map_or(Credit::Nothing, Credit::Successor)
        } else {
            Credit::Nothing
        }
    };
    let outcome = search.search_where(&query, Some(&credit));
    match outcome {
        SearchOutcome::Err { error } => Err(RankError::new(error)),
        SearchOutcome::Ok(ok) => Ok(SeedOutcome {
            lexical: ok.lexical,
            vector: Vec::new(),
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: 0.0,
            vector_used: false,
            vector_degraded: false,
            dropped: dropped.into_inner(),
            as_of_ms,
        }),
    }
}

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
        .map(|(id, score)| SearchHit::new(id, score))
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
pub fn scale_hits(lexical: &[SearchHit]) -> Vec<SearchHit> {
    let top = lexical.iter().map(|hit| hit.score).fold(0.0, f64::max);
    let mut best: BTreeMap<&str, (f64, Option<f64>, Option<usize>)> = BTreeMap::new();
    for hit in lexical {
        let score = if top > 0.0 { hit.score / top } else { 0.0 };
        let entry = best
            .entry(hit.id.as_str())
            .or_insert((score, hit.relevance, None));
        if score > entry.0 {
            entry.0 = score;
        }
        if let Some(rel) = hit.relevance {
            entry.1 = Some(entry.1.map_or(rel, |prior| prior.max(rel)));
        }
        entry.2 = entry.2.max(hit.matched_words);
    }
    let mut out: Vec<SearchHit> = best
        .into_iter()
        .map(|(id, (score, relevance, matched_words))| SearchHit {
            id: id.to_owned(),
            score,
            relevance,
            matched_words,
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

#[cfg(test)]
#[must_use]
fn entity_seeds(graph: &GraphView, prompt: &str, aliases: Option<&AliasTable>) -> Vec<SearchHit> {
    entity_seeds_scoped(
        graph,
        prompt,
        aliases,
        &ScopeIndex::default(),
        None,
        true,
        0.0,
        false,
        f64::NAN,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "public entity seed extractor takes graph, prompt, aliases, scope, and ranking cutoffs"
)]
#[must_use]
pub fn entity_seeds_scoped(
    graph: &GraphView,
    prompt: &str,
    aliases: Option<&AliasTable>,
    scope_index: &ScopeIndex,
    workspace: Option<&str>,
    include_archived: bool,
    min_relevance: f64,
    raw_seeds_empty: bool,
    as_of_ms: f64,
) -> Vec<SearchHit> {
    if min_relevance > 0.0 && raw_seeds_empty && is_acknowledgement_prompt(prompt) {
        return Vec::new();
    }
    let lowered = prompt.to_lowercase();
    let query = words(&lowered);
    let q_terms = query_terms(prompt);
    let q_term_set: HashSet<&str> = q_terms.iter().map(String::as_str).collect();
    let strict_workspace = workspace.is_some();

    let mut names: Vec<String> = graph
        .nodes
        .values()
        .filter(|node| node.kind == NodeKind::Entity)
        .filter_map(|node| {
            node.id
                .strip_prefix(ENTITY_PREFIX)
                .map(normalize_entity)
                .filter(|s| !s.is_empty())
        })
        .collect();
    if let Some(table) = aliases {
        names.extend(
            table
                .entries()
                .iter()
                .map(|e| normalize_entity(&e.from))
                .filter(|s| !s.is_empty()),
        );
    }

    let mut matched: BTreeMap<String, (HashSet<String>, HashSet<String>)> = BTreeMap::new();
    for name in &names {
        let Some(hit_tokens) = matched_entity_tokens(&query, name) else {
            continue;
        };
        let canon = aliases.map_or_else(|| normalize_entity(name), |table| table.resolve(name));
        let id = format!("{ENTITY_PREFIX}{canon}");
        let Some(node) = graph.nodes.get(&id) else {
            continue;
        };
        if node.kind != NodeKind::Entity {
            continue;
        }
        if !entity_admitted_in_scope(
            graph,
            &id,
            scope_index,
            aliases,
            workspace,
            strict_workspace,
            include_archived,
            as_of_ms,
        ) {
            continue;
        }
        let slot = matched.entry(id).or_default();
        for tok in hit_tokens {
            if q_term_set.contains(tok.as_str()) {
                slot.0.insert(tok);
            } else {
                slot.1.insert(tok);
            }
        }
    }

    matched
        .into_iter()
        .filter_map(|(id, (matched_q, matched_extra))| {
            let raw_degree = graph.adjacency.get(&id).map_or(0, Vec::len);
            if min_relevance > 0.0 && raw_seeds_empty {
                if raw_degree > ENTITY_FALLBACK_MAX_DEGREE {
                    return None;
                }
                let total_count = q_terms.len() + matched_extra.len();
                let matched_count = matched_q.len() + matched_extra.len();
                let coverage = if total_count == 0 {
                    0.0
                } else {
                    matched_count as f64 / total_count as f64
                };
                if coverage < min_relevance {
                    return None;
                }
            }
            Some(SearchHit::new(id, 1.0))
        })
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "semantic entity seeds need the graph, hits, alias table, scope index and scoping flags"
)]
fn semantic_entity_seeds(
    graph: &GraphView,
    hits: &[EntityVectorHit],
    aliases: Option<&AliasTable>,
    scope_index: &ScopeIndex,
    workspace: Option<&str>,
    include_archived: bool,
    min_cosine: f64,
    cut_tail: bool,
    as_of_ms: f64,
) -> Vec<SearchHit> {
    let passing: Vec<&EntityVectorHit> =
        hits.iter().filter(|hit| hit.cosine >= min_cosine).collect();
    let keep = if cut_tail {
        margin_cut(
            &passing.iter().map(|hit| hit.cosine).collect::<Vec<_>>(),
            min_cosine,
        )
    } else {
        vec![true; passing.len()]
    };
    passing
        .into_iter()
        .zip(keep)
        .filter(|&(_, keep)| keep)
        .filter_map(|(hit, _)| {
            let canon = resolve_entity_ref(&format!("{}:{}", hit.kind, hit.label), aliases);
            if canon.is_empty() {
                return None;
            }
            let id = format!("{ENTITY_PREFIX}{canon}");
            let node = graph.nodes.get(&id)?;
            if node.kind != NodeKind::Entity
                || !entity_admitted_in_scope(
                    graph,
                    &id,
                    scope_index,
                    aliases,
                    workspace,
                    workspace.is_some(),
                    include_archived,
                    as_of_ms,
                )
            {
                return None;
            }
            Some(SearchHit::new(id, hit.cosine.clamp(0.0, 1.0)))
        })
        .collect()
}

fn matched_entity_tokens(query: &[&str], name: &str) -> Option<Vec<String>> {
    let bare = name.rsplit_once(':').map_or(name, |(_, rest)| rest);
    let mut best: Option<Vec<String>> = None;
    for candidate in [name, bare] {
        let toks = words(candidate);
        if toks.is_empty() || !toks.iter().any(|t| t.chars().count() > 2) {
            continue;
        }
        if query.windows(toks.len()).any(|w| w == toks) {
            let owned: Vec<String> = toks.into_iter().map(str::to_owned).collect();
            if best.as_ref().is_none_or(|prev| owned.len() > prev.len()) {
                best = Some(owned);
            }
        }
    }
    best
}

const FIRST_PERSON_TOKENS: [&str; 9] = [
    "i",
    "me",
    "my",
    "mine",
    "myself",
    "we",
    "our",
    "ours",
    "ourselves",
];

const AFFILIATION_ROLE_LABELS: [&str; 12] = [
    "cofounder_of",
    "co_founder_of",
    "founder_of",
    "founded",
    "ceo_of",
    "cto_of",
    "coo_of",
    "cfo_of",
    "works_at",
    "employed_at",
    "member_of",
    "leads",
];

fn has_first_person_reference(tokens: &[&str]) -> bool {
    tokens.iter().any(|t| FIRST_PERSON_TOKENS.contains(t))
}

fn prompt_role_labels(tokens: &[&str]) -> HashSet<&'static str> {
    let mut labels: HashSet<&'static str> = HashSet::new();
    let has_any = |needles: &[&str]| tokens.iter().any(|t| needles.contains(t));
    let has_cofounder_pair = tokens
        .windows(2)
        .any(|w| w[0] == "co" && matches!(w[1], "founder" | "founders"));
    if has_cofounder_pair || has_any(&["cofounder", "cofounders", "founder", "founders"]) {
        labels.extend([
            "cofounder_of",
            "co_founder_of",
            "founder_of",
            "founded",
            "cofounder",
            "founder",
        ]);
    }
    if has_any(&[
        "company",
        "companies",
        "startup",
        "startups",
        "org",
        "organization",
        "employer",
    ]) {
        labels.extend(AFFILIATION_ROLE_LABELS);
        labels.insert("owns");
    }
    if has_any(&["ceo", "cto", "coo", "cfo", "exec", "executive"]) {
        labels.extend([
            "ceo_of",
            "cto_of",
            "coo_of",
            "cfo_of",
            "leads",
            "cofounder_of",
            "co_founder_of",
            "founder_of",
        ]);
    }
    if has_any(&[
        "teammate",
        "teammates",
        "colleague",
        "colleagues",
        "coworker",
        "coworkers",
        "team",
    ]) {
        labels.extend([
            "works_at",
            "employed_at",
            "member_of",
            "cofounder_of",
            "co_founder_of",
            "founder_of",
            "leads",
            "manages",
            "reports_to",
        ]);
    }
    if has_any(&["advisor", "advisors"]) {
        labels.extend(["advises", "advisor_of", "advisor_to", "advisor"]);
    }
    if has_any(&["investor", "investors"]) {
        labels.extend(["invested_in", "investor_in", "investor"]);
    }
    if has_any(&["manager", "boss", "lead"]) {
        labels.extend(["reports_to", "manages", "leads"]);
    }
    if has_any(&["report", "reports", "direct", "directs"]) {
        labels.extend(["manages", "reports_to"]);
    }
    if has_any(&[
        "project",
        "projects",
        "product",
        "products",
        "repo",
        "repository",
    ]) {
        labels.extend([
            "owns",
            "owned_by",
            "builds",
            "works_on",
            "leads",
            "maintains",
            "part_of",
        ]);
    }
    labels
}

fn strip_entity_prefix_ci(raw: &str) -> &str {
    let prefix = ENTITY_PREFIX.as_bytes();
    let bytes = raw.as_bytes();
    if bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix) {
        &raw[prefix.len()..]
    } else {
        raw
    }
}

fn resolve_principal_entity_id(
    graph: &GraphView,
    raw_principal: &str,
    aliases: Option<&AliasTable>,
) -> Option<String> {
    let trimmed = raw_principal.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = strip_entity_prefix_ci(trimmed).trim();
    let canon_raw = resolve_entity_ref(stripped, aliases);
    let canon = strip_entity_prefix_ci(&canon_raw).trim().to_owned();
    if canon.is_empty() {
        return None;
    }
    let exact = format!("{ENTITY_PREFIX}{canon}");
    if graph
        .nodes
        .get(&exact)
        .is_some_and(|n| n.kind == NodeKind::Entity)
    {
        return Some(exact);
    }
    if !canon.contains(':') {
        let person_canon = resolve_entity_ref(&format!("person:{canon}"), aliases);
        let as_person = format!(
            "{ENTITY_PREFIX}{}",
            strip_entity_prefix_ci(&person_canon).trim()
        );
        if graph
            .nodes
            .get(&as_person)
            .is_some_and(|n| n.kind == NodeKind::Entity)
        {
            return Some(as_person);
        }
        let bare_canon = resolve_entity_ref(&canon, aliases);
        let as_bare = format!(
            "{ENTITY_PREFIX}{}",
            strip_entity_prefix_ci(&bare_canon).trim()
        );
        if graph
            .nodes
            .get(&as_bare)
            .is_some_and(|n| n.kind == NodeKind::Entity)
        {
            return Some(as_bare);
        }
    } else if let Some((kind, bare)) = canon.split_once(':') {
        let bare_resolved = resolve_entity_ref(bare, aliases);
        let qualified = format!("{ENTITY_PREFIX}{kind}:{bare_resolved}");
        if graph
            .nodes
            .get(&qualified)
            .is_some_and(|n| n.kind == NodeKind::Entity)
        {
            return Some(qualified);
        }
    }
    let req_kind = canon.split_once(':').map(|(k, _)| k);
    let bare = canon.rsplit_once(':').map_or(canon.as_str(), |(_, r)| r);
    let bare_resolved = resolve_entity_ref(bare, aliases);
    let mut untyped_match: Option<String> = None;
    let mut other_match: Option<String> = None;
    for n in graph.nodes.values().filter(|n| n.kind == NodeKind::Entity) {
        let Some(name) = n.id.strip_prefix(ENTITY_PREFIX) else {
            continue;
        };
        let node_kind = name.split_once(':').map(|(k, _)| k);
        let node_bare = name.rsplit_once(':').map_or(name, |(_, r)| r);
        if node_bare != bare && node_bare != bare_resolved {
            continue;
        }
        if let Some(expected_kind) = req_kind {
            if node_kind == Some(expected_kind) {
                return Some(n.id.clone());
            }
            if node_kind.is_none() && untyped_match.is_none() {
                untyped_match = Some(n.id.clone());
            }
            continue;
        }
        if node_kind == Some("person") {
            return Some(n.id.clone());
        }
        if node_kind.is_none() && untyped_match.is_none() {
            untyped_match = Some(n.id.clone());
        } else if other_match.is_none() {
            other_match = Some(n.id.clone());
        }
    }
    untyped_match.or(other_match)
}

fn graph_node_interval(graph: &GraphView, id: &str) -> NodeInterval {
    let Some(node) = graph.nodes.get(id) else {
        return NodeInterval::default();
    };
    NodeInterval {
        valid_at: node.valid_at.clone(),
        invalid_at: node.invalid_at.clone(),
    }
}

fn edge_role_label(edge: &GraphEdge) -> String {
    edge.label
        .as_deref()
        .unwrap_or(edge.kind.as_str())
        .trim()
        .to_ascii_lowercase()
}

fn edge_matches_role_set(edge: &GraphEdge, labels: &HashSet<&str>) -> bool {
    let norm = edge_role_label(edge);
    labels.contains(norm.as_str()) || labels.contains(edge.kind.to_ascii_lowercase().as_str())
}

fn edge_is_affiliation(edge: &GraphEdge) -> bool {
    let norm = edge_role_label(edge);
    AFFILIATION_ROLE_LABELS.contains(&norm.as_str())
        || AFFILIATION_ROLE_LABELS.contains(&edge.kind.to_ascii_lowercase().as_str())
}

#[derive(Default)]
struct PrincipalSeeds {
    entities: Vec<SearchHit>,
    origins: Vec<SearchHit>,
    role_matched: bool,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal principal seed resolver combines source, graph, scope, and filtering flags"
)]
fn principal_seeds_internal(
    source: &dyn MemorySource,
    graph: &GraphView,
    namespace: &str,
    prompt: &str,
    principal: Option<&str>,
    aliases: Option<&AliasTable>,
    scope_index: &ScopeIndex,
    workspace: Option<&str>,
    strict_workspace: bool,
    include_archived: bool,
    filter_candidates: bool,
    raw_seeds_empty: bool,
    as_of_ms: f64,
) -> PrincipalSeeds {
    let Some(raw_principal) = principal.map(str::trim).filter(|s| !s.is_empty()) else {
        return PrincipalSeeds::default();
    };
    let lowered = prompt.to_lowercase();
    let tokens = words(&lowered);
    if !has_first_person_reference(&tokens) {
        return PrincipalSeeds::default();
    }
    let Some(principal_id) = resolve_principal_entity_id(graph, raw_principal, aliases) else {
        return PrincipalSeeds::default();
    };
    let scoped_ws = strict_workspace.then_some(workspace).flatten();
    let entity_ok = |entity_id: &str| {
        graph
            .nodes
            .get(entity_id)
            .is_some_and(|n| n.kind == NodeKind::Entity)
            && entity_admitted_in_scope(
                graph,
                entity_id,
                scope_index,
                aliases,
                scoped_ws,
                strict_workspace,
                include_archived,
                as_of_ms,
            )
    };
    if !entity_ok(&principal_id) {
        return PrincipalSeeds::default();
    }
    let edge_ok = |edge: &GraphEdge| {
        if !is_edge_valid_as_of(
            edge,
            &graph_node_interval(graph, &edge.from),
            &graph_node_interval(graph, &edge.to),
            as_of_ms,
        ) {
            return false;
        }
        if let Some(origin_id) = edge.origin.as_deref() {
            let Some(file) = source.get_memory_by_id(origin_id) else {
                return false;
            };
            if filter_candidates && file.frontmatter.status() == Some(MemoryStatus::Candidate) {
                return false;
            }
            if rejection_with_scope(
                &file,
                namespace,
                as_of_ms,
                false,
                workspace,
                strict_workspace,
                include_archived,
                Some(scope_index),
                aliases,
            )
            .is_some()
            {
                return false;
            }
        }
        true
    };

    let mut scores: BTreeMap<String, f64> = BTreeMap::new();
    let mut origin_scores: BTreeMap<String, f64> = BTreeMap::new();
    let record = |scores: &mut BTreeMap<String, f64>, id: String, score: f64| {
        let entry = scores.entry(id).or_insert(0.0);
        if score > *entry {
            *entry = score;
        }
    };

    let wanted = prompt_role_labels(&tokens);
    let mut role_matched = false;
    if wanted.is_empty() {
        if raw_seeds_empty {
            return PrincipalSeeds::default();
        }
        record(&mut scores, principal_id, 0.9);
    } else if let Some(adj) = graph.adjacency.get(&principal_id) {
        for edge in adj {
            if !edge_ok(edge) {
                continue;
            }
            let hop1 = if edge.from == principal_id {
                edge.to.as_str()
            } else {
                edge.from.as_str()
            };
            if hop1 == principal_id || !entity_ok(hop1) {
                continue;
            }
            let direct_match = edge_matches_role_set(edge, &wanted);
            let affil_bridge = edge_is_affiliation(edge);
            if !direct_match && !affil_bridge {
                continue;
            }
            if direct_match {
                role_matched = true;
                record(&mut scores, hop1.to_owned(), 0.95);
                if let Some(origin_id) = edge.origin.as_deref() {
                    record(&mut origin_scores, origin_id.to_owned(), 0.45);
                }
            }
            if let Some(hop1_adj) = graph.adjacency.get(hop1) {
                for peer_edge in hop1_adj {
                    if !edge_ok(peer_edge) || !edge_matches_role_set(peer_edge, &wanted) {
                        continue;
                    }
                    let hop2 = if peer_edge.from == hop1 {
                        peer_edge.to.as_str()
                    } else {
                        peer_edge.from.as_str()
                    };
                    if hop2 == principal_id || hop2 == hop1 || !entity_ok(hop2) {
                        continue;
                    }
                    role_matched = true;
                    let peer_score = if direct_match { 1.0 } else { 0.95 };
                    record(&mut scores, hop2.to_owned(), peer_score);
                    if let Some(origin_id) = peer_edge.origin.as_deref() {
                        record(&mut origin_scores, origin_id.to_owned(), 0.48);
                    }
                }
            }
        }
        if role_matched {
            record(&mut scores, principal_id, 0.6);
        } else {
            return PrincipalSeeds::default();
        }
    } else {
        return PrincipalSeeds::default();
    }

    let mut entities: Vec<SearchHit> = scores
        .into_iter()
        .map(|(id, score)| SearchHit::new(id, score))
        .collect();
    entities.sort_by(by_score_then_id);
    let mut origins: Vec<SearchHit> = origin_scores
        .into_iter()
        .map(|(id, score)| SearchHit::new(id, score))
        .collect();
    origins.sort_by(by_score_then_id);
    PrincipalSeeds {
        entities,
        origins,
        role_matched,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "public memory rejection helper takes candidate, namespace, temporal, scope, and alias inputs"
)]
#[must_use]
pub fn rejection_with_scope(
    file: &MemoryFile,
    namespace: &str,
    as_of_ms: f64,
    include_derived: bool,
    workspace: Option<&str>,
    strict_workspace: bool,
    include_archived: bool,
    scope_index: Option<&ScopeIndex>,
    aliases: Option<&AliasTable>,
) -> Option<&'static str> {
    let ns = file
        .frontmatter
        .get("namespace")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if ns != namespace {
        return Some("other namespace");
    }
    if is_generic_recall_excluded(&file.locator) {
        return Some("artifact path");
    }
    if file.frontmatter.status() == Some(MemoryStatus::Forgotten) {
        return Some("not current as of instant");
    }
    if file.frontmatter.status() == Some(MemoryStatus::Archived) {
        return Some("archived");
    }
    if !include_archived && file.frontmatter.status() == Some(MemoryStatus::Dormant) {
        return Some("dormant");
    }
    if !include_archived
        && (is_archived_or_retired(&file.frontmatter)
            || scope_index
                .is_some_and(|scope| scope.is_memory_entity_archived(file, aliases, as_of_ms)))
    {
        return Some("archived");
    }
    if !is_valid_as_of(&file.frontmatter, as_of_ms) {
        return Some("not current as of instant");
    }
    if strict_workspace
        && let Some(target_ws) = workspace
        && !target_ws.trim().is_empty()
    {
        let empty = ScopeIndex::default();
        let scope = scope_index.unwrap_or(&empty);
        if !workspace_admits(file, target_ws, scope, aliases) {
            return Some("workspace_scope");
        }
    }
    if !include_derived && is_derived(&file.frontmatter) && !is_consolidated(&file.frontmatter) {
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

const UNUSED_DEMOTION_MIN_JUDGED: u64 = 5;
const UNUSED_DEMOTION_FACTOR: f64 = 0.6;

fn usage_count(usage: &serde_json::Map<String, Value>, key: &str) -> u64 {
    let Some(val) = usage.get(key) else {
        return 0;
    };
    if let Some(n) = val.as_u64() {
        return n;
    }
    val.as_f64()
        .filter(|x| x.is_finite() && *x >= 0.0 && x.fract() == 0.0)
        .map_or(0, |x| x as u64)
}

fn usage_factor(fm: &MemoryFrontmatter, pinned: bool) -> f64 {
    if pinned {
        return 1.0;
    }
    let Some(usage) = fm.get("usage").and_then(Value::as_object) else {
        return 1.0;
    };
    let judged = usage_count(usage, "judged");
    let used = usage_count(usage, "used");
    if judged >= UNUSED_DEMOTION_MIN_JUDGED && used == 0 {
        UNUSED_DEMOTION_FACTOR
    } else {
        1.0
    }
}

#[must_use]
pub fn boost(file: &MemoryFile, base: f64, now_ms: f64, weights: &Weights) -> f64 {
    let importance = match file
        .frontmatter
        .get("importance")
        .and_then(|value| value.get("score"))
    {
        Some(value) => value.as_f64().unwrap_or(f64::NAN),
        None => weights.unscored,
    };
    let age_days = match file.frontmatter.created().and_then(parse_instant) {
        Some(created) => ((now_ms - created) / (24.0 * 60.0 * 60.0 * 1000.0)).max(0.0),
        None => f64::NAN,
    };
    let recency = if age_days.is_finite() {
        if weights.type_decay {
            let cat = file.frontmatter.category_name().unwrap_or("fact");
            match default_decay_days(cat) {
                None => 1.0,
                Some(half_life) => 1.0 / (1.0 + age_days / half_life),
            }
        } else {
            1.0 / (1.0 + age_days / weights.recency_days)
        }
    } else {
        weights.undated
    };
    let pinned = file.frontmatter.get("pinned") == Some(&Value::Bool(true));
    base * (1.0 + weights.importance * importance + weights.recency * recency)
        * usage_factor(&file.frontmatter, pinned)
}

fn matched(file: &MemoryFile, boosts: &[FieldBoost], aliases: Option<&AliasTable>) -> f64 {
    boosts
        .iter()
        .filter(|b| {
            let Some(val) = file.frontmatter.get(&b.field).and_then(Value::as_str) else {
                return false;
            };
            if b.field == "workspace" {
                canonical_workspace(val, aliases) == canonical_workspace(&b.value, aliases)
            } else {
                val == b.value.as_str()
            }
        })
        .map(|b| b.factor)
        .product()
}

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

pub fn rank(mut deps: RankDeps<'_>, request: &RankRequest) -> Result<Ranking, RankError> {
    let seeded = seed_stage(&mut deps, request)?;
    Ok(rank_seeded(&deps, request, seeded))
}

const RRF_K: f64 = 60.0;

fn margin_cut(cosines: &[f64], min_cosine: f64) -> Vec<bool> {
    let top = cosines.iter().copied().fold(min_cosine, f64::max);
    let span = top - min_cosine;
    let margin = |cos: f64| {
        if span > 0.0 {
            ((cos - min_cosine) / span).clamp(0.0, 1.0)
        } else {
            1.0
        }
    };
    let mut order: Vec<usize> = (0..cosines.len()).collect();
    order.sort_by(|&a, &b| cosines[b].total_cmp(&cosines[a]));
    let cliff = order
        .windows(2)
        .position(|w| margin(cosines[w[1]]) < margin(cosines[w[0]]) * RELEVANCE_DROP_RATIO)
        .map_or(order.len(), |i| i + 1);
    let mut out = vec![false; cosines.len()];
    for (rank, &i) in order.iter().enumerate() {
        out[i] = rank < cliff && margin(cosines[i]) >= RELATIVE_TAIL_RATIO;
    }
    out
}

fn fuse_rrf(lexical: &[SearchHit], vector: &[VectorHit]) -> Vec<SearchHit> {
    let mut scores: HashMap<String, f64> = HashMap::new();
    for (idx, hit) in lexical.iter().enumerate() {
        let rel = hit.relevance.map_or(1.0, |r| r.clamp(0.05, 1.0));
        let lex_weight = rel * rel;
        *scores.entry(hit.id.clone()).or_insert(0.0) += lex_weight / (RRF_K + (idx + 1) as f64);
    }
    for (idx, hit) in vector.iter().enumerate() {
        let cos = hit.cosine.clamp(0.0, 1.0);
        let vec_weight = cos * cos;
        if vec_weight > 0.0 {
            *scores.entry(hit.id.clone()).or_insert(0.0) += vec_weight / (RRF_K + (idx + 1) as f64);
        }
    }
    let mut fused: Vec<SearchHit> = scores
        .into_iter()
        .map(|(id, score)| SearchHit {
            id,
            score,
            relevance: None,
            matched_words: None,
        })
        .collect();
    fused.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.id.cmp(&b.id))
    });
    scale_hits(&fused)
}

fn contradicted_positions(
    ranked: &[Ranked],
    peers: &HashMap<String, Vec<String>>,
    aliases: Option<&AliasTable>,
) -> HashSet<usize> {
    let valid_from = |position: usize| {
        effective_valid_at(&ranked[position].file.frontmatter)
            .and_then(parse_instant)
            .unwrap_or(f64::NEG_INFINITY)
    };
    let inferred = |position: usize| {
        ranked[position].file.frontmatter.origin() == Some(MemoryOrigin::Inferred)
    };
    let workspace = |position: usize| {
        let raw = ranked[position].file.frontmatter.get("workspace");
        canonical_workspace(raw.and_then(Value::as_str).unwrap_or_default(), aliases)
    };
    let mut newest_first: Vec<usize> = (0..ranked.len()).collect();
    newest_first.sort_by(|&a, &b| valid_from(b).total_cmp(&valid_from(a)));
    let mut hidden: HashSet<usize> = HashSet::new();
    for (order, &newer) in newest_first.iter().enumerate() {
        if hidden.contains(&newer) {
            continue;
        }
        let Some(contradicted) = ranked[newer]
            .file
            .frontmatter
            .id()
            .and_then(|id| peers.get(id))
        else {
            continue;
        };
        hidden.extend(newest_first[order + 1..].iter().filter(|&&older| {
            (!inferred(newer) || inferred(older))
                && workspace(newer) == workspace(older)
                && ranked[older]
                    .file
                    .frontmatter
                    .id()
                    .is_some_and(|id| contradicted.iter().any(|peer| peer == id))
        }));
    }
    hidden
}

#[must_use]
pub fn rank_seeded(deps: &RankDeps<'_>, request: &RankRequest, seeded: SeedOutcome) -> Ranking {
    let as_of_ms = seeded.as_of_ms;
    let vector_used = seeded.vector_used;
    let vector_degraded = seeded.vector_degraded;
    if request.min_relevance > 0.0 && is_acknowledgement_prompt(&request.prompt) {
        return Ranking {
            expanded_count: 0,
            lexical: seeded.lexical,
            merged: Vec::new(),
            walk: Vec::new(),
            dropped: seeded.dropped,
            ranked: Vec::new(),
            picked: Vec::new(),
            as_of_ms,
            vector_used,
            vector_degraded,
        };
    }
    let scope = match deps.scope_index {
        Some(existing) => Cow::Borrowed(existing),
        None => Cow::Owned(ScopeIndex::from_corpus(
            deps.source,
            &request.namespace,
            deps.graph,
            deps.aliases,
        )),
    };
    let mut dropped: Vec<DroppedCandidate> = seeded.dropped;
    let mut dropped_ids: HashSet<String> = dropped.iter().map(|d| d.id.clone()).collect();

    let mut passing_lexical: Vec<SearchHit> = if request.min_relevance > 0.0 {
        let mut kept = Vec::with_capacity(seeded.lexical.len());
        for hit in &seeded.lexical {
            if hit.relevance.is_some_and(|rel| rel < request.min_relevance) {
                if dropped_ids.insert(hit.id.clone()) {
                    dropped.push(DroppedCandidate {
                        id: hit.id.clone(),
                        reason: "below_relevance_threshold".to_owned(),
                    });
                }
            } else {
                kept.push(hit.clone());
            }
        }
        kept
    } else {
        seeded.lexical.clone()
    };

    let mut raw_seeds = if vector_used {
        let enforce_similarity = request.min_relevance > 0.0 && seeded.min_cosine > 0.0;
        if enforce_similarity {
            let lexical_floor = (seeded.min_cosine * 0.78).min(seeded.min_cosine);
            let mut semantically_ok = Vec::with_capacity(passing_lexical.len());
            for hit in passing_lexical {
                if let Some(&cos) = seeded.lexical_cosines.get(&hit.id)
                    && cos < lexical_floor
                {
                    if dropped_ids.insert(hit.id.clone()) {
                        dropped.push(DroppedCandidate {
                            id: hit.id,
                            reason: "below_similarity_threshold".to_owned(),
                        });
                    }
                    continue;
                }
                semantically_ok.push(hit);
            }
            passing_lexical = semantically_ok;
        }
        let vector_floor = if enforce_similarity {
            seeded.min_cosine
        } else {
            0.0
        };
        let passing_lexical_ids: HashSet<&str> =
            passing_lexical.iter().map(|h| h.id.as_str()).collect();
        let mut passing_vector = Vec::with_capacity(seeded.vector.len());
        for hit in &seeded.vector {
            if vector_floor > 0.0 && hit.cosine < vector_floor {
                if !passing_lexical_ids.contains(hit.id.as_str())
                    && dropped_ids.insert(hit.id.clone())
                {
                    dropped.push(DroppedCandidate {
                        id: hit.id.clone(),
                        reason: "below_similarity_threshold".to_owned(),
                    });
                }
            } else {
                passing_vector.push(hit.clone());
            }
        }
        if enforce_similarity {
            let keep = margin_cut(
                &passing_vector.iter().map(|h| h.cosine).collect::<Vec<_>>(),
                seeded.min_cosine,
            );
            let mut kept = Vec::with_capacity(passing_vector.len());
            for (hit, keep) in passing_vector.into_iter().zip(keep) {
                if keep {
                    kept.push(hit);
                } else if !passing_lexical_ids.contains(hit.id.as_str())
                    && dropped_ids.insert(hit.id.clone())
                {
                    dropped.push(DroppedCandidate {
                        id: hit.id,
                        reason: "below_relevance_threshold".to_owned(),
                    });
                }
            }
            passing_vector = kept;
        }
        if passing_vector.is_empty() {
            scale_hits(&passing_lexical)
        } else {
            fuse_rrf(&passing_lexical, &passing_vector)
        }
    } else {
        scale_hits(&passing_lexical)
    };
    let scoped_ws = request
        .strict_workspace
        .then_some(request.workspace.as_deref())
        .flatten();
    let mut entity_named = deps
        .graph
        .map(|graph| {
            entity_seeds_scoped(
                graph,
                &request.prompt,
                deps.aliases,
                &scope,
                scoped_ws,
                request.include_archived,
                request.min_relevance,
                raw_seeds.is_empty(),
                as_of_ms,
            )
        })
        .unwrap_or_default();
    if let Some(graph) = deps.graph {
        let semantic = semantic_entity_seeds(
            graph,
            &seeded.entity_vector,
            deps.aliases,
            &scope,
            scoped_ws,
            request.include_archived,
            seeded.min_cosine,
            request.min_relevance > 0.0 && seeded.min_cosine > 0.0,
            as_of_ms,
        );
        if !semantic.is_empty() {
            let mut merged: BTreeMap<String, f64> = BTreeMap::new();
            for hit in entity_named.iter().chain(semantic.iter()) {
                let slot = merged.entry(hit.id.clone()).or_insert(0.0);
                if hit.score > *slot {
                    *slot = hit.score;
                }
            }
            entity_named = merged
                .into_iter()
                .map(|(id, score)| SearchHit::new(id, score))
                .collect();
            entity_named.sort_by(by_score_then_id);
        }
    }
    let anchored = if let Some(graph) = deps.graph
        && let Some(principal) = request.principal.as_deref()
    {
        principal_seeds_internal(
            deps.source,
            graph,
            &request.namespace,
            &request.prompt,
            Some(principal),
            deps.aliases,
            &scope,
            request.workspace.as_deref(),
            request.strict_workspace,
            request.include_archived,
            request.filter_candidates,
            raw_seeds.is_empty(),
            as_of_ms,
        )
    } else {
        PrincipalSeeds::default()
    };
    let named = if anchored.entities.is_empty() {
        entity_named.clone()
    } else {
        let mut merged: BTreeMap<String, f64> = BTreeMap::new();
        for hit in entity_named.iter().chain(anchored.entities.iter()) {
            let slot = merged.entry(hit.id.clone()).or_insert(0.0);
            if hit.score > *slot {
                *slot = hit.score;
            }
        }
        let mut out: Vec<SearchHit> = merged
            .into_iter()
            .map(|(id, score)| SearchHit::new(id, score))
            .collect();
        out.sort_by(by_score_then_id);
        out
    };

    if raw_seeds.is_empty() && named.is_empty() {
        return Ranking {
            expanded_count: 0,
            lexical: seeded.lexical,
            merged: raw_seeds,
            walk: Vec::new(),
            dropped,
            ranked: Vec::new(),
            picked: Vec::new(),
            as_of_ms,
            vector_used,
            vector_degraded,
        };
    }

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
    let mut base_seeds = expand_via_graph(
        deps.graph,
        request.graph.as_ref(),
        &[raw_seeds.as_slice(), entity_named.as_slice()].concat(),
        as_of_ms,
        Some(&mut walk),
        None,
    );
    let mut role_protected_ids: HashSet<String> = HashSet::new();
    let graph_walk_enabled = request
        .graph
        .as_ref()
        .is_some_and(|opts| opts.max_hops > 0 && opts.beam_width > 0);
    if !anchored.entities.is_empty() && graph_walk_enabled {
        let mut merged_seeds: BTreeMap<String, f64> = BTreeMap::new();
        for hit in base_seeds {
            let slot = merged_seeds.entry(hit.id).or_insert(0.0);
            if hit.score > *slot {
                *slot = hit.score;
            }
        }
        if anchored.role_matched {
            for seed in &anchored.entities {
                let expanded = expand_via_graph(
                    deps.graph,
                    request.graph.as_ref(),
                    std::slice::from_ref(seed),
                    as_of_ms,
                    Some(&mut walk),
                    None,
                );
                for hit in expanded {
                    let is_entity = deps
                        .graph
                        .and_then(|g| g.nodes.get(&hit.id))
                        .is_some_and(|n| n.kind == NodeKind::Entity);
                    if !is_entity {
                        role_protected_ids.insert(hit.id.clone());
                    }
                    let slot = merged_seeds.entry(hit.id).or_insert(0.0);
                    if hit.score > *slot {
                        *slot = hit.score;
                    }
                }
            }
            for hit in &anchored.origins {
                role_protected_ids.insert(hit.id.clone());
                let slot = merged_seeds.entry(hit.id.clone()).or_insert(0.0);
                if hit.score > *slot {
                    *slot = hit.score;
                }
            }
        } else {
            let expanded = expand_via_graph(
                deps.graph,
                request.graph.as_ref(),
                &anchored.entities,
                as_of_ms,
                Some(&mut walk),
                None,
            );
            for hit in expanded {
                let slot = merged_seeds.entry(hit.id).or_insert(0.0);
                if hit.score > *slot {
                    *slot = hit.score;
                }
            }
        }
        base_seeds = merged_seeds
            .into_iter()
            .map(|(id, score)| SearchHit::new(id, score))
            .collect();
        base_seeds.sort_by(by_score_then_id);
    }
    let mut seeds = base_seeds;
    seeds.retain(|hit| {
        deps.graph
            .and_then(|graph| graph.nodes.get(&hit.id))
            .is_none_or(|node| node.kind != NodeKind::Entity)
    });
    if request.min_relevance > 0.0
        && let Some(graph) = deps.graph
    {
        let matched: HashSet<&str> = raw_seeds.iter().map(|h| h.id.as_str()).collect();
        let covering = entity_seeds_scoped(
            graph,
            &request.prompt,
            deps.aliases,
            &scope,
            scoped_ws,
            request.include_archived,
            request.min_relevance,
            true,
            as_of_ms,
        );
        let named_links: HashSet<&str> = covering
            .iter()
            .chain(anchored.entities.iter())
            .flat_map(|hit| graph.adjacency.get(&hit.id).map_or(&[][..], Vec::as_slice))
            .flat_map(|edge| [edge.from.as_str(), edge.to.as_str()])
            .collect();
        let linked = |id: &str| named_links.contains(id) || role_protected_ids.contains(id);
        seeds.retain(|hit| {
            let id = hit.id.as_str();
            if matched.contains(id) || linked(id) {
                return true;
            }
            if dropped_ids.insert(hit.id.clone()) {
                dropped.push(DroppedCandidate {
                    id: hit.id.clone(),
                    reason: "below_relevance_threshold".to_owned(),
                });
            }
            false
        });
        for hit in &mut raw_seeds {
            if linked(&hit.id) {
                hit.matched_words = None;
            }
        }
    }

    let mut by_id: BTreeMap<String, MemoryFile> = BTreeMap::new();
    let prompt_key = request.saved_turns.prompt_key(&request.prompt);
    for hit in &seeds {
        let Some(file) = deps.source.get_memory_by_id(&hit.id) else {
            if dropped_ids.insert(hit.id.clone()) {
                dropped.push(DroppedCandidate {
                    id: hit.id.clone(),
                    reason: "no such memory".to_owned(),
                });
            }
            continue;
        };
        if request.filter_candidates && file.frontmatter.status() == Some(MemoryStatus::Candidate) {
            if dropped_ids.insert(hit.id.clone()) {
                dropped.push(DroppedCandidate {
                    id: hit.id.clone(),
                    reason: "candidate_uncorroborated".to_owned(),
                });
            }
            continue;
        }
        if let Some(reason) = rejection_with_scope(
            &file,
            &request.namespace,
            as_of_ms,
            request.include_derived,
            request.workspace.as_deref(),
            request.strict_workspace,
            request.include_archived,
            Some(&scope),
            deps.aliases,
        )
        .or_else(|| {
            request
                .saved_turns
                .hides(saved_turn(&file), prompt_key)
                .then_some(SAVED_TURN)
        }) {
            if dropped_ids.insert(hit.id.clone()) {
                dropped.push(DroppedCandidate {
                    id: hit.id.clone(),
                    reason: reason.to_owned(),
                });
            }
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
                    * matched(file, &request.weights.boosts, deps.aliases),
                file: file.clone(),
            })
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    if request.min_relevance > 0.0 && !ranked.is_empty() {
        let floor = ranked[0].score * RELATIVE_TAIL_RATIO;
        let cliff = ranked
            .windows(2)
            .position(|w| w[1].score < w[0].score * RELEVANCE_DROP_RATIO)
            .map_or(ranked.len(), |i| i + 1);
        let mut kept = Vec::with_capacity(ranked.len());
        for (idx, entry) in ranked.into_iter().enumerate() {
            let id = entry.file.frontmatter.id().unwrap_or_default().to_owned();
            if (entry.score < floor || idx >= cliff) && !role_protected_ids.contains(&id) {
                if !id.is_empty() && dropped_ids.insert(id.clone()) {
                    dropped.push(DroppedCandidate {
                        id,
                        reason: "below_relevance_threshold".to_owned(),
                    });
                }
            } else {
                kept.push(entry);
            }
        }
        ranked = kept;
    }

    if request.suppress_contradictions && !ranked.is_empty() {
        let mut peers: HashMap<String, Vec<String>> = HashMap::new();
        for entry in &ranked {
            let Some(id) = entry.file.frontmatter.id() else {
                continue;
            };
            if let Some(graph) = deps.graph
                && let Some(edges) = graph.adjacency.get(id)
            {
                for edge in edges {
                    if edge.kind == "contradicts" {
                        let peer = if edge.from == id {
                            &edge.to
                        } else {
                            &edge.from
                        };
                        peers.entry(id.to_owned()).or_default().push(peer.clone());
                        peers.entry(peer.clone()).or_default().push(id.to_owned());
                    }
                }
            }
            if let Some(links) = entry
                .file
                .frontmatter
                .get("links")
                .and_then(Value::as_array)
            {
                for link in links {
                    if link.get("kind").and_then(Value::as_str) == Some("contradicts")
                        && let Some(target) = link.get("targetId").and_then(Value::as_str)
                    {
                        peers
                            .entry(id.to_owned())
                            .or_default()
                            .push(target.to_owned());
                        peers
                            .entry(target.to_owned())
                            .or_default()
                            .push(id.to_owned());
                    }
                }
            }
        }
        let mut present: HashSet<String> = ranked
            .iter()
            .filter_map(|entry| entry.file.frontmatter.id().map(str::to_owned))
            .collect();
        for entry in &mut ranked {
            let id = entry.file.frontmatter.id().unwrap_or_default().to_owned();
            let explicit = entry.file.frontmatter.origin() != Some(MemoryOrigin::Inferred);
            let replacement = peers
                .get(&id)
                .into_iter()
                .flatten()
                .filter_map(|peer| deps.source.get_memory_by_id(peer))
                .filter(|newer| {
                    let fm = &newer.frontmatter;
                    changes_value_of(newer, &entry.file)
                        && !(explicit && fm.origin() == Some(MemoryOrigin::Inferred))
                        && fm.status() != Some(MemoryStatus::Candidate)
                        && rejection_with_scope(
                            newer,
                            &request.namespace,
                            as_of_ms,
                            request.include_derived,
                            request.workspace.as_deref(),
                            request.strict_workspace,
                            request.include_archived,
                            Some(&scope),
                            deps.aliases,
                        )
                        .is_none()
                })
                .max_by(|a, b| {
                    let valid = |file: &MemoryFile| {
                        effective_valid_at(&file.frontmatter).and_then(parse_instant)
                    };
                    valid(a)
                        .partial_cmp(&valid(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            if let Some(newer) = replacement
                && let Some(newer_id) = newer.frontmatter.id().map(str::to_owned)
                && present.insert(newer_id)
            {
                if dropped_ids.insert(id.clone()) {
                    dropped.push(DroppedCandidate {
                        id,
                        reason: "contradicted".to_owned(),
                    });
                }
                entry.file = newer;
            }
        }
        let hidden = contradicted_positions(&ranked, &peers, deps.aliases);
        let mut kept = Vec::with_capacity(ranked.len());
        for (position, entry) in ranked.into_iter().enumerate() {
            if !hidden.contains(&position) {
                kept.push(entry);
                continue;
            }
            let id = entry.file.frontmatter.id().unwrap_or_default().to_owned();
            if dropped_ids.insert(id.clone()) {
                dropped.push(DroppedCandidate {
                    id,
                    reason: "contradicted".to_owned(),
                });
            }
        }
        ranked = kept;
    }

    let surviving_ids: HashSet<&str> = ranked
        .iter()
        .filter_map(|entry| entry.file.frontmatter.id())
        .collect();
    dropped.retain(|candidate| !surviving_ids.contains(candidate.id.as_str()));

    let picked = diversify(&ranked, request.weights.mmr_lambda, request.depth);

    Ranking {
        expanded_count: seeds.len().saturating_sub(raw_seeds.len()),
        lexical: seeded.lexical,
        merged: raw_seeds,
        walk,
        dropped,
        ranked,
        picked,
        as_of_ms,
        vector_used,
        vector_degraded,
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
    const JUL_MS: f64 = 1_783_814_400_000.0;
    const APR_MS: f64 = 1_775_001_600_000.0;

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
            type_decay: false,
        }
    }

    fn request(weights: Weights) -> RankRequest {
        RankRequest {
            prompt: "staging port".to_owned(),
            namespace: "team".to_owned(),
            as_of_ms: None,
            width: 30,
            depth: 10,
            include_derived: false,
            include_archived: false,
            filter_candidates: false,
            suppress_contradictions: false,
            workspace: None,
            strict_workspace: true,
            min_relevance: 0.0,
            principal: None,
            saved_turns: SavedTurns::Keep,
            graph: None,
            weights,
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
            scope_index: None,
        };
        rank(deps, request).unwrap_or_else(|err| panic!("{err}"))
    }

    fn ids(list: &[Ranked]) -> Vec<&str> {
        list.iter()
            .map(|entry| entry.file.frontmatter.id().unwrap_or_default())
            .collect()
    }

    fn hit(id: &str, score: f64) -> SearchHit {
        SearchHit::new(id, score)
    }

    #[test]
    fn the_words_of_a_replaced_memory_find_the_version_current_at_that_instant() {
        const MAY: &str = "2026-05-01T00:00:00.000Z";
        const JUN: &str = "2026-06-01T00:00:00.000Z";
        const MAY_MS: f64 = 1_778_803_200_000.0;
        let replaced = |id: &str, content: &str, from: &str, until: &str, by: &str| {
            mem(
                id,
                content,
                "team",
                &[
                    ("status", "superseded".into()),
                    ("valid_at", from.into()),
                    ("invalid_at", until.into()),
                    ("supersededBy", by.into()),
                ],
            )
        };
        let first = replaced("first", "We use pnpm here, not npm.", MAR, MAY, "second");
        let second = replaced("second", "We use bun here now.", MAY, JUN, "third");
        let third = mem(
            "third",
            "Deno handles packages.",
            "team",
            &[("valid_at", JUN.into())],
        );
        let other = mem("other", "Staging runs on port 4000.", "team", &[]);
        let found = |files: &[&MemoryFile], as_of_ms: Option<f64>| -> Vec<String> {
            let files: Vec<MemoryFile> = files.iter().map(|&file| file.clone()).collect();
            let ask = RankRequest {
                prompt: "should I use npm or pnpm?".to_owned(),
                as_of_ms,
                min_relevance: DEFAULT_MIN_RELEVANCE,
                ..request(weights())
            };
            ids(&ranked(&files, &ask).ranked)
                .into_iter()
                .map(str::to_owned)
                .collect()
        };

        let all = [&first, &second, &third, &other];
        assert_eq!(found(&all, None), ["third"]);
        assert_eq!(found(&all, Some(MAY_MS)), ["second"]);
        assert_eq!(found(&all, Some(APR_MS)), ["first"]);

        assert!(found(&[&second, &third, &other], None).is_empty());
        assert!(found(&[&first, &second, &other], None).is_empty());
        let mut forgotten = third.clone();
        forgotten.frontmatter.set("status", "forgotten");
        assert!(found(&[&first, &second, &forgotten, &other], None).is_empty());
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
        assert_eq!(got.merged.len(), 2);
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
    fn closed_memories_neither_crowd_out_nor_outweigh_the_current_one() {
        let mut files: Vec<MemoryFile> = (0..40)
            .map(|index| {
                mem(
                    &format!("closed-{index:02}"),
                    "the staging port for checkout is 8080",
                    "team",
                    &[("status", "superseded".into()), ("invalid_at", MAR.into())],
                )
            })
            .collect();
        files.push(mem("now", "checkout staging moved to 9443", "team", &[]));
        let ask = RankRequest {
            prompt: "which staging port does checkout use".to_owned(),
            width: 5,
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let with_history = ranked(&files, &ask);
        assert_eq!(ids(&with_history.picked), ["now"]);
        assert_eq!(with_history.merged.len(), 1);
        assert_eq!(with_history.dropped.len(), 40);
    }

    #[test]
    fn of_two_contradicting_memories_the_newer_is_kept_unless_only_it_is_inferred() {
        let kept = |older: &[(&str, Value)], newer: &[(&str, Value)]| {
            let mut old = mem("old", "staging port staging port", "team", older);
            old.frontmatter.set("valid_at", "2026-01-01T00:00:00.000Z");
            let mut new = mem("new", "the staging port moved to 9443", "team", newer);
            new.frontmatter.set(
                "links",
                serde_json::json!([{ "kind": "contradicts", "targetId": "old" }]),
            );
            let got = ranked(
                &[old, new],
                &RankRequest {
                    suppress_contradictions: true,
                    ..request(weights())
                },
            );
            let mut kept: Vec<String> = ids(&got.ranked).into_iter().map(str::to_owned).collect();
            kept.sort_unstable();
            for hidden in &got.dropped {
                assert_eq!(hidden.reason, "contradicted");
            }
            kept
        };
        let inferred = [("origin", Value::from("inferred"))];
        let explicit = [("origin", Value::from("explicit"))];
        assert_eq!(kept(&[], &[]), ["new"]);
        assert_eq!(kept(&inferred, &explicit), ["new"]);
        assert_eq!(kept(&inferred, &inferred), ["new"]);
        assert_eq!(kept(&explicit, &inferred), ["new", "old"]);
        assert_eq!(kept(&[], &inferred), ["new", "old"]);
        let workspace = |name: &str| [("workspace", Value::from(name))];
        assert_eq!(
            kept(&workspace("project:atlas"), &workspace("atlas")),
            ["new"]
        );
        assert_eq!(kept(&workspace("atlas"), &[]), ["new", "old"]);
    }

    #[test]
    fn a_matching_memory_with_a_linked_replacement_returns_the_replacement() {
        let returned = |entity: &str, origin: &str| {
            let port = |id: &str, content: &str, entity: &str, port: &str, valid_at: &str| {
                let mut file = mem(id, content, "team", &[]);
                file.frontmatter.set("entityRef", entity);
                file.frontmatter.set("valid_at", valid_at);
                file.frontmatter
                    .set("structuredAttributes", serde_json::json!({ "port": port }));
                file
            };
            let mut old = port("old", "staging port 8080", "env:staging", "8080", MAR);
            old.frontmatter.set(
                "links",
                serde_json::json!([{ "kind": "contradicts", "targetId": "new" }]),
            );
            let since = "2026-05-01T00:00:00.000Z";
            let mut new = port("new", "traffic arrives on 9443", entity, "9443", since);
            new.frontmatter.set("origin", origin);
            let got = ranked(
                &[old, new],
                &RankRequest {
                    suppress_contradictions: true,
                    ..request(weights())
                },
            );
            ids(&got.picked).join(",")
        };
        assert_eq!(returned("env:staging", "explicit"), "new");
        assert_eq!(returned("env:staging", "inferred"), "old");
        assert_eq!(returned("env:production", "explicit"), "old");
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
    fn scaling_counts_an_id_once_at_its_best_score() {
        let scaled = scale_hits(&[hit("a", 10.0), hit("a", 2.0), hit("b", 1.0)]);
        assert_eq!(scaled, [hit("a", 1.0), hit("b", 0.1)]);
    }

    #[test]
    fn scale_order_is_deterministic_including_ties() {
        let a = scale_hits(&[hit("zulu", 1.0), hit("alpha", 1.0)]);
        assert_eq!(
            a.iter().map(|hit| hit.id.as_str()).collect::<Vec<_>>(),
            ["alpha", "zulu"]
        );
        let b = scale_hits(&[hit("alpha", 1.0), hit("zulu", 1.0)]);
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
    fn boost_demotes_repeatedly_judged_unused_memories_only() {
        let w = weights();
        let plain = mem("x", "x", "team", &[]);
        let base_score = boost(&plain, 1.0, APR_MS, &w);

        let delivered_only = mem(
            "x",
            "x",
            "team",
            &[(
                "usage",
                serde_json::json!({"delivered": 10, "judged": 0, "used": 0, "misleading": 0}),
            )],
        );
        assert_eq!(boost(&delivered_only, 1.0, APR_MS, &w), base_score);

        let below_threshold = mem(
            "x",
            "x",
            "team",
            &[(
                "usage",
                serde_json::json!({"delivered": 10, "judged": 4, "used": 0, "misleading": 0}),
            )],
        );
        assert_eq!(boost(&below_threshold, 1.0, APR_MS, &w), base_score);

        let used_once = mem(
            "x",
            "x",
            "team",
            &[(
                "usage",
                serde_json::json!({"delivered": 10, "judged": 5, "used": 1, "misleading": 0}),
            )],
        );
        assert_eq!(boost(&used_once, 1.0, APR_MS, &w), base_score);

        let demoted = mem(
            "x",
            "x",
            "team",
            &[(
                "usage",
                serde_json::json!({"delivered": 5, "judged": 5, "used": 0, "misleading": 0}),
            )],
        );
        assert!(
            (boost(&demoted, 1.0, APR_MS, &w) - base_score * UNUSED_DEMOTION_FACTOR).abs() < 1e-12
        );

        let pinned_unused = mem(
            "x",
            "x",
            "team",
            &[
                ("pinned", serde_json::json!(true)),
                (
                    "usage",
                    serde_json::json!({"delivered": 25, "judged": 25, "used": 0, "misleading": 0}),
                ),
            ],
        );
        assert!((boost(&pinned_unused, 1.0, APR_MS, &w) - base_score).abs() < 1e-12);
        assert!((usage_factor(&demoted.frontmatter, true) - 1.0).abs() < 1e-12);
        assert!((usage_factor(&demoted.frontmatter, false) - UNUSED_DEMOTION_FACTOR).abs() < 1e-12);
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
        assert!(diversify(&ranked, 0.5, 0).is_empty());
    }

    #[test]
    fn workspace_admits_handles_explicit_workspace_project_refs_aliases_and_globals() {
        let aliases = crate::core::entity_alias::build_alias_table(&[
            crate::core::entity_alias::AliasEntry {
                from: "project:superaligned".to_owned(),
                to: "superaligned".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: MAR.to_owned(),
                reason: None,
            },
        ]);
        let files = vec![
            mem(
                "ws-same",
                "staging port is 3000",
                "team",
                &[("workspace", "superaligned".into())],
            ),
            mem(
                "ws-alias",
                "staging port is 3001",
                "team",
                &[("workspace", "project:superaligned".into())],
            ),
            mem(
                "ws-other",
                "staging port is 3002",
                "team",
                &[("workspace", "orbit".into())],
            ),
            mem(
                "proj-other",
                "staging port is 3003",
                "team",
                &[("entityRef", "project:designkit".into())],
            ),
            mem(
                "bare-known-other",
                "staging port is 3004",
                "team",
                &[("entityRef", "orbit".into())],
            ),
            mem(
                "global-person",
                "staging port is 3005",
                "team",
                &[("entityRef", "person:alice".into())],
            ),
            mem("global-plain", "staging port is 3006", "team", &[]),
            mem(
                "proj-alias",
                "staging port is 3007",
                "team",
                &[("entityRef", "project:superaligned".into())],
            ),
            mem(
                "proj-worktree",
                "staging port is 3008",
                "team",
                &[("entityRef", "project:superaligned-website".into())],
            ),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let view = crate::core::graph::store::build_view(
            &files,
            Some(&aliases),
            &crate::core::vocab::FIXTURE,
        );
        let scope = ScopeIndex::from_corpus(&source, "team", Some(&view), Some(&aliases));
        assert!(scope.is_known_project("superaligned"));
        assert!(scope.is_known_project("orbit"));
        assert!(scope.is_known_project("designkit"));

        assert!(workspace_admits(
            &files[0],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(
            &files[1],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(
            &files[0],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(!workspace_admits(
            &files[2],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(!workspace_admits(
            &files[3],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(!workspace_admits(
            &files[4],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(
            &files[5],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(
            &files[6],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(
            &files[7],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(
            &files[8],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(!workspace_admits(
            &files[8],
            "orbit",
            &scope,
            Some(&aliases)
        ));
    }

    #[test]
    fn min_relevance_filters_weak_lexical_hits_and_tail_noise_and_zero_disables_it() {
        let files = vec![
            mem(
                "strong",
                "postgres connection pooler pgbouncer transaction mode port 6432",
                "team",
                &[],
            ),
            mem(
                "weak",
                "annual team offsite planning document mentions pooler once among many unrelated paragraphs about snacks travel hotels flights budgets and schedules",
                "team",
                &[],
            ),
            mem(
                "off-1",
                "kubernetes ingress controller tls certificate rotation",
                "team",
                &[],
            ),
            mem(
                "off-2",
                "frontend design tokens typography color scale",
                "team",
                &[],
            ),
            mem(
                "off-3",
                "billing invoice webhook retry backoff policy",
                "team",
                &[],
            ),
            mem(
                "off-4",
                "redis session cache eviction metrics dashboard",
                "team",
                &[],
            ),
        ];

        let strict_req = RankRequest {
            prompt: "postgres connection pooler pgbouncer transaction mode".to_owned(),
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let strict = ranked(&files, &strict_req);
        assert_eq!(ids(&strict.ranked), ["strong"]);
        assert!(
            strict
                .dropped
                .iter()
                .any(|d| d.id == "weak" && d.reason == "below_relevance_threshold"),
            "{:?}",
            strict.dropped
        );

        let disabled_req = RankRequest {
            min_relevance: 0.0,
            ..strict_req
        };
        let disabled = ranked(&files, &disabled_req);
        assert_eq!(ids(&disabled.ranked), ["strong", "weak"]);
        assert!(
            disabled
                .dropped
                .iter()
                .all(|d| d.reason != "below_relevance_threshold")
        );
    }

    #[test]
    fn workspace_admits_resolves_non_project_aliases_and_guards_empty_project_prefix() {
        let aliases = crate::core::entity_alias::build_alias_table(&[
            crate::core::entity_alias::AliasEntry {
                from: "repo:orbit".to_owned(),
                to: "project:orbit".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: MAR.to_owned(),
                reason: None,
            },
            crate::core::entity_alias::AliasEntry {
                from: "codebase:atlas".to_owned(),
                to: "atlas".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: MAR.to_owned(),
                reason: None,
            },
        ]);
        let files = vec![
            mem(
                "sa-ws",
                "superaligned fact",
                "team",
                &[("workspace", "superaligned".into())],
            ),
            mem(
                "atlas-ws",
                "atlas fact",
                "team",
                &[("workspace", "atlas".into())],
            ),
            mem(
                "repo-alias",
                "orbit repo details",
                "team",
                &[("entityRef", "repo:orbit".into())],
            ),
            mem(
                "bare-alias",
                "atlas codebase details",
                "team",
                &[("entityRef", "codebase:atlas".into())],
            ),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let view = crate::core::graph::store::build_view(
            &files,
            Some(&aliases),
            &crate::core::vocab::FIXTURE,
        );
        let scope = ScopeIndex::from_corpus(&source, "team", Some(&view), Some(&aliases));

        assert!(!workspace_admits(
            &files[2],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(&files[2], "orbit", &scope, Some(&aliases)));
        assert!(!workspace_admits(
            &files[3],
            "superaligned",
            &scope,
            Some(&aliases)
        ));
        assert!(workspace_admits(&files[3], "atlas", &scope, Some(&aliases)));
        assert_eq!(canonical_workspace("project:", None), "project:");
        assert!(!workspace_admits(&files[0], "project:", &scope, None));
        assert!(workspace_admits(&files[0], "   ", &scope, None));
    }

    #[test]
    fn resolve_principal_handles_case_prefix_aliases_and_prefers_person() {
        let aliases = crate::core::entity_alias::build_alias_table(&[
            crate::core::entity_alias::AliasEntry {
                from: "person:ali".to_owned(),
                to: "person:alice".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: MAR.to_owned(),
                reason: None,
            },
            crate::core::entity_alias::AliasEntry {
                from: "person:bob".to_owned(),
                to: "person:bob_smith".to_owned(),
                verdict: crate::core::entity_alias::Verdict::Same,
                at: MAR.to_owned(),
                reason: None,
            },
        ]);
        let files = vec![
            mem(
                "m-agent",
                "Alice agent profile",
                "team",
                &[("entityRef", "agent:alice".into())],
            ),
            mem(
                "m-person",
                "Alice person profile",
                "team",
                &[("entityRef", "person:alice".into())],
            ),
            mem(
                "m-bob",
                "Bob Smith profile",
                "team",
                &[("entityRef", "person:bob_smith".into())],
            ),
            mem(
                "m-company",
                "Acme company profile",
                "team",
                &[("entityRef", "company:acme".into())],
            ),
        ];
        let view = crate::core::graph::store::build_view(
            &files,
            Some(&aliases),
            &crate::core::vocab::FIXTURE,
        );

        assert_eq!(
            resolve_principal_entity_id(&view, "Entity:person:Alice", Some(&aliases)),
            Some("entity:person:alice".to_owned())
        );
        assert_eq!(
            resolve_principal_entity_id(&view, "alice", Some(&aliases)),
            Some("entity:person:alice".to_owned())
        );
        assert_eq!(
            resolve_principal_entity_id(&view, "person:ali", Some(&aliases)),
            Some("entity:person:alice".to_owned())
        );
        assert_eq!(
            resolve_principal_entity_id(&view, "bob", Some(&aliases)),
            Some("entity:person:bob_smith".to_owned())
        );
        assert_eq!(
            resolve_principal_entity_id(&view, "person:acme", Some(&aliases)),
            None
        );
    }

    #[test]
    fn a_folder_path_matches_the_project_name_but_not_another_path() {
        assert!(workspace_matches("shop", "/users/ana/repos/shop"));
        assert!(workspace_matches("/users/ana/repos/shop/", "shop"));
        assert!(workspace_matches("shop", "c:\\code\\shop"));
        assert!(!workspace_matches("shop", "/users/ana/repos/billing"));
        assert!(!workspace_matches("/work/acme/api", "/work/globex/api"));
    }

    #[test]
    fn openclaw_workspaces_disable_suffix_matching_and_group_blocks_globals() {
        assert!(!workspace_matches(
            "openclaw:group:slack:eng-private",
            "openclaw:group:slack:eng"
        ));
        assert!(!workspace_matches(
            "openclaw:dm:main-personal",
            "openclaw:dm:main"
        ));
        assert!(workspace_matches(
            "openclaw:group:slack:eng",
            "openclaw:group:slack:eng"
        ));
        assert!(workspace_matches("superaligned-website", "superaligned"));

        let files = vec![
            mem(
                "dm-mem",
                "alice DM secret",
                "team",
                &[
                    ("entityRef", "person:alice".into()),
                    ("workspace", "openclaw:dm:main".into()),
                ],
            ),
            mem(
                "global-person",
                "alice global preference",
                "team",
                &[
                    ("category", "preference".into()),
                    ("entityRef", "person:alice".into()),
                ],
            ),
            mem(
                "global-empty-ws",
                "global principle",
                "team",
                &[("category", "principle".into()), ("workspace", "".into())],
            ),
            mem(
                "group-mem",
                "group chat note",
                "team",
                &[("workspace", "openclaw:group:whatsapp:999".into())],
            ),
            mem(
                "group-other",
                "other group note",
                "team",
                &[("workspace", "openclaw:group:whatsapp:999-private".into())],
            ),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let scope = ScopeIndex::from_corpus(&source, "team", None, None);

        assert!(!workspace_admits(
            &files[0],
            "openclaw:group:whatsapp:999",
            &scope,
            None
        ));
        assert!(!workspace_admits(
            &files[1],
            "openclaw:group:whatsapp:999",
            &scope,
            None
        ));
        assert!(!workspace_admits_vector(
            &files[1],
            "openclaw:group:whatsapp:999",
            &scope,
            None
        ));
        assert!(!workspace_admits(
            &files[2],
            "openclaw:group:whatsapp:999",
            &scope,
            None
        ));
        assert!(workspace_admits(
            &files[3],
            "openclaw:group:whatsapp:999",
            &scope,
            None
        ));
        assert!(!workspace_admits(
            &files[4],
            "openclaw:group:whatsapp:999",
            &scope,
            None
        ));
        assert!(workspace_admits(&files[1], "superaligned", &scope, None));
    }

    #[test]
    fn workspace_admits_user_level_kinds_and_project_decisions_across_workspaces() {
        let scratch = |id: &str, category: &str, extra: &[(&str, Value)]| {
            let mut over = vec![
                ("category", Value::from(category)),
                ("workspace", Value::from("scratch")),
            ];
            over.extend(extra.iter().cloned());
            mem(id, id, "team", &over)
        };
        let files = vec![
            scratch("pref", "preference", &[]),
            scratch("corr", "correction", &[]),
            scratch("prin", "principle", &[]),
            scratch("user-scope", "fact", &[("scope", "user".into())]),
            scratch(
                "decision",
                "decision",
                &[("entityRef", "project:superaligned".into())],
            ),
            scratch("fact", "fact", &[]),
            scratch(
                "fact-about-project",
                "fact",
                &[("entityRef", "project:superaligned".into())],
            ),
            scratch("decision-no-entity", "decision", &[]),
            mem(
                "group-pref",
                "group-pref",
                "team",
                &[
                    ("category", "preference".into()),
                    ("workspace", "openclaw:group:slack:eng".into()),
                ],
            ),
            scratch(
                "pref-about-orbit",
                "preference",
                &[("entityRef", "project:orbit".into())],
            ),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let scope = ScopeIndex::from_corpus(&source, "team", None, None);
        let admits = |i: usize, ws: &str| {
            let lexical = workspace_admits(&files[i], ws, &scope, None);
            assert_eq!(
                lexical,
                workspace_admits_vector(&files[i], ws, &scope, None),
                "{} in {ws}",
                files[i].frontmatter.id().unwrap_or_default()
            );
            lexical
        };

        for i in 0..4 {
            assert!(admits(i, "superaligned"));
            assert!(admits(i, "other"));
            assert!(!admits(i, "openclaw:group:slack:eng"));
        }
        assert!(admits(4, "superaligned"));
        assert!(!admits(4, "other"));
        assert!(!admits(4, "scratch"));
        assert!(!admits(5, "superaligned"));
        assert!(admits(5, "scratch"));
        assert!(!admits(6, "superaligned"));
        assert!(!admits(7, "superaligned"));
        assert!(!admits(8, "superaligned"));
        assert!(admits(8, "openclaw:group:slack:eng"));
        assert!(!admits(9, "superaligned"));
        assert!(admits(9, "orbit"));
    }

    #[test]
    fn semantic_only_match_above_min_cosine_survives_default_min_relevance() {
        let files = vec![
            mem(
                "paddle",
                "We use Paddle as our Merchant of Record for SaaS checkout.",
                "team",
                &[],
            ),
            mem(
                "unrelated",
                "Weekly standup notes about frontend CSS spacing.",
                "team",
                &[],
            ),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            scope_index: None,
        };
        let req = RankRequest {
            prompt: "who handles our billing, subscriptions, and VAT compliance?".to_owned(),
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let seeded = SeedOutcome {
            lexical: Vec::new(),
            vector: vec![
                VectorHit {
                    id: "paddle".to_owned(),
                    cosine: 0.531,
                },
                VectorHit {
                    id: "unrelated".to_owned(),
                    cosine: 0.302,
                },
            ],
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: 0.48,
            vector_used: true,
            vector_degraded: false,
            dropped: Vec::new(),
            as_of_ms: JUL_MS,
        };
        let got = rank_seeded(&deps, &req, seeded);
        assert_eq!(ids(&got.picked), ["paddle"]);
        assert!(
            got.dropped
                .iter()
                .any(|d| d.id == "unrelated" && d.reason == "below_similarity_threshold")
        );
    }

    #[test]
    fn hybrid_with_no_passing_vector_hits_keeps_bm25_order() {
        let files = vec![
            mem("deploy", "Deploys run on Fly machines in fra.", "team", &[]),
            mem("fly", "Fly volumes are snapshotted daily.", "team", &[]),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            scope_index: None,
        };
        let req = RankRequest {
            prompt: "where do deploys run on fly".to_owned(),
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let lexical = vec![
            SearchHit::with_relevance("deploy", 3.0, 0.5),
            SearchHit::with_relevance("fly", 2.0, 0.95),
        ];
        let seeded = |vector_used: bool| SeedOutcome {
            lexical: lexical.clone(),
            vector: vec![VectorHit {
                id: "fly".to_owned(),
                cosine: 0.1,
            }],
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: if vector_used { 0.48 } else { 0.0 },
            vector_used,
            vector_degraded: false,
            dropped: Vec::new(),
            as_of_ms: JUL_MS,
        };
        let bm25 = rank_seeded(&deps, &req, seeded(false));
        let hybrid = rank_seeded(&deps, &req, seeded(true));
        assert_eq!(ids(&hybrid.picked), ids(&bm25.picked));
        assert_eq!(ids(&bm25.picked).first().copied(), Some("deploy"));
    }

    #[test]
    fn ranking_stops_at_the_first_relevance_drop_but_keeps_a_plateau() {
        let files: Vec<MemoryFile> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|id| mem(id, &format!("staging port note {id}"), "team", &[]))
            .collect();
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            scope_index: None,
        };
        let req = RankRequest {
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let seeded = |scores: &[(&str, f64)]| SeedOutcome {
            lexical: scores
                .iter()
                .map(|(id, s)| SearchHit::with_relevance(*id, *s, 1.0))
                .collect(),
            vector: Vec::new(),
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: 0.0,
            vector_used: false,
            vector_degraded: false,
            dropped: Vec::new(),
            as_of_ms: JUL_MS,
        };
        let narrow = [("a", 10.0), ("b", 3.0), ("c", 2.9), ("d", 2.8)];
        let got = rank_seeded(&deps, &req, seeded(&narrow));
        assert_eq!(ids(&got.ranked), ["a"]);
        assert!(
            ["b", "c", "d"].iter().all(|id| got
                .dropped
                .iter()
                .any(|d| d.id == *id && d.reason == "below_relevance_threshold")),
            "{:?}",
            got.dropped
        );

        let broad = [("a", 10.0), ("b", 9.0), ("c", 7.5), ("d", 6.0), ("e", 4.5)];
        let got = rank_seeded(&deps, &req, seeded(&broad));
        assert_eq!(ids(&got.ranked), ["a", "b", "c", "d", "e"]);

        let off = RankRequest {
            min_relevance: 0.0,
            ..req
        };
        let got = rank_seeded(&deps, &off, seeded(&narrow));
        assert_eq!(ids(&got.ranked), ["a", "b", "c", "d"]);
    }

    #[test]
    fn cross_lingual_strong_semantic_outranks_weak_lexical_hits() {
        let files = vec![
            mem(
                "paddle",
                "We use Paddle as our Merchant of Record for SaaS checkout.",
                "team",
                &[],
            ),
            mem("ph1", "Product Heroes nostro evento a Milano.", "team", &[]),
            mem("ph2", "Product Heroes posto riservato.", "team", &[]),
            mem("ph3", "Product Heroes nostro gruppo.", "team", &[]),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            scope_index: None,
        };
        let lexical = vec![
            SearchHit::with_relevance("ph1", 3.2, 0.24),
            SearchHit::with_relevance("ph2", 2.9, 0.22),
            SearchHit::with_relevance("ph3", 2.7, 0.20),
        ];
        let vector = vec![
            VectorHit {
                id: "paddle".to_owned(),
                cosine: 0.531,
            },
            VectorHit {
                id: "ph1".to_owned(),
                cosine: 0.302,
            },
            VectorHit {
                id: "ph2".to_owned(),
                cosine: 0.298,
            },
            VectorHit {
                id: "ph3".to_owned(),
                cosine: 0.291,
            },
        ];
        let mut lexical_cosines = HashMap::new();
        lexical_cosines.insert("ph1".to_owned(), 0.302);
        lexical_cosines.insert("ph2".to_owned(), 0.298);
        lexical_cosines.insert("ph3".to_owned(), 0.291);

        let default_req = RankRequest {
            prompt: "chi vende il nostro abbonamento e versa l'IVA al posto nostro".to_owned(),
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let default_got = rank_seeded(
            &deps,
            &default_req,
            SeedOutcome {
                lexical: lexical.clone(),
                vector: vector.clone(),
                lexical_cosines: lexical_cosines.clone(),
                entity_vector: Vec::new(),
                min_cosine: 0.48,
                vector_used: true,
                vector_degraded: false,
                dropped: Vec::new(),
                as_of_ms: JUL_MS,
            },
        );
        assert_eq!(ids(&default_got.picked), ["paddle"]);

        let zero_req = RankRequest {
            min_relevance: 0.0,
            ..default_req
        };
        let zero_got = rank_seeded(
            &deps,
            &zero_req,
            SeedOutcome {
                lexical,
                vector,
                lexical_cosines,
                entity_vector: Vec::new(),
                min_cosine: 0.0,
                vector_used: true,
                vector_degraded: false,
                dropped: Vec::new(),
                as_of_ms: JUL_MS,
            },
        );
        assert_eq!(ids(&zero_got.picked).first().copied(), Some("paddle"));
    }

    #[test]
    fn negative_query_below_min_cosine_returns_empty_at_default_min_relevance() {
        let files = vec![
            mem("a", "Production services run on Fly.io.", "team", &[]),
            mem("b", "Postgres schema version 14.", "team", &[]),
        ];
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            scope_index: None,
        };
        let req = RankRequest {
            prompt: "the doctor said my knee hurts when squatting".to_owned(),
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let seeded = SeedOutcome {
            lexical: Vec::new(),
            vector: vec![
                VectorHit {
                    id: "a".to_owned(),
                    cosine: 0.302,
                },
                VectorHit {
                    id: "b".to_owned(),
                    cosine: 0.215,
                },
            ],
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: 0.48,
            vector_used: true,
            vector_degraded: false,
            dropped: Vec::new(),
            as_of_ms: JUL_MS,
        };
        let got = rank_seeded(&deps, &req, seeded);
        assert!(got.picked.is_empty());
        assert!(
            got.dropped
                .iter()
                .all(|d| d.reason == "below_similarity_threshold")
        );
    }

    fn vec_hit(id: &str, cosine: f64) -> VectorHit {
        VectorHit {
            id: id.to_owned(),
            cosine,
        }
    }

    #[test]
    fn vector_path_keeps_strong_seeds_and_cuts_the_near_floor_tail() {
        let names = ["strong", "t1", "t2", "t3", "t4", "p1", "p2", "p3", "p4"];
        let files: Vec<MemoryFile> = names
            .iter()
            .map(|id| mem(id, &format!("rust toolchain note {id}"), "team", &[]))
            .collect();
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let mut search = LocalSearchBackend::new(&source);
        let deps = RankDeps {
            source: &source,
            search: &mut search,
            now_ms: JUL_MS,
            graph: None,
            aliases: None,
            scope_index: None,
        };
        let req = RankRequest {
            prompt: "which rust toolchain does superaligned pin".to_owned(),
            min_relevance: DEFAULT_MIN_RELEVANCE,
            ..request(weights())
        };
        let seeded = |lexical: Vec<SearchHit>, vector: Vec<VectorHit>| SeedOutcome {
            lexical,
            vector,
            lexical_cosines: HashMap::new(),
            entity_vector: Vec::new(),
            min_cosine: 0.48,
            vector_used: true,
            vector_degraded: false,
            dropped: Vec::new(),
            as_of_ms: JUL_MS,
        };
        let narrow = vec![
            vec_hit("strong", 0.70),
            vec_hit("t1", 0.52),
            vec_hit("t2", 0.51),
            vec_hit("t3", 0.50),
            vec_hit("t4", 0.49),
        ];
        let tail_cut = |got: &Ranking| {
            ["t1", "t2", "t3", "t4"].iter().all(|id| {
                got.dropped
                    .iter()
                    .any(|d| d.id == *id && d.reason == "below_relevance_threshold")
            })
        };

        let got = rank_seeded(&deps, &req, seeded(Vec::new(), narrow.clone()));
        assert_eq!(ids(&got.ranked), ["strong"]);
        assert!(tail_cut(&got), "{:?}", got.dropped);

        let lexical = vec![SearchHit::with_relevance("strong", 4.0, 0.9)];
        let got = rank_seeded(&deps, &req, seeded(lexical, narrow.clone()));
        assert_eq!(ids(&got.ranked), ["strong"]);
        assert!(tail_cut(&got), "{:?}", got.dropped);

        let plateau = vec![
            vec_hit("p1", 0.62),
            vec_hit("p2", 0.61),
            vec_hit("p3", 0.60),
            vec_hit("p4", 0.59),
        ];
        let got = rank_seeded(&deps, &req, seeded(Vec::new(), plateau));
        let mut kept = ids(&got.ranked);
        kept.sort_unstable();
        assert_eq!(kept, ["p1", "p2", "p3", "p4"]);

        let off = RankRequest {
            min_relevance: 0.0,
            ..req
        };
        let got = rank_seeded(&deps, &off, seeded(Vec::new(), narrow));
        assert_eq!(ids(&got.ranked).len(), 5);
        assert!(
            got.dropped
                .iter()
                .all(|d| d.reason != "below_relevance_threshold")
        );
    }

    #[test]
    fn semantic_entity_seeds_cut_the_near_floor_tail_only_when_enforced() {
        let files: Vec<MemoryFile> = ["strong", "weak"]
            .iter()
            .map(|name| {
                mem(
                    &format!("m-{name}"),
                    &format!("note about {name}"),
                    "team",
                    &[("entityRef", format!("service:{name}").into())],
                )
            })
            .collect();
        let graph = crate::core::graph::store::build_view(&files, None, &crate::memory::FIXTURE);
        let mut source = MapSource::new();
        for f in &files {
            source.push(f.clone());
        }
        let scope = ScopeIndex::from_corpus(&source, "team", Some(&graph), None);
        let hits = vec![
            EntityVectorHit {
                node_id: "n1".to_owned(),
                kind: "service".to_owned(),
                label: "strong".to_owned(),
                cosine: 0.72,
            },
            EntityVectorHit {
                node_id: "n2".to_owned(),
                kind: "service".to_owned(),
                label: "weak".to_owned(),
                cosine: 0.49,
            },
        ];
        let seeds = |cut_tail: bool| {
            semantic_entity_seeds(
                &graph, &hits, None, &scope, None, false, 0.48, cut_tail, JUL_MS,
            )
            .into_iter()
            .map(|h| h.id)
            .collect::<Vec<_>>()
        };
        assert_eq!(seeds(true), ["entity:service:strong"]);
        assert_eq!(
            seeds(false),
            ["entity:service:strong", "entity:service:weak"]
        );
    }

    #[test]
    fn org_scoped_operational_fact_crosses_non_group_workspaces() {
        let fact = mem(
            "m-console-token",
            "Console API token lives in 1Password vault Superaligned Team item xyz.",
            "scratch",
            &[("category", "fact".into()), ("scope", "org".into())],
        );
        let mut source = MapSource::new();
        source.push(fact.clone());
        let scope = ScopeIndex::from_corpus(&source, "superaligned-platform", None, None);
        assert!(workspace_admits(
            &fact,
            "superaligned-platform",
            &scope,
            None
        ));
        assert!(workspace_admits_vector(
            &fact,
            "superaligned-platform",
            &scope,
            None
        ));
        assert!(!workspace_admits(&fact, "openclaw:group:ops", &scope, None));
        assert!(!workspace_admits_vector(
            &fact,
            "openclaw:group:ops",
            &scope,
            None
        ));
    }
}
