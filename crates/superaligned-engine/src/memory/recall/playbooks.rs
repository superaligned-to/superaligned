use std::collections::{BTreeSet, HashMap, HashSet};

use crate::core::entity_alias::AliasTable;
use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::CompositeSchema;
use crate::core::rank::canonical_workspace;
use crate::core::search::bm25::{is_acknowledgement_prompt, query_terms};
use crate::memory::ctxpack::estimate_tokens;
use crate::memory::recall::{RecallRequest, RecallResult};
use crate::service::fault::Fault;
use crate::service::service::MemoryService;
use crate::service::service::playbooks::{
    is_node_closed, load_step_chains_batched, node_guard_content, node_label, playbook_lifecycle,
    prop_i64, prop_str,
};
use crate::store::port::StorageLike;

const MAX_RECALL_PLAYBOOKS: usize = 2;

struct ScoredPlaybook {
    root: Node,
    step_ids: Vec<String>,
    lifecycle: String,
    success_count: i64,
    score: f64,
}

fn collect_terms(texts: &[Option<&str>]) -> HashSet<String> {
    let mut out = HashSet::new();
    for text in texts.iter().flatten() {
        for term in query_terms(text) {
            out.insert(term);
        }
    }
    out
}

fn score_playbook(
    q_terms: &HashSet<String>,
    root: &Node,
    step_ids: &[String],
    step_nodes: &HashMap<String, Node>,
    target_ws: Option<&str>,
    aliases: Option<&AliasTable>,
) -> Option<(f64, String, i64)> {
    let name = prop_str(&root.properties, "name");
    let intent = prop_str(&root.properties, "intent");
    let header_terms = collect_terms(&[name.as_deref(), intent.as_deref()]);

    let mut step_terms: HashSet<String> = HashSet::new();
    for sid in step_ids {
        let Some(step) = step_nodes.get(sid) else {
            continue;
        };
        if let Some(title) = prop_str(&step.properties, "title") {
            for term in query_terms(&title) {
                step_terms.insert(term);
            }
        }
        if let Some(action) = prop_str(&step.properties, "action") {
            for term in query_terms(&action) {
                step_terms.insert(term);
            }
        }
    }

    let mut header_hits = 0usize;
    let mut union_hits = 0usize;
    for term in q_terms {
        let in_header = header_terms.contains(term);
        let in_steps = step_terms.contains(term);
        if in_header {
            header_hits += 1;
        }
        if in_header || in_steps {
            union_hits += 1;
        }
    }

    if union_hits == 0 {
        return None;
    }

    let q_len = q_terms.len();
    let coverage = union_hits as f64 / q_len as f64;
    let meaningful = if q_len == 1 {
        header_hits >= 1
    } else {
        (union_hits >= 2 && coverage >= 0.34)
            || header_hits >= 2
            || (header_hits >= 1 && coverage >= 0.5)
    };
    if !meaningful {
        return None;
    }

    let step_only_hits = union_hits.saturating_sub(header_hits);
    let mut score = (header_hits as f64 * 2.5 + step_only_hits as f64) / q_len as f64;

    if let (Some(target), Some(pb_ws)) = (target_ws, prop_str(&root.properties, "workspace")) {
        let norm_ws = canonical_workspace(&pb_ws, aliases);
        if !norm_ws.is_empty() && norm_ws == target {
            score *= 1.3;
        }
    }

    let lifecycle = playbook_lifecycle(root);
    let success_count = prop_i64(&root.properties, "success_count");
    if lifecycle == "stale" {
        score *= 0.65;
    } else {
        let boost = 1.0 + 0.15 * ((success_count.max(0) as f64) + 1.0).ln();
        score *= boost;
    }

    Some((score, lifecycle, success_count))
}

fn render_playbook_block(
    spec: &CompositeSchema,
    pb: &ScoredPlaybook,
    step_nodes: &HashMap<String, Node>,
    edges_by_src: &HashMap<String, Vec<Edge>>,
    targets: &HashMap<String, (Node, bool)>,
) -> String {
    let kind_upper = pb.root.kind.to_ascii_uppercase();
    let name = prop_str(&pb.root.properties, "name").unwrap_or_else(|| node_label(&pb.root));
    let status = if pb.lifecycle == "stale" {
        "STALE".to_owned()
    } else if pb.success_count > 0 {
        format!("VERIFIED {}×", pb.success_count)
    } else {
        "ACTIVE".to_owned()
    };
    let ws_suffix = prop_str(&pb.root.properties, "workspace")
        .map(|ws| format!(" | workspace: {ws}"))
        .unwrap_or_default();

    let mut lines = Vec::new();
    lines.push(format!("[{kind_upper}: {name} | {status}{ws_suffix}]"));

    if pb.lifecycle == "stale" {
        let reason = prop_str(&pb.root.properties, "stale_reason")
            .unwrap_or_else(|| "Marked stale".to_owned());
        lines.push(format!("⚠ {reason} — verify before running"));
    }

    if let Some(intent) = prop_str(&pb.root.properties, "intent") {
        lines.push(format!("Intent: {intent}"));
    }

    if let Some(root_edges) = edges_by_src.get(&pb.root.id) {
        let mut root_guards = collect_active_guards(spec, root_edges, targets);
        root_guards.sort();
        root_guards.dedup();
        for guard in root_guards {
            lines.push(format!("   guard: {guard}"));
        }
    }

    for (idx, step_id) in pb.step_ids.iter().enumerate() {
        let Some(step) = step_nodes.get(step_id) else {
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
        let step_edges = edges_by_src.get(step_id);
        let mut recovery_from_edge: Option<String> = None;
        if let Some(edges) = step_edges {
            let mut guards = collect_active_guards(spec, edges, targets);
            guards.sort();
            guards.dedup();
            for guard in guards {
                lines.push(format!("   guard: {guard}"));
            }
            for edge in edges {
                if spec.is_recovery_edge(&edge.kind)
                    && recovery_from_edge.is_none()
                    && let Some((target_node, closed)) = targets.get(&edge.to)
                    && !is_node_closed(target_node, *closed)
                {
                    recovery_from_edge = Some(node_guard_content(target_node));
                }
            }
        }
        if let Some(on_failure) = prop_str(&step.properties, "on_failure").or(recovery_from_edge) {
            lines.push(format!("   on_failure: {on_failure}"));
        }
    }

    lines.join("\n")
}

fn collect_active_guards(
    spec: &CompositeSchema,
    edges: &[Edge],
    targets: &HashMap<String, (Node, bool)>,
) -> Vec<String> {
    let mut guards = Vec::new();
    for edge in edges {
        if !spec.is_guard_edge(&edge.kind) {
            continue;
        }
        if let Some((node, row_closed)) = targets.get(&edge.to)
            && !is_node_closed(node, *row_closed)
        {
            guards.push(node_guard_content(node));
        }
    }
    guards
}

pub(crate) async fn attach_playbooks<S: StorageLike + 'static>(
    svc: &MemoryService<S>,
    rreq: &RecallRequest,
    aliases: Option<&AliasTable>,
    include_playbooks: Option<bool>,
    include_context: bool,
    result: &mut RecallResult,
) -> Result<(), Fault> {
    if include_playbooks == Some(false) {
        return Ok(());
    }
    let Some(spec) = svc.ontology().schema.composite_spec() else {
        return Ok(());
    };
    if is_acknowledgement_prompt(&rreq.prompt) {
        return Ok(());
    }
    let q_terms: HashSet<String> = query_terms(&rreq.prompt).into_iter().collect();
    if q_terms.is_empty() {
        return Ok(());
    }

    let target_ws = rreq
        .workspace
        .as_deref()
        .map(|w| canonical_workspace(w, aliases))
        .filter(|s| !s.is_empty());

    let all_roots = svc.storage().nodes_by_types(&spec.root_types).await?;
    let candidate_roots: Vec<Node> = all_roots
        .into_iter()
        .filter(|root| {
            if playbook_lifecycle(root) == "dormant" {
                return false;
            }
            if rreq.strict_workspace
                && let Some(target) = target_ws.as_deref()
                && let Some(pb_ws) = prop_str(&root.properties, "workspace")
            {
                let norm = canonical_workspace(&pb_ws, aliases);
                if !norm.is_empty() && norm != target {
                    return false;
                }
            }
            true
        })
        .collect();
    if candidate_roots.is_empty() {
        return Ok(());
    }

    let root_ids: Vec<String> = candidate_roots.iter().map(|n| n.id.clone()).collect();
    let mut loaded = load_step_chains_batched(svc.storage(), &spec, &root_ids).await?;

    let mut scored: Vec<ScoredPlaybook> = Vec::new();
    for root in candidate_roots {
        let step_ids = loaded.chains_by_root.remove(&root.id).unwrap_or_default();
        if let Some((score, lifecycle, success_count)) = score_playbook(
            &q_terms,
            &root,
            &step_ids,
            &loaded.step_nodes,
            target_ws.as_deref(),
            aliases,
        ) {
            scored.push(ScoredPlaybook {
                root,
                step_ids,
                lifecycle,
                success_count,
                score,
            });
        }
    }
    if scored.is_empty() {
        return Ok(());
    }

    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| (a.lifecycle != "active").cmp(&(b.lifecycle != "active")))
            .then_with(|| b.success_count.cmp(&a.success_count))
            .then_with(|| a.root.id.cmp(&b.root.id))
    });
    scored.truncate(MAX_RECALL_PLAYBOOKS);

    if !include_context {
        result.playbook_ids = scored.into_iter().map(|pb| pb.root.id).collect();
        return Ok(());
    }

    let mut edge_types: BTreeSet<String> = BTreeSet::new();
    for k in &spec.guard_edges {
        edge_types.insert(k.clone());
    }
    for k in &spec.recovery_edges {
        edge_types.insert(k.clone());
    }
    let edge_types_vec: Vec<String> = edge_types.into_iter().collect();

    let mut winner_srcs: BTreeSet<String> = BTreeSet::new();
    for pb in &scored {
        winner_srcs.insert(pb.root.id.clone());
        for sid in &pb.step_ids {
            winner_srcs.insert(sid.clone());
        }
    }
    let winner_srcs_vec: Vec<String> = winner_srcs.into_iter().collect();

    let aux_edges = if edge_types_vec.is_empty() {
        Vec::new()
    } else {
        svc.storage()
            .edges_from_types(&winner_srcs_vec, &edge_types_vec)
            .await?
    };

    let target_ids: Vec<String> = aux_edges
        .iter()
        .map(|e| e.to.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let targets: HashMap<String, (Node, bool)> = svc
        .storage()
        .latest_nodes_by_ids(&target_ids)
        .await?
        .into_iter()
        .map(|(n, closed)| (n.id.clone(), (n, closed)))
        .collect();

    let mut edges_by_src: HashMap<String, Vec<Edge>> = HashMap::new();
    for edge in aux_edges {
        edges_by_src
            .entry(edge.from.clone())
            .or_default()
            .push(edge);
    }

    let budget_chars = usize::try_from(rreq.budget_chars.max(0)).unwrap_or(0);
    let budget_tokens = usize::try_from(rreq.budget_tokens.max(0)).unwrap_or(0);
    let mut added_any = false;

    for pb in &scored {
        let block = render_playbook_block(&spec, pb, &loaded.step_nodes, &edges_by_src, &targets);
        let candidate = if result.context.is_empty() {
            block
        } else {
            format!("{}\n\n---\n\n{block}", result.context)
        };
        let chars_ok = candidate.chars().count() <= budget_chars;
        let tokens_ok = estimate_tokens(&candidate) <= budget_tokens;
        if chars_ok && tokens_ok {
            result.context = candidate;
            result.playbook_ids.push(pb.root.id.clone());
            added_any = true;
        } else {
            result.truncated = true;
        }
    }

    if added_any {
        result.telemetry.tokens_injected = estimate_tokens(&result.context);
    }

    Ok(())
}
