use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::core::access::{Permit, Read, Write};
use crate::core::content_hash::sha256_hex;
use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{CompositeSchema, FoldOp, SignalSpec, synthesize_composite_signals};
use crate::core::rank::canonical_workspace;
use crate::core::search::bm25::query_terms;
use crate::core::temporal::{iso_instant, parse_instant};
use crate::memory::ctxpack::estimate_tokens;
use crate::service::fault::Fault;
use crate::store::port::{
    InjectionQuality, SessionInjectionQuality, StorageLike, StoreError, percentile_disc,
};

use super::MemoryService;
use super::events::EmitEventRequest;

pub(crate) const MAX_PLAYBOOK_STEPS: usize = 16;
const MAX_DELETE_PLAYBOOK_STEPS: usize = 256;
pub(crate) const RECALL_EVENTS_RETENTION_DAYS: f64 = 90.0;
const MS_PER_DAY: f64 = 86_400_000.0;
const DEFAULT_PLAYBOOK_LIMIT: usize = 100;
const MAX_PLAYBOOK_LIMIT: usize = 200;
const DEFAULT_REUSE_DAYS: usize = 7;
const MAX_REUSE_DAYS: usize = 90;
const DEFAULT_REUSE_LIMIT: usize = 25;
const MAX_REUSE_LIMIT: usize = 100;
const RETRACTION_CANDIDATE_MIN_MISLEADING: i64 = 3;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_DUPLICATE_THRESHOLD: f64 = 0.5;

const STANDARD_ROOT_PROPS: [&str; 10] = [
    "agents",
    "name",
    "intent",
    "workspace",
    "lifecycle",
    "stale_reason",
    "last_verified_at",
    "success_count",
    "failure_count",
    "last_agent",
];

const STANDARD_STEP_PROPS: [&str; 5] = ["title", "action", "verify", "on_failure", "order"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaybookListQuery {
    pub workspace: Option<String>,
    pub lifecycle: Option<String>,
    pub q: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookGuardInput {
    pub content: Option<String>,
    pub recovery: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookReportRequest {
    pub outcome: String,
    pub agent: Option<String>,
    #[serde(default)]
    pub session_key: Option<String>,
    pub failed_step_id: Option<String>,
    pub note: Option<String>,
    pub guard: Option<PlaybookGuardInput>,
    #[serde(default)]
    pub mark_stale: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookSchemaView {
    pub root_types: Vec<String>,
    pub item_types: Vec<String>,
    pub entry_edges: Vec<String>,
    pub sequence_edges: Vec<String>,
    pub guard_edges: Vec<String>,
    pub dependency_edges: Vec<String>,
    pub recovery_edges: Vec<String>,
}

impl From<&CompositeSchema> for PlaybookSchemaView {
    fn from(spec: &CompositeSchema) -> Self {
        Self {
            root_types: spec.root_types.clone(),
            item_types: spec.item_types.clone(),
            entry_edges: spec.entry_edges.clone(),
            sequence_edges: spec.sequence_edges.clone(),
            guard_edges: spec.guard_edges.clone(),
            dependency_edges: spec.dependency_edges.clone(),
            recovery_edges: spec.recovery_edges.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybooksSummary {
    pub total: usize,
    pub active: usize,
    pub stale: usize,
    pub dormant: usize,
    pub total_runs: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookDependencyView {
    pub id: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookGuardView {
    pub id: String,
    pub content: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookStepView {
    pub id: String,
    pub node_type: String,
    pub order: i64,
    pub title: String,
    pub action: String,
    pub verify: Option<String>,
    pub on_failure: Option<String>,
    pub guards: Vec<PlaybookGuardView>,
    pub dependencies: Vec<PlaybookDependencyView>,
    pub custom_properties: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookView {
    pub id: String,
    pub node_type: String,
    pub name: String,
    pub intent: Option<String>,
    pub workspace: Option<String>,
    pub lifecycle: String,
    pub stale_reason: Option<String>,
    pub last_verified_at: Option<String>,
    pub last_agent: Option<String>,
    pub success_count: i64,
    pub failure_count: i64,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub agents: Vec<String>,
    #[serde(default)]
    pub guards: Vec<PlaybookGuardView>,
    pub dependencies: Vec<PlaybookDependencyView>,
    pub steps: Vec<PlaybookStepView>,
    pub custom_properties: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybooksResponse {
    pub graph: String,
    pub enabled: bool,
    pub schema: Option<PlaybookSchemaView>,
    pub summary: PlaybooksSummary,
    pub playbooks: Vec<PlaybookView>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybookDuplicatesQuery {
    pub threshold: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookDuplicateMember {
    pub id: String,
    pub name: String,
    pub intent: Option<String>,
    pub workspace: Option<String>,
    pub lifecycle: String,
    pub success_count: i64,
    pub failure_count: i64,
    pub step_count: usize,
    pub created_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookDuplicateGroup {
    pub score: f64,
    pub keep_id: String,
    pub playbooks: Vec<PlaybookDuplicateMember>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybookDuplicatesResponse {
    pub graph: String,
    pub enabled: bool,
    pub threshold: f64,
    pub groups: Vec<PlaybookDuplicateGroup>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReuseQuery {
    pub days: Option<usize>,
    pub workspace: Option<String>,
    pub limit: Option<usize>,
    pub skip_quality: bool,
    pub skip_flows: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReuseTotalsView {
    pub recalls: usize,
    pub memories_delivered: usize,
    pub unique_memories_recalled: usize,
    pub cross_harness_reuses: usize,
    pub playbook_recalls: usize,
    pub active_playbooks: usize,
    pub stale_playbooks: usize,
    #[serde(default)]
    pub injections: usize,
    #[serde(default)]
    pub memories_injected: usize,
    #[serde(default)]
    pub playbooks_injected: usize,
    #[serde(default)]
    pub curated_injected: usize,
    #[serde(default)]
    pub in_session_repeat_rate: f64,
    #[serde(default)]
    pub tokens_injected_p50: usize,
    #[serde(default)]
    pub tokens_injected_p95: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_ms_p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recall_ms_p95: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentReuseView {
    pub agent: String,
    pub recalls: usize,
    pub memories_delivered: usize,
    pub playbook_recalls: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrossHarnessFlowView {
    pub from_agent: String,
    pub to_agent: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyReuseView {
    pub date: String,
    pub recalls: usize,
    pub cross_harness_reuses: usize,
    pub playbook_recalls: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentTransferView {
    pub at: String,
    pub memory_id: String,
    pub label: String,
    pub node_type: String,
    pub workspace: Option<String>,
    pub from_agent: String,
    pub to_agent: String,
    pub actor: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessInjectionQualityView {
    pub agent: String,
    #[serde(flatten)]
    pub quality: InjectionQuality,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInjectionQualityView {
    pub session_key: String,
    pub agent: String,
    #[serde(flatten)]
    pub quality: InjectionQuality,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InjectionQualityView {
    pub totals: InjectionQuality,
    pub by_harness: Vec<HarnessInjectionQualityView>,
    pub by_session: Vec<SessionInjectionQualityView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetractionCandidateView {
    pub id: String,
    pub content_preview: String,
    pub delivered: i64,
    pub judged: i64,
    pub used: i64,
    pub misleading: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReuseResponse {
    pub graph: String,
    pub window_days: usize,
    pub totals: ReuseTotalsView,
    pub by_agent: Vec<AgentReuseView>,
    pub cross_harness_flows: Vec<CrossHarnessFlowView>,
    pub daily: Vec<DailyReuseView>,
    pub recent_transfers: Vec<RecentTransferView>,
    #[serde(default)]
    pub injection_quality: InjectionQualityView,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retraction_candidates: Vec<RetractionCandidateView>,
}

pub(crate) struct LoadedStepChains {
    pub chains_by_root: HashMap<String, Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct IndexedPlaybook {
    pub root: Node,
    pub name: String,
    pub name_lower: String,
    pub intent: Option<String>,
    pub workspace: Option<String>,
    pub lifecycle: String,
    pub stale_reason: Option<String>,
    pub last_verified_at: Option<String>,
    pub last_agent: Option<String>,
    pub success_count: i64,
    pub failure_count: i64,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub base_agents: Vec<String>,
    pub guards: Vec<PlaybookGuardView>,
    pub dependencies: Vec<PlaybookDependencyView>,
    pub steps: Vec<PlaybookStepView>,
    pub has_unseen_steps: bool,
    pub custom_properties: Map<String, Value>,
    pub header_terms: HashSet<String>,
    pub step_terms: HashSet<String>,
    pub workspace_terms: HashSet<String>,
    pub rendered_block: String,
    pub rendered_chars: usize,
    pub rendered_tokens: usize,
}

#[derive(Clone, Debug)]
pub struct CompositeIndex {
    pub spec: CompositeSchema,
    pub playbooks: Vec<IndexedPlaybook>,
    pub by_id: HashMap<String, usize>,
    pub doc_freq: HashMap<String, usize>,
    pub active_doc_count: usize,
    pub approx_bytes: u64,
}

pub(crate) fn is_playbook_noise(term: &str) -> bool {
    matches!(
        term,
        "without"
            | "add"
            | "run"
            | "running"
            | "test"
            | "tests"
            | "testing"
            | "unit"
            | "setup"
            | "fix"
            | "fixing"
            | "check"
            | "checking"
            | "create"
            | "creating"
            | "update"
            | "updating"
            | "get"
            | "set"
            | "setting"
            | "make"
            | "making"
            | "help"
            | "slow"
            | "debug"
            | "debugging"
            | "table"
            | "query"
            | "queries"
            | "error"
            | "errors"
            | "local"
            | "locally"
            | "new"
            | "old"
            | "file"
            | "files"
            | "code"
            | "app"
            | "work"
            | "working"
            | "issue"
            | "issues"
            | "problem"
            | "change"
            | "changes"
            | "show"
            | "list"
            | "find"
            | "read"
            | "write"
            | "step"
            | "steps"
            | "safely"
            | "cleanly"
    )
}

pub(crate) fn playbook_domain_terms(text: &str) -> HashSet<String> {
    query_terms(text)
        .into_iter()
        .filter(|t| !is_playbook_noise(t))
        .collect()
}

fn collect_playbook_domain_terms(texts: &[Option<&str>]) -> HashSet<String> {
    let mut out = HashSet::new();
    for text in texts.iter().flatten() {
        for term in query_terms(text) {
            if !is_playbook_noise(&term) {
                out.insert(term);
            }
        }
    }
    out
}

fn collect_active_guards_with_ids(
    spec: &CompositeSchema,
    edges: &[Edge],
    targets: &HashMap<String, (Node, bool)>,
) -> Vec<(String, String)> {
    let mut guards = Vec::new();
    for edge in edges {
        if !spec.is_guard_edge(&edge.kind) {
            continue;
        }
        if let Some((node, row_closed)) = targets.get(&edge.to)
            && !is_node_closed(node, *row_closed)
        {
            guards.push((node.id.clone(), node_guard_content(node)));
        }
    }
    guards.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    guards.dedup_by(|a, b| a.0 == b.0);
    guards
}

struct RenderBlockArgs<'a> {
    spec: &'a CompositeSchema,
    root: &'a Node,
    name: &'a str,
    intent: Option<&'a str>,
    workspace: Option<&'a str>,
    lifecycle: &'a str,
    stale_reason: Option<&'a str>,
    success_count: i64,
    chain: &'a [String],
    step_nodes: &'a HashMap<String, Node>,
    edges_by_src: &'a HashMap<String, Vec<Edge>>,
    targets: &'a HashMap<String, (Node, bool)>,
}

pub(crate) fn format_prop_inline(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

pub(crate) fn format_custom_pairs(props: &Map<String, Value>) -> Vec<String> {
    let mut keys: Vec<&str> = props.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys.into_iter()
        .filter_map(|k| {
            props
                .get(k)
                .and_then(format_prop_inline)
                .map(|v| format!("{k}={v}"))
        })
        .collect()
}

pub(crate) fn node_recovery_text(node: &Node) -> String {
    if let Some(content) = node
        .content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return content.to_owned();
    }
    let title = prop_str(&node.properties, "title").or_else(|| prop_str(&node.properties, "name"));
    let action = prop_str(&node.properties, "action");
    match (title, action) {
        (Some(t), Some(a)) if !t.eq_ignore_ascii_case(&a) => format!("{t}: {a}"),
        (_, Some(a)) => a,
        (Some(t), None) => t,
        (None, None) => node_guard_content(node),
    }
}

fn render_indexed_block(args: &RenderBlockArgs<'_>) -> String {
    let kind_upper = args.root.kind.to_ascii_uppercase();
    let status = if args.lifecycle == "stale" {
        "STALE".to_owned()
    } else if args.success_count > 0 {
        format!("VERIFIED {}×", args.success_count)
    } else {
        "ACTIVE".to_owned()
    };
    let ws_suffix = args
        .workspace
        .map(|ws| format!(" | workspace: {ws}"))
        .unwrap_or_default();
    let root_custom = custom_props(&args.root.properties, &STANDARD_ROOT_PROPS);
    let custom_pairs = format_custom_pairs(&root_custom);
    let custom_suffix = if custom_pairs.is_empty() {
        String::new()
    } else {
        format!(" | {}", custom_pairs.join(" | "))
    };

    let mut lines = Vec::new();
    lines.push(format!(
        "[{kind_upper}: {} | {status}{ws_suffix}{custom_suffix}]",
        args.name
    ));

    if args.lifecycle == "stale" {
        let reason = args.stale_reason.unwrap_or("Marked stale");
        lines.push(format!("⚠ {reason} — verify before running"));
    }

    if let Some(intent) = args.intent {
        lines.push(format!("Intent: {intent}"));
    }

    let mut root_guard_ids: HashSet<String> = HashSet::new();
    let mut root_guard_texts: HashSet<String> = HashSet::new();
    if let Some(root_edges) = args.edges_by_src.get(&args.root.id) {
        for (gid, gtext) in collect_active_guards_with_ids(args.spec, root_edges, args.targets) {
            root_guard_ids.insert(gid);
            if root_guard_texts.insert(gtext.clone()) {
                lines.push(format!("   guard: {gtext}"));
            }
        }
    }

    for (idx, step_id) in args.chain.iter().enumerate() {
        let Some(step) = args.step_nodes.get(step_id) else {
            continue;
        };
        let title = prop_str(&step.properties, "title").unwrap_or_else(|| node_label(step));
        let action = prop_str(&step.properties, "action").unwrap_or_default();
        let num = idx + 1;
        if action.is_empty() {
            lines.push(format!("{num}. {title}"));
        } else {
            lines.push(format!("{num}. {title}: {action}"));
        }
        if let Some(verify) = prop_str(&step.properties, "verify") {
            lines.push(format!("   verify: {verify}"));
        }
        let step_custom = custom_props(&step.properties, &STANDARD_STEP_PROPS);
        let step_custom_pairs = format_custom_pairs(&step_custom);
        if !step_custom_pairs.is_empty() {
            lines.push(format!("   {}", step_custom_pairs.join(", ")));
        }
        let step_edges = args.edges_by_src.get(step_id);
        let mut recovery_from_edge: Option<String> = None;
        if let Some(edges) = step_edges {
            let mut step_guard_texts: HashSet<String> = HashSet::new();
            for (gid, gtext) in collect_active_guards_with_ids(args.spec, edges, args.targets) {
                if root_guard_ids.contains(&gid) || root_guard_texts.contains(&gtext) {
                    continue;
                }
                if step_guard_texts.insert(gtext.clone()) {
                    lines.push(format!("   guard: {gtext}"));
                }
            }
            for edge in edges {
                if args.spec.is_recovery_edge(&edge.kind)
                    && recovery_from_edge.is_none()
                    && let Some((target_node, closed)) = args.targets.get(&edge.to)
                    && !is_node_closed(target_node, *closed)
                {
                    recovery_from_edge = Some(node_recovery_text(target_node));
                }
            }
        }
        if let Some(on_failure) = prop_str(&step.properties, "on_failure").or(recovery_from_edge) {
            lines.push(format!("   on_failure: {on_failure}"));
        }
    }

    lines.join("\n")
}

impl CompositeIndex {
    pub async fn build<S: StorageLike>(
        storage: &S,
        spec: &CompositeSchema,
    ) -> Result<Self, StoreError> {
        let all_roots = storage.nodes_by_types(&spec.root_types).await?;
        if all_roots.is_empty() {
            return Ok(Self {
                spec: spec.clone(),
                playbooks: Vec::new(),
                by_id: HashMap::new(),
                doc_freq: HashMap::new(),
                active_doc_count: 0,
                approx_bytes: 0,
            });
        }

        let root_ids: Vec<String> = all_roots.iter().map(|n| n.id.clone()).collect();
        let chain_edges = if spec.entry_edges.is_empty() {
            Vec::new()
        } else {
            storage
                .composite_step_edges(
                    &root_ids,
                    &spec.entry_edges,
                    &spec.sequence_edges,
                    MAX_PLAYBOOK_STEPS,
                )
                .await?
        };

        let root_id_set: HashSet<&str> = root_ids.iter().map(String::as_str).collect();
        let mut entry_by_root: HashMap<String, Vec<Edge>> = HashMap::new();
        let mut sequence_edges_by_src: HashMap<String, Vec<Edge>> = HashMap::new();
        let mut discovered_steps: BTreeSet<String> = BTreeSet::new();
        for edge in chain_edges {
            let is_entry =
                spec.is_entry_edge(&edge.kind) && root_id_set.contains(edge.from.as_str());
            let is_seq = spec.is_sequence_edge(&edge.kind);
            if is_entry {
                discovered_steps.insert(edge.to.clone());
                entry_by_root
                    .entry(edge.from.clone())
                    .or_default()
                    .push(edge.clone());
            }
            if is_seq {
                discovered_steps.insert(edge.to.clone());
                sequence_edges_by_src
                    .entry(edge.from.clone())
                    .or_default()
                    .push(edge);
            }
        }

        let step_ids_vec: Vec<String> = discovered_steps.iter().cloned().collect();
        let mut aux_srcs: BTreeSet<String> = root_ids.iter().cloned().collect();
        for sid in &step_ids_vec {
            aux_srcs.insert(sid.clone());
        }
        let aux_srcs_vec: Vec<String> = aux_srcs.into_iter().collect();
        let aux_types = aux_edge_types(spec);

        let (step_nodes_vec, aux_edges) =
            tokio::try_join!(storage.nodes_by_ids(&step_ids_vec), async {
                if aux_types.is_empty() {
                    Ok(Vec::new())
                } else {
                    storage.edges_from_types(&aux_srcs_vec, &aux_types).await
                }
            })?;

        let step_nodes: HashMap<String, Node> = step_nodes_vec
            .into_iter()
            .map(|n| (n.id.clone(), n))
            .collect();

        let target_ids: Vec<String> = aux_edges
            .iter()
            .map(|e| e.to.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let targets: HashMap<String, (Node, bool)> = if target_ids.is_empty() {
            HashMap::new()
        } else {
            storage
                .latest_nodes_by_ids(&target_ids)
                .await?
                .into_iter()
                .map(|(n, closed)| (n.id.clone(), (n, closed)))
                .collect()
        };

        let mut edges_by_src: HashMap<String, Vec<Edge>> = HashMap::new();
        for edge in aux_edges {
            edges_by_src
                .entry(edge.from.clone())
                .or_default()
                .push(edge);
        }

        let mut playbooks = Vec::with_capacity(all_roots.len());
        let mut by_id = HashMap::with_capacity(all_roots.len());
        let mut doc_freq: HashMap<String, usize> = HashMap::new();
        let mut active_doc_count = 0usize;
        let mut approx_bytes = 0u64;

        for root in all_roots {
            let mut chain: Vec<String> = Vec::new();
            let mut branches = false;
            let mut visited: HashSet<String> = HashSet::new();
            let mut entries = entry_by_root.remove(&root.id).unwrap_or_default();
            entries.sort_by(|a, b| {
                step_sort_key(step_nodes.get(&a.to), a)
                    .cmp(&step_sort_key(step_nodes.get(&b.to), b))
            });
            for entry in entries {
                if chain.len() >= MAX_PLAYBOOK_STEPS {
                    break;
                }
                let mut cur = entry.to;
                while chain.len() < MAX_PLAYBOOK_STEPS {
                    if !step_nodes.contains_key(&cur) || !visited.insert(cur.clone()) {
                        break;
                    }
                    chain.push(cur.clone());
                    let Some(next_edges) = sequence_edges_by_src.get(&cur) else {
                        break;
                    };
                    let mut candidates: Vec<&Edge> = next_edges
                        .iter()
                        .filter(|e| step_nodes.contains_key(&e.to) && !visited.contains(&e.to))
                        .collect();
                    if candidates.is_empty() {
                        break;
                    }
                    branches |= candidates.len() > 1;
                    candidates.sort_by(|a, b| {
                        step_sort_key(step_nodes.get(&a.to), a)
                            .cmp(&step_sort_key(step_nodes.get(&b.to), b))
                    });
                    cur = candidates[0].to.clone();
                }
            }
            if chain.is_empty() && !spec.entry_edges.is_empty() {
                continue;
            }

            let root_edges = edges_by_src.get(&root.id);
            let mut root_guards = Vec::new();
            let mut dependencies = Vec::new();
            if let Some(edges) = root_edges {
                for edge in edges {
                    if spec.is_guard_edge(&edge.kind) {
                        root_guards.push(guard_view(&edge.to, targets.get(&edge.to)));
                    } else if spec.is_dependency_edge(&edge.kind) {
                        dependencies.push(dependency_view(&edge.to, targets.get(&edge.to)));
                    }
                }
            }
            root_guards.sort_by(|a, b| a.id.cmp(&b.id));
            root_guards.dedup_by(|a, b| a.id == b.id);
            dependencies.sort_by(|a, b| a.id.cmp(&b.id));
            dependencies.dedup_by(|a, b| a.id == b.id);

            let mut steps = Vec::with_capacity(chain.len());
            let mut step_terms: HashSet<String> = HashSet::new();
            for (idx, step_id) in chain.iter().enumerate() {
                let Some(step_node) = step_nodes.get(step_id) else {
                    continue;
                };
                if let Some(title) = prop_str(&step_node.properties, "title") {
                    for term in playbook_domain_terms(&title) {
                        step_terms.insert(term);
                    }
                }
                if let Some(action) = prop_str(&step_node.properties, "action") {
                    for term in playbook_domain_terms(&action) {
                        step_terms.insert(term);
                    }
                }
                let step_edges = edges_by_src.get(step_id);
                let mut guards = Vec::new();
                let mut step_deps = Vec::new();
                let mut recovery_from_edge: Option<String> = None;
                if let Some(edges) = step_edges {
                    for edge in edges {
                        if spec.is_guard_edge(&edge.kind) {
                            guards.push(guard_view(&edge.to, targets.get(&edge.to)));
                        } else if spec.is_dependency_edge(&edge.kind) {
                            step_deps.push(dependency_view(&edge.to, targets.get(&edge.to)));
                        } else if spec.is_recovery_edge(&edge.kind) && recovery_from_edge.is_none()
                        {
                            recovery_from_edge = targets
                                .get(&edge.to)
                                .map(|(n, _)| node_recovery_text(n))
                                .or_else(|| Some(edge.to.clone()));
                        }
                    }
                }
                guards.sort_by(|a, b| a.id.cmp(&b.id));
                guards.dedup_by(|a, b| a.id == b.id);
                step_deps.sort_by(|a, b| a.id.cmp(&b.id));
                step_deps.dedup_by(|a, b| a.id == b.id);

                let fallback_order = i64::try_from(idx + 1).unwrap_or(i64::MAX);
                let order = step_node
                    .properties
                    .get("order")
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
                    })
                    .unwrap_or(fallback_order);
                let on_failure =
                    prop_str(&step_node.properties, "on_failure").or(recovery_from_edge);
                steps.push(PlaybookStepView {
                    id: step_node.id.clone(),
                    node_type: step_node.kind.clone(),
                    order,
                    title: prop_str(&step_node.properties, "title")
                        .unwrap_or_else(|| node_label(step_node)),
                    action: prop_str(&step_node.properties, "action").unwrap_or_default(),
                    verify: prop_str(&step_node.properties, "verify"),
                    on_failure,
                    guards,
                    dependencies: step_deps,
                    custom_properties: custom_props(&step_node.properties, &STANDARD_STEP_PROPS),
                });
            }

            let name = prop_str(&root.properties, "name").unwrap_or_else(|| node_label(&root));
            let name_lower = name.trim().to_ascii_lowercase();
            let intent = prop_str(&root.properties, "intent");
            let workspace = prop_str(&root.properties, "workspace");
            let lifecycle = playbook_lifecycle(&root);
            let stale_reason = prop_str(&root.properties, "stale_reason");
            let last_verified_at = prop_str(&root.properties, "last_verified_at");
            let last_agent = prop_str(&root.properties, "last_agent");
            let success_count = prop_i64(&root.properties, "success_count");
            let failure_count = prop_i64(&root.properties, "failure_count");
            let created_at = node_timestamp(&root, "created_at");
            let updated_at = node_timestamp(&root, "updated_at");

            let base_agents_set = node_agents(&root);

            let header_terms =
                collect_playbook_domain_terms(&[Some(name.as_str()), intent.as_deref()]);
            let workspace_terms: HashSet<String> = workspace
                .as_deref()
                .map(|ws| {
                    let mut set: HashSet<String> = query_terms(ws).into_iter().collect();
                    let norm = canonical_workspace(ws, None);
                    for tok in query_terms(&norm) {
                        set.insert(tok);
                    }
                    set
                })
                .unwrap_or_default();

            if lifecycle != "dormant" {
                active_doc_count += 1;
                let mut doc_terms: HashSet<&str> = HashSet::new();
                for t in &header_terms {
                    if !workspace_terms.contains(t) {
                        doc_terms.insert(t.as_str());
                    }
                }
                for t in &step_terms {
                    if !workspace_terms.contains(t) {
                        doc_terms.insert(t.as_str());
                    }
                }
                for t in doc_terms {
                    *doc_freq.entry(t.to_owned()).or_insert(0) += 1;
                }
            }

            let rendered_block = render_indexed_block(&RenderBlockArgs {
                spec,
                root: &root,
                name: &name,
                intent: intent.as_deref(),
                workspace: workspace.as_deref(),
                lifecycle: &lifecycle,
                stale_reason: stale_reason.as_deref(),
                success_count,
                chain: &chain,
                step_nodes: &step_nodes,
                edges_by_src: &edges_by_src,
                targets: &targets,
            });
            let rendered_chars = rendered_block.chars().count();
            let rendered_tokens = estimate_tokens(&rendered_block);
            let custom_properties = custom_props(&root.properties, &STANDARD_ROOT_PROPS);

            approx_bytes = approx_bytes
                .saturating_add(1024)
                .saturating_add((steps.len() as u64).saturating_mul(512))
                .saturating_add((rendered_block.len() as u64).saturating_mul(2));

            let idx = playbooks.len();
            by_id.insert(root.id.clone(), idx);
            playbooks.push(IndexedPlaybook {
                root,
                name,
                name_lower,
                intent,
                workspace,
                lifecycle,
                stale_reason,
                last_verified_at,
                last_agent,
                success_count,
                failure_count,
                created_at,
                updated_at,
                base_agents: base_agents_set.into_iter().collect(),
                guards: root_guards,
                dependencies,
                steps,
                has_unseen_steps: branches || chain.len() >= MAX_PLAYBOOK_STEPS,
                custom_properties,
                header_terms,
                step_terms,
                workspace_terms,
                rendered_block,
                rendered_chars,
                rendered_tokens,
            });
        }

        Ok(Self {
            spec: spec.clone(),
            playbooks,
            by_id,
            doc_freq,
            active_doc_count,
            approx_bytes,
        })
    }

    #[must_use]
    pub fn to_view(
        &self,
        pb: &IndexedPlaybook,
        recalled_agents: Option<&[String]>,
    ) -> PlaybookView {
        let mut agents: BTreeSet<String> = pb.base_agents.iter().cloned().collect();
        if let Some(recalled) = recalled_agents {
            for a in recalled {
                let trimmed = a.trim();
                if !trimmed.is_empty() {
                    agents.insert(trimmed.to_owned());
                }
            }
        }
        PlaybookView {
            id: pb.root.id.clone(),
            node_type: pb.root.kind.clone(),
            name: pb.name.clone(),
            intent: pb.intent.clone(),
            workspace: pb.workspace.clone(),
            lifecycle: pb.lifecycle.clone(),
            stale_reason: pb.stale_reason.clone(),
            last_verified_at: pb.last_verified_at.clone(),
            last_agent: pb.last_agent.clone(),
            success_count: pb.success_count,
            failure_count: pb.failure_count,
            created_at: pb.created_at.clone(),
            updated_at: pb.updated_at.clone(),
            agents: agents.into_iter().collect(),
            guards: pb.guards.clone(),
            dependencies: pb.dependencies.clone(),
            steps: pb.steps.clone(),
            custom_properties: pb.custom_properties.clone(),
        }
    }
}

pub(crate) fn prop_str(props: &Map<String, Value>, key: &str) -> Option<String> {
    props
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn prop_i64(props: &Map<String, Value>, key: &str) -> i64 {
    props
        .get(key)
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|n| i64::try_from(n).ok()))
        })
        .unwrap_or(0)
}

pub(crate) fn playbook_lifecycle(node: &Node) -> String {
    prop_str(&node.properties, "lifecycle")
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "active" | "stale" | "dormant"))
        .unwrap_or_else(|| "active".to_owned())
}

pub(crate) fn node_label(node: &Node) -> String {
    if let Some(content) = node
        .content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let first_line = content
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(content);
        return truncate_chars(first_line, 160);
    }
    prop_str(&node.properties, "name")
        .or_else(|| prop_str(&node.properties, "title"))
        .or_else(|| prop_str(&node.properties, "subject"))
        .or_else(|| prop_str(&node.properties, "label"))
        .unwrap_or_else(|| node.id.clone())
}

pub(crate) fn node_guard_content(node: &Node) -> String {
    node.content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| node_label(node))
}

pub(crate) fn is_node_closed(node: &Node, row_closed: bool) -> bool {
    if row_closed {
        return true;
    }
    if node
        .invalid_at
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if node
        .properties
        .get("retracted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    if let Some(status) = prop_str(&node.properties, "status") {
        return matches!(
            status.to_ascii_lowercase().as_str(),
            "superseded" | "archived" | "forgotten" | "retired"
        );
    }
    false
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn custom_props(props: &Map<String, Value>, standard: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in props {
        if !standard.iter().any(|s| s == k) {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

fn node_agent_provenance(node: &Node) -> Option<String> {
    prop_str(&node.provenance, "agent")
        .or_else(|| prop_str(&node.properties, "agent"))
        .or_else(|| prop_str(&node.properties, "last_agent"))
        .or_else(|| prop_str(&node.properties, "created_by"))
        .or_else(|| prop_str(&node.properties, "createdBy"))
        .or_else(|| prop_str(&node.provenance, "created_by"))
        .or_else(|| prop_str(&node.provenance, "createdBy"))
}

fn node_timestamp(node: &Node, key: &str) -> Option<String> {
    prop_str(&node.provenance, key).or_else(|| prop_str(&node.properties, key))
}

fn workspace_matches_filter(node_ws: Option<&str>, filter: Option<&str>) -> bool {
    let Some(target) = filter
        .map(|w| canonical_workspace(w, None))
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    node_ws
        .map(|w| canonical_workspace(w, None))
        .is_some_and(|w| !w.is_empty() && w == target)
}

fn back_edge_types(spec: &CompositeSchema) -> Vec<String> {
    let mut out = BTreeSet::new();
    for k in &spec.entry_edges {
        out.insert(k.clone());
    }
    for k in &spec.sequence_edges {
        out.insert(k.clone());
    }
    out.into_iter().collect()
}

fn aux_edge_types(spec: &CompositeSchema) -> Vec<String> {
    let mut out = BTreeSet::new();
    for k in &spec.guard_edges {
        out.insert(k.clone());
    }
    for k in &spec.dependency_edges {
        out.insert(k.clone());
    }
    for k in &spec.recovery_edges {
        out.insert(k.clone());
    }
    out.into_iter().collect()
}

fn step_sort_key<'a>(node: Option<&Node>, edge: &'a Edge) -> (i64, &'a str) {
    let ord = node
        .and_then(|n| n.properties.get("order"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        })
        .unwrap_or(i64::MAX);
    (ord, edge.id.as_str())
}

pub(crate) async fn load_step_chains_batched<S: StorageLike>(
    storage: &S,
    spec: &CompositeSchema,
    root_ids: &[String],
) -> Result<LoadedStepChains, StoreError> {
    if root_ids.is_empty() || spec.entry_edges.is_empty() {
        return Ok(LoadedStepChains {
            chains_by_root: HashMap::new(),
        });
    }

    let chain_edges = storage
        .composite_step_edges(
            root_ids,
            &spec.entry_edges,
            &spec.sequence_edges,
            MAX_PLAYBOOK_STEPS,
        )
        .await?;
    let root_id_set: HashSet<&str> = root_ids.iter().map(String::as_str).collect();
    let mut entry_by_root: HashMap<String, Vec<Edge>> = HashMap::new();
    let mut sequence_edges_by_src: HashMap<String, Vec<Edge>> = HashMap::new();
    let mut discovered_steps: BTreeSet<String> = BTreeSet::new();
    for edge in chain_edges {
        if spec.is_entry_edge(&edge.kind) && root_id_set.contains(edge.from.as_str()) {
            discovered_steps.insert(edge.to.clone());
            entry_by_root
                .entry(edge.from.clone())
                .or_default()
                .push(edge.clone());
        }
        if spec.is_sequence_edge(&edge.kind) {
            discovered_steps.insert(edge.to.clone());
            sequence_edges_by_src
                .entry(edge.from.clone())
                .or_default()
                .push(edge);
        }
    }

    let step_ids: Vec<String> = discovered_steps.into_iter().collect();
    let step_nodes: HashMap<String, Node> = storage
        .nodes_by_ids(&step_ids)
        .await?
        .into_iter()
        .map(|n| (n.id.clone(), n))
        .collect();

    let mut chains_by_root: HashMap<String, Vec<String>> = HashMap::with_capacity(root_ids.len());
    for root_id in root_ids {
        let mut chain: Vec<String> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut entries = entry_by_root.remove(root_id).unwrap_or_default();
        entries.sort_by(|a, b| {
            step_sort_key(step_nodes.get(&a.to), a).cmp(&step_sort_key(step_nodes.get(&b.to), b))
        });
        for entry in entries {
            if chain.len() >= MAX_PLAYBOOK_STEPS {
                break;
            }
            let mut cur = entry.to;
            while chain.len() < MAX_PLAYBOOK_STEPS {
                if !step_nodes.contains_key(&cur) || !visited.insert(cur.clone()) {
                    break;
                }
                chain.push(cur.clone());
                let Some(next_edges) = sequence_edges_by_src.get(&cur) else {
                    break;
                };
                let mut candidates: Vec<&Edge> = next_edges
                    .iter()
                    .filter(|e| step_nodes.contains_key(&e.to) && !visited.contains(&e.to))
                    .collect();
                if candidates.is_empty() {
                    break;
                }
                candidates.sort_by(|a, b| {
                    step_sort_key(step_nodes.get(&a.to), a)
                        .cmp(&step_sort_key(step_nodes.get(&b.to), b))
                });
                cur = candidates[0].to.clone();
            }
        }
        chains_by_root.insert(root_id.clone(), chain);
    }

    Ok(LoadedStepChains { chains_by_root })
}

pub(crate) fn playbook_dormancy_ref_ms(node: &Node) -> Option<f64> {
    prop_str(&node.properties, "last_verified_at")
        .or_else(|| node_timestamp(node, "updated_at"))
        .or_else(|| node_timestamp(node, "created_at"))
        .and_then(|ts| parse_instant(&ts))
}

impl<S: StorageLike + 'static> MemoryService<S> {
    fn recall_agents_since_iso(&self) -> String {
        let now_ms = (self.clock.wall_ms)();
        let since_ms = now_ms - RECALL_EVENTS_RETENTION_DAYS * MS_PER_DAY;
        iso_instant(since_ms).unwrap_or_else(|| self.now())
    }

    pub(crate) async fn composite_index(&self) -> Result<Option<Arc<CompositeIndex>>, Fault> {
        self.projections.composite(&*self.storage).await
    }

    pub(crate) async fn is_playbook(&self, id: &str) -> Result<bool, Fault> {
        Ok(self
            .composite_index()
            .await?
            .is_some_and(|index| index.by_id.contains_key(id)))
    }

    pub async fn list_playbooks(
        &self,
        permit: Permit<'_, Read>,
        query: &PlaybookListQuery,
    ) -> Result<PlaybooksResponse, Fault> {
        self.check_graph(permit)?;
        let graph = self.graph().as_str().to_owned();
        let Some(index) = self.composite_index().await? else {
            return Ok(PlaybooksResponse {
                graph,
                enabled: false,
                schema: None,
                summary: PlaybooksSummary::default(),
                playbooks: Vec::new(),
            });
        };

        let lifecycle_filter = match query
            .lifecycle
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => None,
            Some("all") => Some("all"),
            Some("active") => Some("active"),
            Some("stale") => Some("stale"),
            Some("dormant") => Some("dormant"),
            Some(other) => {
                return Err(Fault::bad_request(format!(
                    "invalid lifecycle filter: {other}"
                )));
            }
        };
        let limit = query
            .limit
            .unwrap_or(DEFAULT_PLAYBOOK_LIMIT)
            .clamp(1, MAX_PLAYBOOK_LIMIT);
        let q_lower = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        self.drain_records(DRAIN_TIMEOUT).await;

        let mut summary = PlaybooksSummary::default();
        let mut matched: Vec<&IndexedPlaybook> = Vec::new();
        for pb in &index.playbooks {
            if !workspace_matches_filter(pb.workspace.as_deref(), query.workspace.as_deref()) {
                continue;
            }
            summary.total += 1;
            match pb.lifecycle.as_str() {
                "stale" => summary.stale += 1,
                "dormant" => summary.dormant += 1,
                _ => summary.active += 1,
            }
            let runs = pb.success_count.saturating_add(pb.failure_count);
            summary.total_runs = summary.total_runs.saturating_add(runs);

            let lc_ok = match lifecycle_filter {
                None => pb.lifecycle != "dormant",
                Some("all") => true,
                Some(want) => pb.lifecycle == want,
            };
            if !lc_ok {
                continue;
            }
            if let Some(needle) = q_lower.as_deref()
                && !indexed_playbook_matches_query(pb, needle)
            {
                continue;
            }
            matched.push(pb);
        }

        matched.sort_by(|a, b| {
            lifecycle_sort_rank(&a.lifecycle)
                .cmp(&lifecycle_sort_rank(&b.lifecycle))
                .then_with(|| b.success_count.cmp(&a.success_count))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.root.id.cmp(&b.root.id))
        });
        matched.truncate(limit);

        let matched_ids: Vec<String> = matched.iter().map(|pb| pb.root.id.clone()).collect();
        let since_iso = self.recall_agents_since_iso();
        let recall_agents = self
            .storage
            .playbook_recall_agents(&matched_ids, &since_iso)
            .await?;

        let views: Vec<PlaybookView> = matched
            .into_iter()
            .map(|pb| index.to_view(pb, recall_agents.get(&pb.root.id).map(Vec::as_slice)))
            .collect();

        Ok(PlaybooksResponse {
            graph,
            enabled: true,
            schema: Some(PlaybookSchemaView::from(&index.spec)),
            summary,
            playbooks: views,
        })
    }

    pub async fn report_playbook_outcome(
        &self,
        permit: Permit<'_, Write>,
        id: &str,
        req: &PlaybookReportRequest,
    ) -> Result<PlaybookView, Fault> {
        self.check_graph(permit)?;
        let Some(spec) = self.ontology.schema.composite_spec() else {
            return Err(Fault::not_found(format!("playbook {id} not found")));
        };
        let outcome = req.outcome.trim().to_ascii_lowercase();
        if !matches!(
            outcome.as_str(),
            "succeeded" | "failed" | "recovered" | "stale" | "dormant"
        ) {
            return Err(Fault::bad_request(format!(
                "outcome must be one of succeeded, failed, recovered, stale, dormant; got {:?}",
                req.outcome
            )));
        }
        if !self.is_playbook(&self.kept_after_joins(id).await?).await? {
            return Err(Fault::not_found(format!("playbook {id} not found")));
        }

        let agent = req
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let session_key = req
            .session_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let note = req
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let failed_step_id = req
            .failed_step_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let guard_content = req
            .guard
            .as_ref()
            .and_then(|g| g.content.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let guard_recovery = req
            .guard
            .as_ref()
            .and_then(|g| g.recovery.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mark_stale = req.mark_stale;

        let namespace = self.graph().as_str().to_owned();
        let actor = permit.actor().clone();
        let lock = format!("write:{}", sha256_hex(&namespace));
        let held_fault: Mutex<Option<Fault>> = Mutex::new(None);
        let spec_ref = &spec;

        let res = self
            .storage
            .with_lock(
                &lock,
                Box::pin(async {
                    match self
                        .exec_playbook_report_tx(
                            spec_ref,
                            id,
                            &outcome,
                            agent.as_deref(),
                            session_key.as_deref(),
                            failed_step_id.as_deref(),
                            note.as_deref(),
                            guard_content.as_deref(),
                            guard_recovery.as_deref(),
                            mark_stale,
                            &namespace,
                            &actor,
                        )
                        .await
                    {
                        Ok(out) => Ok(out),
                        Err(fault) => {
                            let msg = fault.to_string();
                            if let Ok(mut guard) = held_fault.lock() {
                                *guard = Some(fault);
                            }
                            Err(StoreError::message(msg))
                        }
                    }
                }),
            )
            .await;

        let (kept, wrote_memory) = match res {
            Ok(out) => out,
            Err(store_err) => {
                if let Ok(mut guard) = held_fault.lock()
                    && let Some(fault) = guard.take()
                {
                    return Err(fault);
                }
                return Err(Fault::from(store_err));
            }
        };

        if wrote_memory {
            self.reindex(&namespace);
        }

        let Some(index) = self.composite_index().await? else {
            return Err(Fault::not_found(format!("playbook {id} not found")));
        };
        let Some(&pos) = index.by_id.get(&kept) else {
            return Err(Fault::not_found(format!("playbook {id} not found")));
        };
        let pb = &index.playbooks[pos];
        let since_iso = self.recall_agents_since_iso();
        let recall_agents = self
            .storage
            .playbook_recall_agents(std::slice::from_ref(&pb.root.id), &since_iso)
            .await?;
        Ok(index.to_view(pb, recall_agents.get(&pb.root.id).map(Vec::as_slice)))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "atomic report transaction receives validated scalar parameters"
    )]
    async fn exec_playbook_report_tx(
        &self,
        spec: &CompositeSchema,
        id: &str,
        outcome: &str,
        agent: Option<&str>,
        session_key: Option<&str>,
        failed_step_id: Option<&str>,
        note: Option<&str>,
        guard_content: Option<&str>,
        guard_recovery: Option<&str>,
        mark_stale: Option<bool>,
        namespace: &str,
        actor: &crate::core::access::Actor,
    ) -> Result<(String, bool), Fault> {
        let kept = self.kept_after_joins(id).await?;
        let Some(root) = self.storage.node_by_id(&kept, None).await? else {
            return Err(Fault::not_found(format!("playbook {id} not found")));
        };
        if !spec.is_root_type(&root.kind) {
            return Err(Fault::not_found(format!("playbook {id} not found")));
        }

        let joined = kept != id;
        let mut failed_step = match failed_step_id {
            Some(sid) => Some(self.kept_after_joins(sid).await?),
            None => None,
        };
        let mut guard_recovery = guard_recovery;
        let guarded = matches!(outcome, "failed" | "recovered")
            && (guard_content.is_some() || guard_recovery.is_some());
        if guarded && guard_recovery.is_some() && failed_step.is_none() {
            return Err(Fault::bad_request(
                "failedStepId is required to update step on_failure recovery",
            ));
        }
        if let Some(sid) = failed_step.as_ref().filter(|_| guarded || joined) {
            let loaded =
                load_step_chains_batched(&*self.storage, spec, std::slice::from_ref(&root.id))
                    .await?;
            let chain = loaded
                .chains_by_root
                .get(&root.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if !chain.contains(sid) {
                if !joined {
                    return Err(Fault::bad_request(format!(
                        "failedStepId {sid} is not a step of playbook {id}"
                    )));
                }
                failed_step = None;
                guard_recovery = None;
            }
        }

        let mut payload = Map::new();
        payload.insert("outcome".to_owned(), Value::String(outcome.to_owned()));
        if let Some(n) = note {
            payload.insert("note".to_owned(), Value::String(n.to_owned()));
        } else if outcome == "failed" && mark_stale == Some(true) {
            payload.insert("note".to_owned(), Value::String("Marked stale".to_owned()));
        }
        if let Some(ms) = mark_stale {
            payload.insert("markStale".to_owned(), Value::Bool(ms));
        }
        if let Some(content) = guard_content {
            payload.insert(
                "guard_content".to_owned(),
                Value::String(content.to_owned()),
            );
        }
        if let Some(recovery) = guard_recovery {
            payload.insert("recovery".to_owned(), Value::String(recovery.to_owned()));
        }

        let event_kind = format!("playbook.{outcome}");
        let synthesized = synthesize_composite_signals(spec);
        let fallback_signal = synthesized.iter().find(|s| s.kind == event_kind);

        let emit_req = EmitEventRequest {
            kind: event_kind,
            targets: vec![root.id.clone()],
            item_id: failed_step,
            agent: agent.map(str::to_owned),
            session_key: Some(
                session_key.map_or_else(|| format!("playbook:{kept}"), str::to_owned),
            ),
            workspace: prop_str(&root.properties, "workspace"),
            payload: Value::Object(payload),
        };
        let (_, effects) = self
            .emit_event_tx(&emit_req, namespace, actor, fallback_signal)
            .await?;
        Ok((kept, effects.wrote_memory))
    }

    pub async fn delete_playbook(
        &self,
        permit: Permit<'_, Write>,
        id: &str,
    ) -> Result<bool, Fault> {
        self.check_graph(permit)?;
        let Some(spec) = self.ontology.schema.composite_spec() else {
            return Ok(false);
        };
        let namespace = self.graph().as_str().to_owned();
        let lock = format!("write:{}", sha256_hex(&namespace));
        let held_fault: Mutex<Option<Fault>> = Mutex::new(None);
        let spec_ref = &spec;

        let res = self
            .storage
            .with_lock(
                &lock,
                Box::pin(async {
                    match self.exec_delete_playbook_tx(spec_ref, id).await {
                        Ok(deleted) => Ok(deleted),
                        Err(fault) => {
                            let msg = fault.to_string();
                            if let Ok(mut guard) = held_fault.lock() {
                                *guard = Some(fault);
                            }
                            Err(StoreError::message(msg))
                        }
                    }
                }),
            )
            .await;

        match res {
            Ok(deleted) => Ok(deleted),
            Err(store_err) => {
                if let Ok(mut guard) = held_fault.lock()
                    && let Some(fault) = guard.take()
                {
                    return Err(fault);
                }
                Err(Fault::from(store_err))
            }
        }
    }

    async fn exec_delete_playbook_tx(
        &self,
        spec: &CompositeSchema,
        id: &str,
    ) -> Result<bool, Fault> {
        let Some(root) = self.storage.node_by_id(id, None).await? else {
            return Ok(false);
        };
        if !spec.is_root_type(&root.kind) {
            return Ok(false);
        }
        let exclusive_steps = self.exclusive_playbook_steps(spec, &root.id).await?;
        let closed = self.storage.close_node(&root.id).await?;
        for sid in exclusive_steps {
            let _ = self.storage.close_node(&sid).await?;
        }
        Ok(closed)
    }

    pub(crate) async fn exclusive_playbook_steps(
        &self,
        spec: &CompositeSchema,
        root_id: &str,
    ) -> Result<Vec<String>, Fault> {
        let chain_edges = if spec.entry_edges.is_empty() {
            Vec::new()
        } else {
            self.storage
                .composite_step_edges(
                    &[root_id.to_owned()],
                    &spec.entry_edges,
                    &spec.sequence_edges,
                    MAX_DELETE_PLAYBOOK_STEPS,
                )
                .await?
        };
        let mut entry_targets: Vec<String> = Vec::new();
        let mut sequence_edges_by_src: HashMap<String, Vec<Edge>> = HashMap::new();
        for edge in chain_edges {
            if spec.is_entry_edge(&edge.kind) && edge.from == root_id {
                entry_targets.push(edge.to.clone());
            }
            if spec.is_sequence_edge(&edge.kind) {
                sequence_edges_by_src
                    .entry(edge.from.clone())
                    .or_default()
                    .push(edge);
            }
        }
        let mut visited: HashSet<String> = HashSet::new();
        let mut bfs: VecDeque<String> = VecDeque::new();
        let mut steps: Vec<String> = Vec::new();
        for target in entry_targets {
            if steps.len() >= MAX_DELETE_PLAYBOOK_STEPS {
                break;
            }
            if target != root_id && visited.insert(target.clone()) {
                steps.push(target.clone());
                bfs.push_back(target);
            }
        }
        while let Some(cur) = bfs.pop_front() {
            if steps.len() >= MAX_DELETE_PLAYBOOK_STEPS {
                break;
            }
            if let Some(next_edges) = sequence_edges_by_src.get(&cur) {
                for edge in next_edges {
                    if steps.len() >= MAX_DELETE_PLAYBOOK_STEPS {
                        break;
                    }
                    if edge.to != root_id && visited.insert(edge.to.clone()) {
                        steps.push(edge.to.clone());
                        bfs.push_back(edge.to.clone());
                    }
                }
            }
        }

        if steps.is_empty() {
            return Ok(Vec::new());
        }
        let back_types = back_edge_types(spec);
        let incoming = self.storage.edges_to_types(&steps, &back_types).await?;
        let step_set: HashSet<&str> = steps.iter().map(String::as_str).collect();
        let mut shared: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for edge in incoming {
            if edge.from != root_id
                && !step_set.contains(edge.from.as_str())
                && shared.insert(edge.to.clone())
            {
                queue.push_back(edge.to);
            }
        }
        while let Some(cur) = queue.pop_front() {
            if let Some(next_edges) = sequence_edges_by_src.get(&cur) {
                for edge in next_edges {
                    if step_set.contains(edge.to.as_str()) && shared.insert(edge.to.clone()) {
                        queue.push_back(edge.to.clone());
                    }
                }
            }
        }
        Ok(steps
            .into_iter()
            .filter(|sid| !shared.contains(sid))
            .collect())
    }

    pub async fn find_playbook_duplicates(
        &self,
        permit: Permit<'_, Read>,
        query: &PlaybookDuplicatesQuery,
    ) -> Result<PlaybookDuplicatesResponse, Fault> {
        self.check_graph(permit)?;
        let threshold = query.threshold.unwrap_or(DEFAULT_DUPLICATE_THRESHOLD);
        if !(threshold > 0.0 && threshold <= 1.0) {
            return Err(Fault::bad_request("threshold must be in (0, 1]"));
        }
        let graph = self.graph().as_str().to_owned();
        let Some(index) = self.composite_index().await? else {
            return Ok(PlaybookDuplicatesResponse {
                graph,
                enabled: false,
                threshold,
                groups: Vec::new(),
            });
        };
        Ok(PlaybookDuplicatesResponse {
            graph,
            enabled: true,
            threshold,
            groups: find_duplicate_groups(&index.playbooks, threshold),
        })
    }

    pub async fn merge_playbooks(
        &self,
        permit: Permit<'_, Write>,
        keep_id: &str,
        dup_id: &str,
    ) -> Result<PlaybookView, Fault> {
        self.check_graph(permit)?;
        if keep_id == dup_id {
            return Err(Fault::bad_request("cannot merge a playbook into itself"));
        }
        let Some(spec) = self.ontology.schema.composite_spec() else {
            return Err(Fault::not_found(format!("playbook {keep_id} not found")));
        };
        if !self.is_playbook(keep_id).await? {
            return Err(Fault::not_found(format!("playbook {keep_id} not found")));
        }
        self.in_write_lock(self.exec_merge_playbooks_tx(&spec, keep_id, dup_id, &[]))
            .await?;

        let Some(index) = self.composite_index().await? else {
            return Err(Fault::not_found(format!("playbook {keep_id} not found")));
        };
        let Some(&pos) = index.by_id.get(keep_id) else {
            return Err(Fault::not_found(format!("playbook {keep_id} not found")));
        };
        let pb = &index.playbooks[pos];
        let recall_agents = self
            .storage
            .playbook_recall_agents(
                std::slice::from_ref(&pb.root.id),
                &self.recall_agents_since_iso(),
            )
            .await?;
        Ok(index.to_view(pb, recall_agents.get(&pb.root.id).map(Vec::as_slice)))
    }

    pub(crate) async fn join_same_playbooks(
        &self,
        spec: &CompositeSchema,
        limit: usize,
    ) -> Result<usize, Fault> {
        self.in_write_lock(async {
            let index = CompositeIndex::build(&*self.storage, spec).await?;
            let mut pairs = same_playbooks(&index.playbooks);
            pairs.truncate(limit);
            for (keep, dup) in &pairs {
                let steps: Vec<[&str; 2]> = keep
                    .steps
                    .iter()
                    .zip(&dup.steps)
                    .map(|(kept, step)| [kept.id.as_str(), step.id.as_str()])
                    .collect();
                self.exec_merge_playbooks_tx(spec, &keep.root.id, &dup.root.id, &steps)
                    .await?;
            }
            Ok(pairs.len())
        })
        .await
    }

    async fn in_write_lock<T: Send>(
        &self,
        work: impl Future<Output = Result<T, Fault>> + Send,
    ) -> Result<T, Fault> {
        let lock = format!("write:{}", sha256_hex(self.graph().as_str()));
        let held_fault: Mutex<Option<Fault>> = Mutex::new(None);
        let res = self
            .storage
            .with_lock(
                &lock,
                Box::pin(async {
                    work.await.map_err(|fault| {
                        let msg = fault.to_string();
                        if let Ok(mut guard) = held_fault.lock() {
                            *guard = Some(fault);
                        }
                        StoreError::message(msg)
                    })
                }),
            )
            .await;
        res.map_err(|store_err| {
            held_fault
                .into_inner()
                .ok()
                .flatten()
                .unwrap_or_else(|| Fault::from(store_err))
        })
    }

    async fn exec_merge_playbooks_tx(
        &self,
        spec: &CompositeSchema,
        keep_id: &str,
        dup_id: &str,
        same_steps: &[[&str; 2]],
    ) -> Result<(), Fault> {
        let load = |id: &str| {
            let id = id.to_owned();
            async move {
                self.storage
                    .node_by_id(&id, None)
                    .await?
                    .filter(|n| spec.is_root_type(&n.kind))
                    .ok_or_else(|| Fault::not_found(format!("playbook {id} not found")))
            }
        };
        let keep = load(keep_id).await?;
        let dup = load(dup_id).await?;
        if keep.kind != dup.kind {
            return Err(Fault::bad_request(format!(
                "cannot merge {} {dup_id} into {} {keep_id}",
                dup.kind, keep.kind
            )));
        }

        let signals = self.ontology.schema.signals();
        let mut props = keep.properties.clone();
        for prop in fold_inc_props(signals) {
            let total =
                prop_i64(&keep.properties, &prop).saturating_add(prop_i64(&dup.properties, &prop));
            if total != 0 || props.contains_key(&prop) {
                props.insert(prop, Value::from(total));
            }
        }
        for prop in fold_now_props(signals) {
            let latest = [&keep, &dup]
                .into_iter()
                .filter_map(|n| prop_str(&n.properties, &prop))
                .filter_map(|ts| parse_instant(&ts).map(|ms| (ms, ts)))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, ts)) = latest {
                props.insert(prop, Value::String(ts));
            }
        }
        let mut agents = node_agents(&keep);
        agents.extend(node_agents(&dup));
        let recall_agents = self
            .storage
            .playbook_recall_agents(
                &[keep.id.clone(), dup.id.clone()],
                &self.recall_agents_since_iso(),
            )
            .await?;
        agents.extend(recall_agents.into_values().flatten());
        if !agents.is_empty() {
            props.insert(
                "agents".to_owned(),
                Value::Array(agents.into_iter().map(Value::String).collect()),
            );
        }
        let mut provenance = keep.provenance.clone();
        provenance.insert("updated_at".to_owned(), Value::String(self.now()));
        self.storage
            .set_node(&Node {
                properties: props,
                provenance,
                ..keep.clone()
            })
            .await?;

        let exclusive_steps = self.exclusive_playbook_steps(spec, &dup.id).await?;
        let moved: HashMap<&str, &str> = same_steps
            .iter()
            .filter(|[_, step]| exclusive_steps.iter().any(|id| id == step))
            .chain([&[keep.id.as_str(), dup.id.as_str()]])
            .map(|[kept, gone]| (*gone, *kept))
            .collect();
        let ids: Vec<String> = moved
            .iter()
            .flat_map(|(gone, kept)| [gone, kept])
            .map(|id| (*id).to_owned())
            .collect();
        let mut edges = self.storage.edges_touching(&ids).await?;
        edges.retain(|e| !spec.is_entry_edge(&e.kind) && !spec.is_sequence_edge(&e.kind));
        let key = |e: &Edge, from: &str, to: &str| {
            let ends = [from.to_owned(), to.to_owned()];
            let window = [e.valid_at.clone(), e.invalid_at.clone()];
            (e.kind.clone(), ends, window, e.properties.clone())
        };
        let goes = |id: &String| moved.contains_key(id.as_str());
        let mut held: HashSet<_> = edges
            .iter()
            .filter(|e| !goes(&e.from) && !goes(&e.to))
            .map(|e| key(e, &e.from, &e.to))
            .collect();
        for edge in edges {
            let [from, to] = [&edge.from, &edge.to]
                .map(|id| (*moved.get(id.as_str()).unwrap_or(&id.as_str())).to_owned());
            if from != to && held.insert(key(&edge, &from, &to)) {
                self.storage.add_edge(Edge { from, to, ..edge }).await?;
            }
        }

        for (gone, kept) in &moved {
            self.record_join(kept, gone).await?;
        }
        self.storage.close_node(&dup.id).await?;
        for sid in exclusive_steps {
            self.storage.close_node(&sid).await?;
        }
        Ok(())
    }

    pub async fn query_reuse_metrics(
        &self,
        permit: Permit<'_, Read>,
        query: &ReuseQuery,
    ) -> Result<ReuseResponse, Fault> {
        self.check_graph(permit)?;
        let graph = self.graph().as_str().to_owned();
        let window_days = query
            .days
            .unwrap_or(DEFAULT_REUSE_DAYS)
            .clamp(1, MAX_REUSE_DAYS);
        let limit = query
            .limit
            .unwrap_or(DEFAULT_REUSE_LIMIT)
            .clamp(1, MAX_REUSE_LIMIT);
        let ws_filter = query
            .workspace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if !query.skip_quality {
            self.drain_records(DRAIN_TIMEOUT).await;
        }

        let now_ms = (self.clock.wall_ms)();
        let since_ms = now_ms - (window_days as f64) * MS_PER_DAY;
        let since_iso = iso_instant(since_ms).unwrap_or_else(|| self.now());
        let (inj, quality, candidates) = if query.skip_quality {
            Default::default()
        } else {
            tokio::try_join!(
                self.storage.injection_metrics(&since_iso, ws_filter),
                self.storage.injection_quality(&since_iso, ws_filter),
                self.storage
                    .retraction_candidates(RETRACTION_CANDIDATE_MIN_MISLEADING, ws_filter),
            )?
        };
        let injection_quality = injection_quality_view(quality, limit);
        let retraction_candidates: Vec<RetractionCandidateView> = candidates
            .into_iter()
            .take(limit)
            .map(|row| RetractionCandidateView {
                id: row.id,
                content_preview: row.content_preview,
                delivered: row.delivered,
                judged: row.judged,
                used: row.used,
                misleading: row.misleading,
                workspace: row.workspace,
            })
            .collect();
        let in_session_repeat_rate = if inj.items_injected == 0 {
            0.0
        } else {
            inj.in_session_repeats as f64 / inj.items_injected as f64
        };

        let (active_playbooks, stale_playbooks) =
            if let Some(index) = self.composite_index().await? {
                let mut active = 0usize;
                let mut stale = 0usize;
                for pb in &index.playbooks {
                    if !workspace_matches_filter(pb.workspace.as_deref(), ws_filter) {
                        continue;
                    }
                    match pb.lifecycle.as_str() {
                        "stale" => stale += 1,
                        "dormant" => {}
                        _ => active += 1,
                    }
                }
                (active, stale)
            } else {
                (0, 0)
            };

        if let Some(agg) = self
            .storage
            .reuse_metrics(&since_iso, ws_filter, limit, query.skip_flows)
            .await?
        {
            return Ok(ReuseResponse {
                graph,
                window_days,
                totals: ReuseTotalsView {
                    recalls: agg.recalls,
                    memories_delivered: agg.memories_delivered,
                    unique_memories_recalled: agg.unique_memories_recalled,
                    cross_harness_reuses: agg.cross_harness_reuses,
                    playbook_recalls: agg.playbook_recalls,
                    active_playbooks,
                    stale_playbooks,
                    injections: inj.injections,
                    memories_injected: inj.memories_injected,
                    playbooks_injected: inj.playbooks_injected,
                    curated_injected: inj.curated_injected,
                    in_session_repeat_rate,
                    tokens_injected_p50: inj.tokens_p50,
                    tokens_injected_p95: inj.tokens_p95,
                    recall_ms_p50: inj.recall_ms_p50,
                    recall_ms_p95: inj.recall_ms_p95,
                },
                by_agent: agg
                    .by_agent
                    .into_iter()
                    .map(|a| AgentReuseView {
                        agent: a.agent,
                        recalls: a.recalls,
                        memories_delivered: a.memories_delivered,
                        playbook_recalls: a.playbook_recalls,
                    })
                    .collect(),
                cross_harness_flows: agg
                    .cross_harness_flows
                    .into_iter()
                    .map(|f| CrossHarnessFlowView {
                        from_agent: f.from_agent,
                        to_agent: f.to_agent,
                        count: f.count,
                    })
                    .collect(),
                daily: agg
                    .daily
                    .into_iter()
                    .map(|d| DailyReuseView {
                        date: d.date,
                        recalls: d.recalls,
                        cross_harness_reuses: d.cross_harness_reuses,
                        playbook_recalls: d.playbook_recalls,
                    })
                    .collect(),
                recent_transfers: agg
                    .recent_transfers
                    .into_iter()
                    .map(|t| RecentTransferView {
                        at: t.at,
                        memory_id: t.memory_id,
                        label: first_line_label(t.content_snippet.as_deref(), &t.fallback_label),
                        node_type: t.node_type,
                        workspace: t.workspace,
                        from_agent: t.from_agent,
                        to_agent: t.to_agent,
                        actor: t.actor,
                    })
                    .collect(),
                injection_quality,
                retraction_candidates,
            });
        }

        let events = self
            .storage
            .recall_events_since(&since_iso, ws_filter)
            .await?;

        let all_node_ids: Vec<String> = events
            .iter()
            .flat_map(|e| e.playbook_ids.iter().chain(e.memory_ids.iter()).cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let node_map: HashMap<String, Node> = self
            .storage
            .latest_nodes_by_ids(&all_node_ids)
            .await?
            .into_iter()
            .map(|(n, _)| (n.id.clone(), n))
            .collect();

        let mut totals = ReuseTotalsView {
            recalls: events.len(),
            active_playbooks,
            stale_playbooks,
            injections: inj.injections,
            memories_injected: inj.memories_injected,
            playbooks_injected: inj.playbooks_injected,
            curated_injected: inj.curated_injected,
            in_session_repeat_rate,
            tokens_injected_p50: inj.tokens_p50,
            tokens_injected_p95: inj.tokens_p95,
            recall_ms_p50: inj.recall_ms_p50,
            recall_ms_p95: inj.recall_ms_p95,
            ..ReuseTotalsView::default()
        };
        let mut unique_memories: HashSet<String> = HashSet::new();
        let mut by_agent_map: BTreeMap<String, AgentReuseView> = BTreeMap::new();
        let mut flows_map: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut daily_map: BTreeMap<String, DailyReuseView> = BTreeMap::new();
        let mut recent_transfers: Vec<RecentTransferView> = Vec::new();

        for ev in &events {
            let to_agent = ev.agent.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let agent_key = to_agent.unwrap_or("unknown").to_owned();
            let day_key = ev.at.get(..10).unwrap_or(ev.at.as_str()).to_owned();
            let mem_count = ev.memory_ids.len();
            let pb_count = ev.playbook_ids.len();

            totals.memories_delivered = totals.memories_delivered.saturating_add(mem_count);
            totals.playbook_recalls = totals.playbook_recalls.saturating_add(pb_count);

            let agent_entry =
                by_agent_map
                    .entry(agent_key.clone())
                    .or_insert_with(|| AgentReuseView {
                        agent: agent_key,
                        recalls: 0,
                        memories_delivered: 0,
                        playbook_recalls: 0,
                    });
            agent_entry.recalls += 1;
            agent_entry.memories_delivered =
                agent_entry.memories_delivered.saturating_add(mem_count);
            agent_entry.playbook_recalls = agent_entry.playbook_recalls.saturating_add(pb_count);

            let day_entry = daily_map
                .entry(day_key.clone())
                .or_insert_with(|| DailyReuseView {
                    date: day_key,
                    recalls: 0,
                    cross_harness_reuses: 0,
                    playbook_recalls: 0,
                });
            day_entry.recalls += 1;
            day_entry.playbook_recalls = day_entry.playbook_recalls.saturating_add(pb_count);

            for mem_id in &ev.memory_ids {
                unique_memories.insert(mem_id.clone());
            }

            let mut seen_event_ids: HashSet<&str> = HashSet::new();
            for item_id in ev.playbook_ids.iter().chain(ev.memory_ids.iter()) {
                if !seen_event_ids.insert(item_id.as_str()) {
                    continue;
                }
                let Some(node) = node_map.get(item_id) else {
                    continue;
                };
                let Some(from_agent) = node_agent_provenance(node) else {
                    continue;
                };
                let Some(to_a) = to_agent else {
                    continue;
                };
                if from_agent.eq_ignore_ascii_case(to_a) {
                    continue;
                }
                totals.cross_harness_reuses += 1;
                day_entry.cross_harness_reuses += 1;
                *flows_map
                    .entry((from_agent.clone(), to_a.to_owned()))
                    .or_insert(0) += 1;
                if recent_transfers.len() < limit {
                    recent_transfers.push(RecentTransferView {
                        at: ev.at.clone(),
                        memory_id: item_id.clone(),
                        label: node_label(node),
                        node_type: node.kind.clone(),
                        workspace: prop_str(&node.properties, "workspace")
                            .or_else(|| ev.workspace.clone()),
                        from_agent,
                        to_agent: to_a.to_owned(),
                        actor: ev.actor.clone(),
                    });
                }
            }
        }

        totals.unique_memories_recalled = unique_memories.len();

        let mut by_agent: Vec<AgentReuseView> = by_agent_map.into_values().collect();
        by_agent.sort_by(|a, b| {
            b.recalls
                .cmp(&a.recalls)
                .then_with(|| a.agent.cmp(&b.agent))
        });

        let mut cross_harness_flows: Vec<CrossHarnessFlowView> = flows_map
            .into_iter()
            .map(|((from_agent, to_agent), count)| CrossHarnessFlowView {
                from_agent,
                to_agent,
                count,
            })
            .collect();
        cross_harness_flows.sort_by(|a, b| {
            b.count
                .cmp(&a.count)
                .then_with(|| a.from_agent.cmp(&b.from_agent))
                .then_with(|| a.to_agent.cmp(&b.to_agent))
        });

        let daily: Vec<DailyReuseView> = daily_map.into_values().collect();

        Ok(ReuseResponse {
            graph,
            window_days,
            totals,
            by_agent,
            cross_harness_flows,
            daily,
            recent_transfers,
            injection_quality,
            retraction_candidates,
        })
    }
}

fn injection_quality_view(
    rows: Vec<SessionInjectionQuality>,
    limit: usize,
) -> InjectionQualityView {
    let mut totals = InjectionQuality::default();
    let mut total_samples: Vec<f64> = Vec::new();
    let mut by_harness: BTreeMap<String, InjectionQuality> = BTreeMap::new();
    let mut harness_samples: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for row in &rows {
        totals.add(&row.quality);
        total_samples.extend_from_slice(&row.recall_ms_samples);
        by_harness
            .entry(row.agent.clone())
            .or_default()
            .add(&row.quality);
        harness_samples
            .entry(row.agent.clone())
            .or_default()
            .extend_from_slice(&row.recall_ms_samples);
    }
    totals.recall_ms_p50 = percentile_disc(&total_samples, 0.50);
    totals.recall_ms_p95 = percentile_disc(&total_samples, 0.95);
    let mut by_harness: Vec<HarnessInjectionQualityView> = by_harness
        .into_iter()
        .map(|(agent, mut quality)| {
            if let Some(samples) = harness_samples.get(&agent) {
                quality.recall_ms_p50 = percentile_disc(samples, 0.50);
                quality.recall_ms_p95 = percentile_disc(samples, 0.95);
            }
            HarnessInjectionQualityView { agent, quality }
        })
        .collect();
    by_harness.sort_by_key(|h| std::cmp::Reverse(h.quality.items));
    let by_session = rows
        .into_iter()
        .take(limit)
        .map(|row| SessionInjectionQualityView {
            session_key: row.session_key,
            agent: row.agent,
            quality: row.quality,
        })
        .collect();
    InjectionQualityView {
        totals,
        by_harness,
        by_session,
    }
}

fn node_agents(node: &Node) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = [
        prop_str(&node.properties, "last_agent"),
        prop_str(&node.properties, "agent"),
        prop_str(&node.provenance, "agent"),
    ]
    .into_iter()
    .flatten()
    .collect();
    for agent in node
        .properties
        .get("agents")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert(agent.to_owned());
    }
    out
}

pub(crate) fn fold_inc_props(signals: &[SignalSpec]) -> BTreeSet<String> {
    signals
        .iter()
        .flat_map(|s| &s.ops)
        .filter_map(|op| match op {
            FoldOp::Inc { prop, .. } => Some(prop.clone()),
            _ => None,
        })
        .collect()
}

fn fold_now_props(signals: &[SignalSpec]) -> BTreeSet<String> {
    signals
        .iter()
        .flat_map(|s| &s.ops)
        .filter_map(|op| match op {
            FoldOp::Set { prop, value, .. } if value.as_str() == Some("$now") => Some(prop.clone()),
            _ => None,
        })
        .collect()
}

pub(crate) fn upsert_key(keys: &[String], props: &Map<String, Value>) -> Option<Vec<String>> {
    let vals: Vec<String> = keys
        .iter()
        .map(|k| {
            let raw = match props.get(k) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(v) => v.to_string(),
            };
            if k == "workspace" {
                canonical_workspace(&raw, None)
            } else {
                raw.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            }
        })
        .collect();
    vals.iter().any(|v| !v.is_empty()).then_some(vals)
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    a.intersection(b).count() as f64 / union as f64
}

fn uf_find(parent: &mut [usize], i: usize) -> usize {
    let mut root = i;
    while parent[root] != root {
        root = parent[root];
    }
    let mut cur = i;
    while parent[cur] != root {
        let next = parent[cur];
        parent[cur] = root;
        cur = next;
    }
    root
}

fn duplicate_member(pb: &IndexedPlaybook) -> PlaybookDuplicateMember {
    PlaybookDuplicateMember {
        id: pb.root.id.clone(),
        name: pb.name.clone(),
        intent: pb.intent.clone(),
        workspace: pb.workspace.clone(),
        lifecycle: pb.lifecycle.clone(),
        success_count: pb.success_count,
        failure_count: pb.failure_count,
        step_count: pb.steps.len(),
        created_at: pb.created_at.clone(),
    }
}

fn keep_order(a: &IndexedPlaybook, b: &IndexedPlaybook) -> Ordering {
    b.success_count
        .cmp(&a.success_count)
        .then_with(|| b.failure_count.cmp(&a.failure_count))
        .then_with(|| b.steps.len().cmp(&a.steps.len()))
        .then_with(|| match (&a.created_at, &b.created_at) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| a.root.id.cmp(&b.root.id))
}

pub(crate) fn same_playbooks(
    playbooks: &[IndexedPlaybook],
) -> Vec<(&IndexedPlaybook, &IndexedPlaybook)> {
    let named_by = ["name", "intent", "workspace"].map(str::to_owned);
    let mut same: BTreeMap<String, Vec<&IndexedPlaybook>> = BTreeMap::new();
    for pb in playbooks {
        if pb.steps.is_empty() || pb.has_unseen_steps {
            continue;
        }
        let steps: Vec<Value> = pb
            .steps
            .iter()
            .map(|step| {
                let guards: Vec<&str> = step.guards.iter().map(|g| g.id.as_str()).collect();
                let deps: Vec<&str> = step.dependencies.iter().map(|d| d.id.as_str()).collect();
                json!([
                    step.node_type,
                    step.title,
                    step.action,
                    step.verify,
                    step.on_failure,
                    guards,
                    deps,
                    step.custom_properties,
                ])
            })
            .collect();
        let key = json!([
            pb.root.kind,
            upsert_key(&named_by, &pb.root.properties),
            pb.lifecycle,
            pb.root.valid_at,
            pb.root.invalid_at,
            pb.custom_properties,
            steps,
        ]);
        same.entry(key.to_string()).or_default().push(pb);
    }
    same.into_values()
        .flat_map(|mut pbs| {
            pbs.sort_by(|a, b| keep_order(a, b));
            let keep = pbs.remove(0);
            pbs.into_iter().map(move |dup| (keep, dup))
        })
        .collect()
}

pub(crate) fn find_duplicate_groups(
    playbooks: &[IndexedPlaybook],
    threshold: f64,
) -> Vec<PlaybookDuplicateGroup> {
    let terms: Vec<(HashSet<String>, HashSet<String>)> = playbooks
        .iter()
        .map(|pb| {
            let name = playbook_domain_terms(&pb.name)
                .difference(&pb.workspace_terms)
                .cloned()
                .collect();
            let header = pb
                .header_terms
                .difference(&pb.workspace_terms)
                .cloned()
                .collect();
            (name, header)
        })
        .collect();
    let n = playbooks.len();
    let mut parent: Vec<usize> = (0..n).collect();
    let mut best: HashMap<usize, f64> = HashMap::new();
    let mut pairs: Vec<(usize, usize, f64)> = Vec::new();
    for i in 0..n {
        for j in (i + 1)..n {
            let score = jaccard(&terms[i].0, &terms[j].0).max(jaccard(&terms[i].1, &terms[j].1));
            if score >= threshold {
                pairs.push((i, j, score));
                let (ri, rj) = (uf_find(&mut parent, i), uf_find(&mut parent, j));
                if ri != rj {
                    parent[rj] = ri;
                }
            }
        }
    }
    for (i, _, score) in pairs {
        let root = uf_find(&mut parent, i);
        let entry = best.entry(root).or_insert(0.0);
        *entry = entry.max(score);
    }
    let mut members: BTreeMap<usize, Vec<&IndexedPlaybook>> = BTreeMap::new();
    for (i, pb) in playbooks.iter().enumerate() {
        let root = uf_find(&mut parent, i);
        if best.contains_key(&root) {
            members.entry(root).or_default().push(pb);
        }
    }
    let mut groups: Vec<PlaybookDuplicateGroup> = members
        .into_iter()
        .map(|(root, mut pbs)| {
            pbs.sort_by(|a, b| keep_order(a, b));
            PlaybookDuplicateGroup {
                score: (best[&root] * 1000.0).round() / 1000.0,
                keep_id: pbs[0].root.id.clone(),
                playbooks: pbs.into_iter().map(duplicate_member).collect(),
            }
        })
        .collect();
    groups.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.keep_id.cmp(&b.keep_id))
    });
    groups
}

fn dependency_view(id: &str, target: Option<&(Node, bool)>) -> PlaybookDependencyView {
    match target {
        Some((node, closed)) => PlaybookDependencyView {
            id: node.id.clone(),
            label: node_label(node),
            kind: node.kind.clone(),
            closed: is_node_closed(node, *closed),
        },
        None => PlaybookDependencyView {
            id: id.to_owned(),
            label: id.to_owned(),
            kind: "unknown".to_owned(),
            closed: true,
        },
    }
}

fn guard_view(id: &str, target: Option<&(Node, bool)>) -> PlaybookGuardView {
    match target {
        Some((node, closed)) => PlaybookGuardView {
            id: node.id.clone(),
            content: node_guard_content(node),
            kind: node.kind.clone(),
            closed: is_node_closed(node, *closed),
        },
        None => PlaybookGuardView {
            id: id.to_owned(),
            content: id.to_owned(),
            kind: "unknown".to_owned(),
            closed: true,
        },
    }
}

fn first_line_label(content: Option<&str>, fallback: &str) -> String {
    if let Some(text) = content.map(str::trim).filter(|s| !s.is_empty()) {
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or(text);
        return truncate_chars(first_line, 160);
    }
    truncate_chars(fallback, 160)
}

fn indexed_playbook_matches_query(pb: &IndexedPlaybook, needle: &str) -> bool {
    if pb.name_lower.contains(needle) {
        return true;
    }
    if pb
        .intent
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    pb.steps.iter().any(|s| {
        s.title.to_ascii_lowercase().contains(needle)
            || s.action.to_ascii_lowercase().contains(needle)
            || s.verify
                .as_deref()
                .is_some_and(|v| v.to_ascii_lowercase().contains(needle))
    })
}

fn lifecycle_sort_rank(lc: &str) -> u8 {
    match lc {
        "active" => 0,
        "stale" => 1,
        _ => 2,
    }
}
