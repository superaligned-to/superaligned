use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::core::access::{Permit, Read};
use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{
    ChannelEdgeGroup, ChannelMode, ChannelSpec, CompositeSchema, prop_matches,
};
use crate::core::rank::canonical_workspace;
use crate::core::search::bm25::query_terms;
use crate::memory::ctxpack::estimate_tokens;
use crate::service::fault::Fault;
use crate::store::port::{StorageLike, StoreError};

use super::MemoryService;
use super::playbooks::{
    CompositeIndex, IndexedPlaybook, MAX_PLAYBOOK_STEPS, format_custom_pairs, format_prop_inline,
    is_node_closed, is_playbook_noise, node_guard_content, node_label, node_recovery_text,
    playbook_domain_terms, prop_str,
};

const DEFAULT_STRUCTURES_LIMIT: usize = 100;
const MAX_STRUCTURES_LIMIT: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StructureListQuery {
    pub channel: Option<String>,
    pub workspace: Option<String>,
    pub q: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureEdgeItemView {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureEdgeSectionView {
    pub label: String,
    pub items: Vec<StructureEdgeItemView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureView {
    pub id: String,
    pub channel: String,
    pub node_type: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub properties: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge_sections: Vec<StructureEdgeSectionView>,
    pub rendered_block: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelStructuresView {
    pub name: String,
    pub mode: ChannelMode,
    pub count: usize,
    pub structures: Vec<StructureView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuresResponse {
    pub graph: String,
    pub channels: Vec<ChannelStructuresView>,
}

#[derive(Clone, Debug)]
pub struct IndexedChannelItem {
    pub root: Node,
    pub name: String,
    pub name_lower: String,
    pub workspace: Option<String>,
    pub lifecycle: String,
    pub stale_reason: Option<String>,
    pub scope_values: BTreeMap<String, String>,
    pub context_values: BTreeMap<String, Vec<String>>,
    pub boost_value: f64,
    pub penalized: bool,
    pub excluded: bool,
    pub alert_text: Option<String>,
    pub header_terms: HashSet<String>,
    pub item_terms: HashSet<String>,
    pub workspace_terms: HashSet<String>,
    pub rendered_block: String,
    pub rendered_chars: usize,
    pub rendered_tokens: usize,
    pub edge_sections: Vec<StructureEdgeSectionView>,
}

#[derive(Clone, Debug)]
pub struct CompiledChannel {
    pub spec: ChannelSpec,
    pub is_composite_channel: bool,
    pub items: Vec<IndexedChannelItem>,
    pub by_id: HashMap<String, usize>,
    pub doc_freq: HashMap<String, usize>,
    pub active_doc_count: usize,
}

#[derive(Clone, Debug)]
pub struct ChannelIndex {
    pub channels: Vec<CompiledChannel>,
    pub composite: Option<Arc<CompositeIndex>>,
    pub approx_bytes: u64,
}

fn prop_f64_any(props: &Map<String, Value>, key: &str) -> Option<f64> {
    props.get(key).and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_i64().map(|i| i as f64))
            .or_else(|| v.as_u64().map(|u| u as f64))
    })
}

fn prop_context_values(props: &Map<String, Value>, key: &str) -> Vec<String> {
    match props.get(key) {
        Some(Value::String(s)) => {
            let trimmed = s.trim().to_ascii_lowercase();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed]
            }
        }
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn node_edge_item_text(node: &Node) -> String {
    if let Some(content) = node
        .content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return content.to_owned();
    }
    let name = prop_str(&node.properties, "name").or_else(|| prop_str(&node.properties, "title"));
    let desc = prop_str(&node.properties, "description")
        .or_else(|| prop_str(&node.properties, "content"))
        .or_else(|| prop_str(&node.properties, "text"))
        .or_else(|| prop_str(&node.properties, "action"))
        .or_else(|| prop_str(&node.properties, "summary"))
        .or_else(|| prop_str(&node.properties, "rule"));
    match (name, desc) {
        (Some(n), Some(d)) if !n.eq_ignore_ascii_case(&d) => format!("{n}: {d}"),
        (_, Some(d)) => d,
        (Some(n), None) => n,
        (None, None) => node.id.clone(),
    }
}

fn collect_domain_terms_from_props(
    props: &Map<String, Value>,
    fields: &[String],
) -> HashSet<String> {
    let mut out = HashSet::new();
    for field in fields {
        match props.get(field) {
            Some(Value::String(s)) => {
                for term in query_terms(s) {
                    if !is_playbook_noise(&term) {
                        out.insert(term);
                    }
                }
            }
            Some(Value::Array(arr)) => {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        for term in query_terms(s) {
                            if !is_playbook_noise(&term) {
                                out.insert(term);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn workspace_terms_of(workspace: Option<&str>) -> HashSet<String> {
    workspace
        .map(|ws| {
            let mut set: HashSet<String> = query_terms(ws).into_iter().collect();
            let norm = canonical_workspace(ws, None);
            for tok in query_terms(&norm) {
                set.insert(tok);
            }
            set
        })
        .unwrap_or_default()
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

fn collect_group_items(
    group: &ChannelEdgeGroup,
    edges: &[Edge],
    targets: &HashMap<String, (Node, bool)>,
) -> Vec<StructureEdgeItemView> {
    let mut items = Vec::new();
    for edge in edges {
        if !group.edges.iter().any(|ek| ek == &edge.kind) {
            continue;
        }
        if let Some((node, row_closed)) = targets.get(&edge.to) {
            let closed = is_node_closed(node, *row_closed);
            if closed && !group.include_closed {
                continue;
            }
            items.push(StructureEdgeItemView {
                id: node.id.clone(),
                kind: node.kind.clone(),
                text: node_edge_item_text(node),
                closed,
            });
        }
    }
    items.sort_by(|a, b| a.text.cmp(&b.text).then_with(|| a.id.cmp(&b.id)));
    items.dedup_by(|a, b| a.id == b.id);
    items
}

fn format_header_status(
    spec: &ChannelSpec,
    root: &Node,
    lifecycle: &str,
    boost_value: f64,
    penalized: bool,
) -> Option<String> {
    if spec.header_status_prop.as_deref() == Some("lifecycle")
        && spec.header_badge_prop.as_deref() == Some("success_count")
    {
        return Some(if lifecycle == "stale" {
            "STALE".to_owned()
        } else if boost_value >= 1.0 {
            format!("VERIFIED {}×", boost_value as i64)
        } else {
            "ACTIVE".to_owned()
        });
    }
    let mut parts = Vec::new();
    if let Some(status_prop) = spec.header_status_prop.as_deref() {
        if let Some(s) = prop_str(&root.properties, status_prop) {
            parts.push(s.to_ascii_uppercase());
        } else if penalized {
            parts.push("ALERT".to_owned());
        }
    }
    if let Some(badge_prop) = spec.header_badge_prop.as_deref() {
        if let Some(val) = root.properties.get(badge_prop) {
            if let Some(i) = val.as_i64() {
                parts.push(format!("{badge_prop}: {i}"));
            } else if let Some(f) = val.as_f64() {
                parts.push(format!("{badge_prop}: {f:.2}"));
            } else if let Some(s) = format_prop_inline(val) {
                parts.push(format!("{badge_prop}: {s}"));
            }
        }
    } else if let Some(boost_prop) = spec.boost_prop.as_deref()
        && let Some(val) = root.properties.get(boost_prop)
    {
        if let Some(i) = val.as_i64() {
            if i > 0 {
                parts.push(format!("{boost_prop}: {i}"));
            }
        } else if let Some(f) = val.as_f64() {
            parts.push(format!("{boost_prop}: {f:.2}"));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" | "))
    }
}

struct GenericRenderArgs<'a> {
    spec: &'a ChannelSpec,
    root: &'a Node,
    name: &'a str,
    workspace: Option<&'a str>,
    lifecycle: &'a str,
    boost_value: f64,
    penalized: bool,
    alert_text: Option<&'a str>,
    chain: &'a [String],
    step_nodes: &'a HashMap<String, Node>,
    edges_by_src: &'a HashMap<String, Vec<Edge>>,
    targets: &'a HashMap<String, (Node, bool)>,
    root_sections: &'a [StructureEdgeSectionView],
}

fn render_generic_block(args: &GenericRenderArgs<'_>) -> String {
    let spec = args.spec;
    let kind_upper = args.root.kind.to_ascii_uppercase();
    let mut header_parts = vec![format!("{kind_upper}: {}", args.name)];
    if let Some(status) = format_header_status(
        spec,
        args.root,
        args.lifecycle,
        args.boost_value,
        args.penalized,
    ) {
        header_parts.push(status);
    }
    if let Some(ws) = args.workspace {
        header_parts.push(format!("workspace: {ws}"));
    }
    for ctx_field in &spec.context_fields {
        if ctx_field == "workspace" {
            continue;
        }
        if let Some(val) = args
            .root
            .properties
            .get(ctx_field)
            .and_then(format_prop_inline)
        {
            header_parts.push(format!("{ctx_field}: {val}"));
        }
    }

    let mut standard_root_keys: HashSet<&str> = HashSet::from([
        "name",
        "intent",
        "description",
        "body",
        "summary",
        "rule",
        "workspace",
        "lifecycle",
        "stale_reason",
        "last_verified_at",
        "success_count",
        "failure_count",
        "last_agent",
    ]);
    for f in &spec.match_fields {
        standard_root_keys.insert(f.as_str());
    }
    for f in &spec.scope_fields {
        standard_root_keys.insert(f.as_str());
    }
    for f in &spec.context_fields {
        standard_root_keys.insert(f.as_str());
    }
    for opt in [
        spec.boost_prop.as_deref(),
        spec.alert_prop.as_deref(),
        spec.header_status_prop.as_deref(),
        spec.header_badge_prop.as_deref(),
        spec.penalty_when.as_ref().map(|p| p.prop.as_str()),
        spec.exclude_when.as_ref().map(|p| p.prop.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        standard_root_keys.insert(opt);
    }
    let mut root_custom = Map::new();
    for (k, v) in &args.root.properties {
        if !standard_root_keys.contains(k.as_str()) {
            root_custom.insert(k.clone(), v.clone());
        }
    }
    for pair in format_custom_pairs(&root_custom) {
        header_parts.push(pair);
    }

    let mut lines = Vec::new();
    lines.push(format!("[{}]", header_parts.join(" | ")));

    if args.penalized && spec.alert_prop.as_deref() == Some("stale_reason") {
        let reason = args.alert_text.unwrap_or("Marked stale");
        lines.push(format!("⚠ {reason} — verify before running"));
    } else if let Some(alert) = args.alert_text {
        lines.push(format!("⚠ {alert}"));
    }

    if let Some(intent) = prop_str(&args.root.properties, "intent") {
        lines.push(format!("Intent: {intent}"));
    } else if let Some(desc) = prop_str(&args.root.properties, "description")
        .or_else(|| prop_str(&args.root.properties, "rule"))
        .or_else(|| prop_str(&args.root.properties, "body"))
        .or_else(|| prop_str(&args.root.properties, "summary"))
        && !desc.eq_ignore_ascii_case(args.name)
    {
        lines.push(desc);
    }

    let mut root_dedup_ids: HashMap<String, HashSet<String>> = HashMap::new();
    let mut root_dedup_texts: HashMap<String, HashSet<String>> = HashMap::new();

    if spec.mode == ChannelMode::SubgraphChain {
        for (grp, sec) in spec.edge_groups.iter().zip(args.root_sections.iter()) {
            if sec.items.is_empty() {
                continue;
            }
            let id_set = root_dedup_ids.entry(grp.label.clone()).or_default();
            let text_set = root_dedup_texts.entry(grp.label.clone()).or_default();
            for item in &sec.items {
                if grp.dedup_root {
                    id_set.insert(item.id.clone());
                }
                if text_set.insert(item.text.clone()) {
                    lines.push(format!("   {}: {}", grp.label, item.text));
                }
            }
        }

        let title_prop = spec.item_title_prop.as_deref().unwrap_or("title");
        let body_prop = spec.item_body_prop.as_deref().unwrap_or("action");
        let mut standard_item_keys: HashSet<&str> = HashSet::from([title_prop, body_prop, "order"]);
        for sf in &spec.item_subfields {
            standard_item_keys.insert(sf.as_str());
        }

        for (idx, step_id) in args.chain.iter().enumerate() {
            let Some(step) = args.step_nodes.get(step_id) else {
                continue;
            };
            let title = prop_str(&step.properties, title_prop).unwrap_or_else(|| node_label(step));
            let body = prop_str(&step.properties, body_prop).unwrap_or_default();
            let num = idx + 1;
            if body.is_empty() {
                lines.push(format!("{num}. {title}"));
            } else {
                lines.push(format!("{num}. {title}: {body}"));
            }

            let mut defer_on_failure = false;
            for sf in &spec.item_subfields {
                if sf == "on_failure" {
                    defer_on_failure = true;
                    continue;
                }
                if let Some(val) = step.properties.get(sf).and_then(format_prop_inline) {
                    lines.push(format!("   {sf}: {val}"));
                }
            }

            let mut item_custom = Map::new();
            for (k, v) in &step.properties {
                if !standard_item_keys.contains(k.as_str()) {
                    item_custom.insert(k.clone(), v.clone());
                }
            }
            let custom_pairs = format_custom_pairs(&item_custom);
            if !custom_pairs.is_empty() {
                lines.push(format!("   {}", custom_pairs.join(", ")));
            }

            let step_edges = args.edges_by_src.get(step_id);
            let mut recovery_from_edge: Option<String> = None;
            if let Some(edges) = step_edges {
                for grp in &spec.edge_groups {
                    if defer_on_failure && grp.label == "on_failure" {
                        for edge in edges {
                            if grp.edges.iter().any(|ek| ek == &edge.kind)
                                && recovery_from_edge.is_none()
                                && let Some((target_node, closed)) = args.targets.get(&edge.to)
                                && (grp.include_closed || !is_node_closed(target_node, *closed))
                            {
                                recovery_from_edge = Some(node_recovery_text(target_node));
                            }
                        }
                        continue;
                    }
                    let mut seen_texts: HashSet<String> = HashSet::new();
                    for item in collect_group_items(grp, edges, args.targets) {
                        if grp.dedup_root {
                            let in_root_id = root_dedup_ids
                                .get(&grp.label)
                                .is_some_and(|s| s.contains(&item.id));
                            let in_root_text = root_dedup_texts
                                .get(&grp.label)
                                .is_some_and(|s| s.contains(&item.text));
                            if in_root_id || in_root_text {
                                continue;
                            }
                        }
                        if seen_texts.insert(item.text.clone()) {
                            lines.push(format!("   {}: {}", grp.label, item.text));
                        }
                    }
                }
            }
            if defer_on_failure
                && let Some(on_failure) =
                    prop_str(&step.properties, "on_failure").or(recovery_from_edge)
            {
                lines.push(format!("   on_failure: {on_failure}"));
            }
        }
    } else {
        for sec in args.root_sections {
            if sec.items.is_empty() {
                continue;
            }
            lines.push(format!("{}:", sec.label));
            for item in &sec.items {
                lines.push(format!("- {}", item.text));
            }
        }
    }

    lines.join("\n")
}

fn channel_matches_composite(spec: &ChannelSpec, comp: &CompositeSchema) -> bool {
    spec.mode == ChannelMode::SubgraphChain
        && spec.root_types == comp.root_types
        && spec.entry_edges == comp.entry_edges
        && spec.sequence_edges == comp.sequence_edges
        && spec.match_fields == ["name", "intent"]
        && spec.scope_fields == ["workspace"]
        && spec.context_fields.is_empty()
        && spec.boost_prop.as_deref() == Some("success_count")
        && spec.header_status_prop.as_deref() == Some("lifecycle")
        && spec.header_badge_prop.as_deref() == Some("success_count")
}

fn compiled_channel_from_composite(spec: ChannelSpec, comp: &CompositeIndex) -> CompiledChannel {
    let mut items = Vec::with_capacity(comp.playbooks.len());
    let mut by_id = HashMap::with_capacity(comp.playbooks.len());
    for (idx, pb) in comp.playbooks.iter().enumerate() {
        let item = indexed_item_from_playbook(&spec, pb);
        by_id.insert(item.root.id.clone(), idx);
        items.push(item);
    }
    CompiledChannel {
        spec,
        is_composite_channel: true,
        items,
        by_id,
        doc_freq: comp.doc_freq.clone(),
        active_doc_count: comp.active_doc_count,
    }
}

fn indexed_item_from_playbook(spec: &ChannelSpec, pb: &IndexedPlaybook) -> IndexedChannelItem {
    let mut scope_values = BTreeMap::new();
    if let Some(ws) = &pb.workspace {
        scope_values.insert("workspace".to_owned(), ws.to_ascii_lowercase());
    }
    let penalized = spec
        .penalty_when
        .as_ref()
        .is_some_and(|pm| prop_matches(&pb.root.properties, pm))
        || pb.lifecycle == "stale";
    let excluded = spec
        .exclude_when
        .as_ref()
        .is_some_and(|pm| prop_matches(&pb.root.properties, pm))
        || pb.lifecycle == "dormant";
    let mut edge_sections = Vec::new();
    if !pb.guards.is_empty() {
        edge_sections.push(StructureEdgeSectionView {
            label: "guard".to_owned(),
            items: pb
                .guards
                .iter()
                .map(|g| StructureEdgeItemView {
                    id: g.id.clone(),
                    kind: g.kind.clone(),
                    text: g.content.clone(),
                    closed: g.closed,
                })
                .collect(),
        });
    }
    IndexedChannelItem {
        root: pb.root.clone(),
        name: pb.name.clone(),
        name_lower: pb.name_lower.clone(),
        workspace: pb.workspace.clone(),
        lifecycle: pb.lifecycle.clone(),
        stale_reason: pb.stale_reason.clone(),
        scope_values,
        context_values: BTreeMap::new(),
        boost_value: pb.success_count as f64,
        penalized,
        excluded,
        alert_text: pb.stale_reason.clone(),
        header_terms: pb.header_terms.clone(),
        item_terms: pb.step_terms.clone(),
        workspace_terms: pb.workspace_terms.clone(),
        rendered_block: pb.rendered_block.clone(),
        rendered_chars: pb.rendered_chars,
        rendered_tokens: pb.rendered_tokens,
        edge_sections,
    }
}

async fn build_generic_channel<S: StorageLike>(
    storage: &S,
    spec: ChannelSpec,
    composite_spec: Option<&CompositeSchema>,
) -> Result<(CompiledChannel, u64), StoreError> {
    let is_composite_channel =
        composite_spec.is_some_and(|cs| spec.root_types.iter().any(|rt| cs.is_root_type(rt)));
    let all_roots = storage.nodes_by_types(&spec.root_types).await?;
    if all_roots.is_empty() {
        return Ok((
            CompiledChannel {
                spec,
                is_composite_channel,
                items: Vec::new(),
                by_id: HashMap::new(),
                doc_freq: HashMap::new(),
                active_doc_count: 0,
            },
            0,
        ));
    }

    let root_ids: Vec<String> = all_roots.iter().map(|n| n.id.clone()).collect();
    let root_id_set: HashSet<&str> = root_ids.iter().map(String::as_str).collect();

    let mut entry_by_root: HashMap<String, Vec<Edge>> = HashMap::new();
    let mut sequence_edges_by_src: HashMap<String, Vec<Edge>> = HashMap::new();
    let mut discovered_steps: BTreeSet<String> = BTreeSet::new();

    if spec.mode == ChannelMode::SubgraphChain && !spec.entry_edges.is_empty() {
        let chain_edges = storage
            .composite_step_edges(
                &root_ids,
                &spec.entry_edges,
                &spec.sequence_edges,
                MAX_PLAYBOOK_STEPS,
            )
            .await?;
        for edge in chain_edges {
            if spec.entry_edges.iter().any(|k| k == &edge.kind)
                && root_id_set.contains(edge.from.as_str())
            {
                discovered_steps.insert(edge.to.clone());
                entry_by_root
                    .entry(edge.from.clone())
                    .or_default()
                    .push(edge.clone());
            }
            if spec.sequence_edges.iter().any(|k| k == &edge.kind) {
                discovered_steps.insert(edge.to.clone());
                sequence_edges_by_src
                    .entry(edge.from.clone())
                    .or_default()
                    .push(edge);
            }
        }
    }

    let step_ids_vec: Vec<String> = discovered_steps.iter().cloned().collect();
    let mut aux_srcs: BTreeSet<String> = root_ids.iter().cloned().collect();
    for sid in &step_ids_vec {
        aux_srcs.insert(sid.clone());
    }
    let aux_srcs_vec: Vec<String> = aux_srcs.into_iter().collect();

    let mut aux_edge_types_set: BTreeSet<String> = BTreeSet::new();
    for grp in &spec.edge_groups {
        for ek in &grp.edges {
            aux_edge_types_set.insert(ek.clone());
        }
    }
    let aux_edge_types: Vec<String> = aux_edge_types_set.into_iter().collect();

    let (step_nodes_vec, aux_edges) = tokio::try_join!(
        async {
            if step_ids_vec.is_empty() {
                Ok(Vec::new())
            } else {
                storage.nodes_by_ids(&step_ids_vec).await
            }
        },
        async {
            if aux_edge_types.is_empty() {
                Ok(Vec::new())
            } else {
                storage
                    .edges_from_types(&aux_srcs_vec, &aux_edge_types)
                    .await
            }
        }
    )?;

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

    let mut items = Vec::with_capacity(all_roots.len());
    let mut by_id = HashMap::with_capacity(all_roots.len());
    let mut doc_freq: HashMap<String, usize> = HashMap::new();
    let mut active_doc_count = 0usize;
    let mut approx_bytes = 0u64;

    let title_prop = spec.item_title_prop.as_deref().unwrap_or("title");
    let body_prop = spec.item_body_prop.as_deref().unwrap_or("action");

    for root in all_roots {
        let mut chain: Vec<String> = Vec::new();
        if spec.mode == ChannelMode::SubgraphChain {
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
                    candidates.sort_by(|a, b| {
                        step_sort_key(step_nodes.get(&a.to), a)
                            .cmp(&step_sort_key(step_nodes.get(&b.to), b))
                    });
                    cur = candidates[0].to.clone();
                }
            }
            if is_composite_channel && chain.is_empty() && !spec.entry_edges.is_empty() {
                continue;
            }
        }

        let root_edges = edges_by_src.get(&root.id).map(Vec::as_slice).unwrap_or(&[]);
        let mut root_sections = Vec::with_capacity(spec.edge_groups.len());
        let mut item_terms: HashSet<String> = HashSet::new();
        for grp in &spec.edge_groups {
            let group_items = collect_group_items(grp, root_edges, &targets);
            for gi in &group_items {
                for term in playbook_domain_terms(&gi.text) {
                    item_terms.insert(term);
                }
            }
            root_sections.push(StructureEdgeSectionView {
                label: grp.label.clone(),
                items: group_items,
            });
        }

        for sid in &chain {
            if let Some(step) = step_nodes.get(sid) {
                if let Some(t) = prop_str(&step.properties, title_prop) {
                    for term in playbook_domain_terms(&t) {
                        item_terms.insert(term);
                    }
                }
                if let Some(b) = prop_str(&step.properties, body_prop) {
                    for term in playbook_domain_terms(&b) {
                        item_terms.insert(term);
                    }
                }
            }
        }

        let name = prop_str(&root.properties, "name")
            .or_else(|| prop_str(&root.properties, "title"))
            .unwrap_or_else(|| node_label(&root));
        let name_lower = name.trim().to_ascii_lowercase();
        let workspace = prop_str(&root.properties, "workspace");
        let lifecycle = spec
            .header_status_prop
            .as_deref()
            .and_then(|p| prop_str(&root.properties, p))
            .or_else(|| prop_str(&root.properties, "lifecycle"))
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "active".to_owned());
        let alert_text = spec
            .alert_prop
            .as_deref()
            .and_then(|p| prop_str(&root.properties, p));
        let stale_reason =
            prop_str(&root.properties, "stale_reason").or_else(|| alert_text.clone());

        let mut scope_values = BTreeMap::new();
        for sf in &spec.scope_fields {
            if let Some(val) = prop_str(&root.properties, sf) {
                scope_values.insert(sf.clone(), val.to_ascii_lowercase());
            }
        }
        let mut context_values = BTreeMap::new();
        for cf in &spec.context_fields {
            let vals = prop_context_values(&root.properties, cf);
            if !vals.is_empty() {
                context_values.insert(cf.clone(), vals);
            }
        }

        let boost_value = spec
            .boost_prop
            .as_deref()
            .and_then(|p| prop_f64_any(&root.properties, p))
            .unwrap_or(0.0);
        let penalized = spec
            .penalty_when
            .as_ref()
            .is_some_and(|pm| prop_matches(&root.properties, pm));
        let excluded = spec
            .exclude_when
            .as_ref()
            .is_some_and(|pm| prop_matches(&root.properties, pm));

        let mut header_terms =
            collect_domain_terms_from_props(&root.properties, &spec.match_fields);
        if header_terms.is_empty() {
            header_terms = playbook_domain_terms(&name);
        }
        let workspace_terms = workspace_terms_of(workspace.as_deref());

        if !excluded {
            active_doc_count += 1;
            let mut doc_terms: HashSet<&str> = HashSet::new();
            for t in &header_terms {
                if !workspace_terms.contains(t) {
                    doc_terms.insert(t.as_str());
                }
            }
            for t in &item_terms {
                if !workspace_terms.contains(t) {
                    doc_terms.insert(t.as_str());
                }
            }
            for t in doc_terms {
                *doc_freq.entry(t.to_owned()).or_insert(0) += 1;
            }
        }

        let rendered_block = render_generic_block(&GenericRenderArgs {
            spec: &spec,
            root: &root,
            name: &name,
            workspace: workspace.as_deref(),
            lifecycle: &lifecycle,
            boost_value,
            penalized,
            alert_text: alert_text.as_deref(),
            chain: &chain,
            step_nodes: &step_nodes,
            edges_by_src: &edges_by_src,
            targets: &targets,
            root_sections: &root_sections,
        });
        let rendered_chars = rendered_block.chars().count();
        let rendered_tokens = estimate_tokens(&rendered_block);

        approx_bytes = approx_bytes
            .saturating_add(768)
            .saturating_add((rendered_block.len() as u64).saturating_mul(2));

        let idx = items.len();
        by_id.insert(root.id.clone(), idx);
        items.push(IndexedChannelItem {
            root,
            name,
            name_lower,
            workspace,
            lifecycle,
            stale_reason,
            scope_values,
            context_values,
            boost_value,
            penalized,
            excluded,
            alert_text,
            header_terms,
            item_terms,
            workspace_terms,
            rendered_block,
            rendered_chars,
            rendered_tokens,
            edge_sections: root_sections
                .into_iter()
                .filter(|s| !s.items.is_empty())
                .collect(),
        });
    }

    let _ = node_guard_content;
    Ok((
        CompiledChannel {
            spec,
            is_composite_channel,
            items,
            by_id,
            doc_freq,
            active_doc_count,
        },
        approx_bytes,
    ))
}

impl ChannelIndex {
    pub async fn build<S: StorageLike>(
        storage: &S,
        channel_specs: &[ChannelSpec],
        composite_spec: Option<&CompositeSchema>,
    ) -> Result<Self, StoreError> {
        let composite = match composite_spec {
            Some(spec) => Some(Arc::new(CompositeIndex::build(storage, spec).await?)),
            None => None,
        };
        let mut approx_bytes = composite.as_ref().map_or(0, |c| c.approx_bytes);
        let mut channels = Vec::with_capacity(channel_specs.len());

        for spec in channel_specs {
            if let (Some(cs), Some(comp)) = (composite_spec, composite.as_deref())
                && channel_matches_composite(spec, cs)
            {
                channels.push(compiled_channel_from_composite(spec.clone(), comp));
                continue;
            }
            let (compiled, bytes) =
                build_generic_channel(storage, spec.clone(), composite_spec).await?;
            approx_bytes = approx_bytes.saturating_add(bytes);
            channels.push(compiled);
        }

        channels.sort_by(|a, b| {
            b.spec
                .priority
                .cmp(&a.spec.priority)
                .then_with(|| a.spec.name.cmp(&b.spec.name))
        });

        Ok(Self {
            channels,
            composite,
            approx_bytes,
        })
    }
}

impl<S: StorageLike + 'static> MemoryService<S> {
    pub(crate) async fn channel_index(&self) -> Result<Option<Arc<ChannelIndex>>, Fault> {
        self.projections.channels(&*self.storage).await
    }

    pub async fn list_structures(
        &self,
        permit: Permit<'_, Read>,
        query: &StructureListQuery,
    ) -> Result<StructuresResponse, Fault> {
        self.check_graph(permit)?;
        let graph = self.graph().as_str().to_owned();
        let Some(index) = self.channel_index().await? else {
            return Ok(StructuresResponse {
                graph,
                channels: Vec::new(),
            });
        };

        let limit = query
            .limit
            .unwrap_or(DEFAULT_STRUCTURES_LIMIT)
            .clamp(1, MAX_STRUCTURES_LIMIT);
        let channel_filter = query
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let ws_target = query
            .workspace
            .as_deref()
            .map(|w| canonical_workspace(w, None))
            .filter(|s| !s.is_empty());
        let q_lower = query
            .q
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let mut out_channels = Vec::new();
        for ch in &index.channels {
            if let Some(want) = channel_filter
                && ch.spec.name != want
            {
                continue;
            }
            let mut matched: Vec<StructureView> = Vec::new();
            for item in &ch.items {
                if let Some(target_ws) = ws_target.as_deref() {
                    let item_ws = item
                        .workspace
                        .as_deref()
                        .map(|w| canonical_workspace(w, None));
                    if item_ws.as_deref() != Some(target_ws) {
                        continue;
                    }
                }
                if let Some(needle) = q_lower.as_deref()
                    && !item.name_lower.contains(needle)
                    && !item.rendered_block.to_ascii_lowercase().contains(needle)
                {
                    continue;
                }
                matched.push(StructureView {
                    id: item.root.id.clone(),
                    channel: ch.spec.name.clone(),
                    node_type: item.root.kind.clone(),
                    name: item.name.clone(),
                    workspace: item.workspace.clone(),
                    properties: item.root.properties.clone(),
                    edge_sections: item.edge_sections.clone(),
                    rendered_block: item.rendered_block.clone(),
                });
                if matched.len() >= limit {
                    break;
                }
            }
            out_channels.push(ChannelStructuresView {
                name: ch.spec.name.clone(),
                mode: ch.spec.mode,
                count: matched.len(),
                structures: matched,
            });
        }

        Ok(StructuresResponse {
            graph,
            channels: out_channels,
        })
    }
}
