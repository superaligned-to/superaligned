use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

use crate::hash::{
    canonical_json_string, canonical_opt_instant, compute_content_hash, normalized_entity_name,
    sha256_hex,
};

#[derive(Clone, Debug)]
pub struct SnapshotFilter {
    pub include_candidates: bool,
    pub include_history: bool,
    pub now: DateTime<Utc>,
}

impl Default for SnapshotFilter {
    fn default() -> Self {
        Self {
            include_candidates: false,
            include_history: false,
            now: Utc::now(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreparedNode {
    pub local_id: String,
    pub kind: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
    pub dedup_key: EntityDedupKey,
}

#[derive(Clone, Debug)]
pub struct PreparedMemory {
    pub local_id: String,
    pub kind: String,
    pub content: String,
    pub content_hash: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
    pub is_current: bool,
}

#[derive(Clone, Debug)]
pub struct PreparedEdge {
    pub local_id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub properties: Map<String, Value>,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
    pub provenance: Map<String, Value>,
}

#[derive(Clone, Debug, Default)]
pub struct PreparedGraphData {
    pub entities: Vec<PreparedNode>,
    pub memories: Vec<PreparedMemory>,
    pub edges: Vec<PreparedEdge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EntityDedupKey {
    PlaybookUpsert {
        kind: String,
        name: String,
        workspace: String,
    },
    ByName {
        kind: String,
        name: String,
    },
    ByDedupKey {
        kind: String,
        dedup_key: String,
    },
    Exact {
        kind: String,
        props_json: String,
        valid_at: Option<String>,
        invalid_at: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EdgeDedupKey {
    pub kind: String,
    pub from: String,
    pub to: String,
    pub props_json: String,
    pub valid_at: Option<String>,
    pub invalid_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphDiff {
    pub local_entities: usize,
    pub already_on_cloud_entities: usize,
    pub new_entities: usize,
    pub local_memories: usize,
    pub already_on_cloud_memories: usize,
    pub new_memories: usize,
    pub local_edges: usize,
    pub already_on_cloud_edges: usize,
    pub new_edges: usize,
}

#[must_use]
pub fn is_derived_record(raw: &Value) -> bool {
    raw.get("provenance")
        .and_then(Value::as_object)
        .is_some_and(|p| p.contains_key("derived"))
}

#[must_use]
pub fn is_links_mirror_edge(raw: &Value) -> bool {
    raw.get("provenance")
        .and_then(Value::as_object)
        .and_then(|p| p.get("field"))
        .and_then(Value::as_str)
        == Some("links")
}

#[must_use]
pub fn is_co_occurs_edge(raw: &Value) -> bool {
    raw.get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("co_occurs"))
}

fn non_empty_str<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[must_use]
pub fn compute_entity_dedup_key(
    kind: &str,
    properties: &Map<String, Value>,
    valid_at: Option<&str>,
    invalid_at: Option<&str>,
) -> EntityDedupKey {
    if kind.eq_ignore_ascii_case("playbook")
        && let Some(name) = non_empty_str(properties, "name")
    {
        let workspace = non_empty_str(properties, "workspace").unwrap_or_default();
        return EntityDedupKey::PlaybookUpsert {
            kind: kind.to_owned(),
            name: normalized_entity_name(name),
            workspace: workspace.to_ascii_lowercase(),
        };
    }
    if let Some(name) = non_empty_str(properties, "name") {
        return EntityDedupKey::ByName {
            kind: kind.to_owned(),
            name: normalized_entity_name(name),
        };
    }
    if let Some(dk) = non_empty_str(properties, "dedup_key") {
        return EntityDedupKey::ByDedupKey {
            kind: kind.to_owned(),
            dedup_key: dk.to_owned(),
        };
    }
    EntityDedupKey::Exact {
        kind: kind.to_owned(),
        props_json: canonical_json_string(&Value::Object(properties.clone())),
        valid_at: canonical_opt_instant(valid_at),
        invalid_at: canonical_opt_instant(invalid_at),
    }
}

fn memory_status(node: &Value, props: &Map<String, Value>) -> String {
    props
        .get("status")
        .and_then(Value::as_str)
        .or_else(|| node.get("status").and_then(Value::as_str))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "active".to_owned())
}

fn memory_is_current(node: &Value, props: &Map<String, Value>, now: DateTime<Utc>) -> bool {
    let status = memory_status(node, props);
    if matches!(
        status.as_str(),
        "dormant" | "superseded" | "retired" | "archived" | "forgotten"
    ) {
        return false;
    }
    if props.contains_key("retractedAt")
        || props.contains_key("supersededBy")
        || props.contains_key("supersededAt")
    {
        return false;
    }
    if let Some(inv) = node
        .get("invalid_at")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
        && inv.with_timezone(&Utc) <= now
    {
        return false;
    }
    true
}

fn should_include_memory(
    node: &Value,
    props: &Map<String, Value>,
    filter: &SnapshotFilter,
) -> bool {
    if filter.include_history {
        return true;
    }
    let status = memory_status(node, props);
    let current = memory_is_current(node, props, filter.now);
    if !current {
        return false;
    }
    if status == "active" {
        return true;
    }
    status == "candidate" && filter.include_candidates
}

fn assign_playbook_step_dedup_keys(
    raw_nodes: &[Value],
    raw_edges: &[Value],
    entities: &mut [PreparedNode],
) {
    let mut playbooks: Vec<(String, String)> = Vec::new();
    let mut step_ids: HashSet<String> = HashSet::new();

    for node in raw_nodes {
        if is_derived_record(node) || node.get("content").and_then(Value::as_str).is_some() {
            continue;
        }
        let Some(id) = node.get("id").and_then(Value::as_str) else {
            continue;
        };
        let kind = node
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        if kind.eq_ignore_ascii_case("playbook") {
            let props = node
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let pb_name = non_empty_str(&props, "name")
                .map(normalized_entity_name)
                .unwrap_or_default();
            let pb_ws = non_empty_str(&props, "workspace")
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let pb_hash = sha256_hex(&format!("{pb_name}|{pb_ws}"));
            playbooks.push((id.to_owned(), pb_hash[..16].to_owned()));
        } else if kind.eq_ignore_ascii_case("step") {
            step_ids.insert(id.to_owned());
        }
    }

    if playbooks.is_empty() || step_ids.is_empty() {
        return;
    }
    playbooks.sort();

    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    for edge in raw_edges {
        if is_derived_record(edge) || is_co_occurs_edge(edge) {
            continue;
        }
        let kind = edge
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let (Some(from), Some(to)) = (
            edge.get("from").and_then(Value::as_str),
            edge.get("to").and_then(Value::as_str),
        ) else {
            continue;
        };
        if matches!(kind, "starts_at" | "has_step" | "contains" | "next") {
            adj.entry(from.to_owned()).or_default().push(to.to_owned());
        } else if matches!(kind, "step_of" | "belongs_to") {
            adj.entry(to.to_owned()).or_default().push(from.to_owned());
        }
    }
    for neighbors in adj.values_mut() {
        neighbors.sort();
        neighbors.dedup();
    }

    let mut step_owners: HashMap<String, BTreeSet<String>> = HashMap::new();
    for (pb_id, pb_hash) in &playbooks {
        let mut visited: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        visited.insert(pb_id.clone());
        queue.push_back(pb_id.clone());
        while let Some(cur) = queue.pop_front() {
            if let Some(nexts) = adj.get(&cur) {
                for nxt in nexts {
                    if step_ids.contains(nxt) {
                        step_owners
                            .entry(nxt.clone())
                            .or_default()
                            .insert(pb_hash.clone());
                        if visited.insert(nxt.clone()) {
                            queue.push_back(nxt.clone());
                        }
                    }
                }
            }
        }
    }

    let mut seen_sigs: HashMap<(String, String), usize> = HashMap::new();
    for entity in entities.iter_mut() {
        if !entity.kind.eq_ignore_ascii_case("step") {
            continue;
        }
        if non_empty_str(&entity.properties, "name").is_some()
            || non_empty_str(&entity.properties, "dedup_key").is_some()
        {
            continue;
        }
        let Some(owners) = step_owners.get(&entity.local_id) else {
            continue;
        };
        let pb_part = owners.iter().cloned().collect::<Vec<_>>().join("+");
        let sig_input = canonical_json_string(&json!({
            "title": entity.properties.get("title"),
            "action": entity.properties.get("action"),
            "verify": entity.properties.get("verify"),
            "on_failure": entity.properties.get("on_failure"),
            "order": entity.properties.get("order"),
        }));
        let step_hash = sha256_hex(&sig_input)[..16].to_owned();
        let entry = seen_sigs
            .entry((pb_part.clone(), step_hash.clone()))
            .or_insert(0);
        let ord = *entry;
        *entry += 1;
        let dk = format!("pb:{pb_part}:step:{step_hash}:{ord}");
        entity
            .properties
            .insert("dedup_key".to_owned(), Value::String(dk));
        entity.dedup_key = compute_entity_dedup_key(
            &entity.kind,
            &entity.properties,
            entity.valid_at.as_deref(),
            entity.invalid_at.as_deref(),
        );
    }
}

#[must_use]
pub fn prepare_graph_data(
    raw_nodes: &[Value],
    raw_edges: &[Value],
    filter: &SnapshotFilter,
) -> PreparedGraphData {
    let mut entities: Vec<PreparedNode> = Vec::new();
    let mut memories: Vec<PreparedMemory> = Vec::new();

    for node in raw_nodes {
        if is_derived_record(node) {
            continue;
        }
        let Some(id) = node
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kind = node
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| node.get("category").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("fact")
            .to_owned();
        let properties = node
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let provenance = node
            .get("provenance")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let valid_at = node
            .get("valid_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let invalid_at = node
            .get("invalid_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(content) = node.get("content").and_then(Value::as_str) {
            if content.trim().is_empty() {
                continue;
            }
            if !should_include_memory(node, &properties, filter) {
                continue;
            }
            let content_hash = compute_content_hash(content);
            let is_current = memory_is_current(node, &properties, filter.now);
            memories.push(PreparedMemory {
                local_id: id.to_owned(),
                kind,
                content: content.to_owned(),
                content_hash,
                properties,
                valid_at,
                invalid_at,
                provenance,
                is_current,
            });
        } else {
            let dedup_key = compute_entity_dedup_key(
                &kind,
                &properties,
                valid_at.as_deref(),
                invalid_at.as_deref(),
            );
            entities.push(PreparedNode {
                local_id: id.to_owned(),
                kind,
                properties,
                valid_at,
                invalid_at,
                provenance,
                dedup_key,
            });
        }
    }

    entities.sort_by(|a, b| a.local_id.cmp(&b.local_id));
    assign_playbook_step_dedup_keys(raw_nodes, raw_edges, &mut entities);

    memories.sort_by(|a, b| {
        let a_has_links = a
            .properties
            .get("links")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        let b_has_links = b
            .properties
            .get("links")
            .and_then(Value::as_array)
            .is_some_and(|arr| !arr.is_empty());
        (a_has_links, &a.local_id).cmp(&(b_has_links, &b.local_id))
    });

    let kept_ids: HashSet<&str> = entities
        .iter()
        .map(|n| n.local_id.as_str())
        .chain(memories.iter().map(|m| m.local_id.as_str()))
        .collect();

    let mut edges: Vec<PreparedEdge> = Vec::new();
    for edge in raw_edges {
        if is_derived_record(edge) || is_co_occurs_edge(edge) || is_links_mirror_edge(edge) {
            continue;
        }
        let Some(kind) = edge
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(from) = edge
            .get("from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| kept_ids.contains(*s))
        else {
            continue;
        };
        let Some(to) = edge
            .get("to")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| kept_ids.contains(*s))
        else {
            continue;
        };
        let local_id = edge
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{kind}:{from}->{to}"));
        let properties = edge
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let provenance = edge
            .get("provenance")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let valid_at = edge
            .get("valid_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let invalid_at = edge
            .get("invalid_at")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        edges.push(PreparedEdge {
            local_id,
            kind: kind.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
            properties,
            valid_at,
            invalid_at,
            provenance,
        });
    }
    edges.sort_by(|a, b| {
        (&a.kind, &a.from, &a.to, &a.local_id).cmp(&(&b.kind, &b.from, &b.to, &b.local_id))
    });

    PreparedGraphData {
        entities,
        memories,
        edges,
    }
}

#[must_use]
pub fn diff_graph_data(
    source: &PreparedGraphData,
    target_raw_nodes: &[Value],
    target_raw_edges: &[Value],
    now: DateTime<Utc>,
) -> GraphDiff {
    let target_filter = SnapshotFilter {
        include_candidates: true,
        include_history: true,
        now,
    };
    let target = prepare_graph_data(target_raw_nodes, target_raw_edges, &target_filter);

    let mut target_entities: HashMap<EntityDedupKey, String> = HashMap::new();
    for node in &target.entities {
        target_entities
            .entry(node.dedup_key.clone())
            .or_insert_with(|| node.local_id.clone());
    }

    let mut target_current_mem: HashMap<String, String> = HashMap::new();
    let mut target_window_mem: HashMap<(String, Option<String>, Option<String>), String> =
        HashMap::new();
    for mem in &target.memories {
        if mem.is_current {
            target_current_mem
                .entry(mem.content_hash.clone())
                .or_insert_with(|| mem.local_id.clone());
        }
        let wkey = (
            mem.content_hash.clone(),
            canonical_opt_instant(mem.valid_at.as_deref()),
            canonical_opt_instant(mem.invalid_at.as_deref()),
        );
        target_window_mem
            .entry(wkey)
            .or_insert_with(|| mem.local_id.clone());
    }

    let mut target_edges: HashSet<EdgeDedupKey> = HashSet::new();
    for edge in &target.edges {
        target_edges.insert(EdgeDedupKey {
            kind: edge.kind.clone(),
            from: edge.from.clone(),
            to: edge.to.clone(),
            props_json: canonical_json_string(&Value::Object(edge.properties.clone())),
            valid_at: canonical_opt_instant(edge.valid_at.as_deref()),
            invalid_at: canonical_opt_instant(edge.invalid_at.as_deref()),
        });
    }

    let mut projected_id_map: HashMap<&str, String> = HashMap::new();
    let mut already_entities = 0usize;
    let mut new_entities = 0usize;

    for ent in &source.entities {
        if let Some(cloud_id) = target_entities.get(&ent.dedup_key) {
            already_entities += 1;
            projected_id_map.insert(ent.local_id.as_str(), cloud_id.clone());
        } else {
            new_entities += 1;
        }
    }

    let mut already_memories = 0usize;
    let mut new_memories = 0usize;
    for mem in &source.memories {
        let matched = if mem.is_current {
            target_current_mem.get(&mem.content_hash)
        } else {
            let wkey = (
                mem.content_hash.clone(),
                canonical_opt_instant(mem.valid_at.as_deref()),
                canonical_opt_instant(mem.invalid_at.as_deref()),
            );
            target_window_mem.get(&wkey)
        };
        if let Some(cloud_id) = matched {
            already_memories += 1;
            projected_id_map.insert(mem.local_id.as_str(), cloud_id.clone());
        } else {
            new_memories += 1;
        }
    }

    let mut already_edges = 0usize;
    let mut new_edges = 0usize;
    for edge in &source.edges {
        let (Some(from_id), Some(to_id)) = (
            projected_id_map.get(edge.from.as_str()),
            projected_id_map.get(edge.to.as_str()),
        ) else {
            new_edges += 1;
            continue;
        };
        let key = EdgeDedupKey {
            kind: edge.kind.clone(),
            from: from_id.clone(),
            to: to_id.clone(),
            props_json: canonical_json_string(&Value::Object(edge.properties.clone())),
            valid_at: canonical_opt_instant(edge.valid_at.as_deref()),
            invalid_at: canonical_opt_instant(edge.invalid_at.as_deref()),
        };
        if target_edges.contains(&key) {
            already_edges += 1;
        } else {
            new_edges += 1;
        }
    }

    GraphDiff {
        local_entities: source.entities.len(),
        already_on_cloud_entities: already_entities,
        new_entities,
        local_memories: source.memories.len(),
        already_on_cloud_memories: already_memories,
        new_memories,
        local_edges: source.edges.len(),
        already_on_cloud_edges: already_edges,
        new_edges,
    }
}

#[must_use]
pub fn build_add_node_op(node: &PreparedNode) -> Value {
    let mut op = Map::new();
    op.insert("op".to_owned(), json!("add_node"));
    op.insert("type".to_owned(), json!(node.kind));
    op.insert("condition".to_owned(), json!("if_absent_by_name"));
    op.insert(
        "properties".to_owned(),
        Value::Object(node.properties.clone()),
    );
    if let Some(ref v) = node.valid_at {
        op.insert("valid_at".to_owned(), json!(v));
    }
    if let Some(ref v) = node.invalid_at {
        op.insert("invalid_at".to_owned(), json!(v));
    }
    if !node.provenance.is_empty() {
        op.insert(
            "provenance".to_owned(),
            Value::Object(node.provenance.clone()),
        );
    }
    Value::Object(op)
}

fn clean_structured_attributes(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    let mut out = Map::new();
    for (k, v) in obj {
        if v.is_string() || v.is_boolean() {
            out.insert(k.clone(), v.clone());
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

fn clean_string_array(raw: &Value) -> Option<Value> {
    let arr = raw.as_array()?;
    let items: Vec<Value> = arr
        .iter()
        .filter_map(|v| v.as_str().map(|s| Value::String(s.to_owned())))
        .collect();
    (!items.is_empty()).then_some(Value::Array(items))
}

#[derive(Clone, Debug)]
pub struct DeferredLinkOp {
    pub local_source_id: String,
    pub raw_links: Vec<Value>,
}

#[must_use]
pub fn build_write_memory_op(
    mem: &PreparedMemory,
    id_map: &BTreeMap<String, String>,
    known_local_ids: &HashSet<String>,
    extra_tag_props: Option<&Map<String, Value>>,
) -> (Value, Option<DeferredLinkOp>) {
    let props = &mem.properties;
    let prov = &mem.provenance;
    let mut op = Map::new();
    op.insert("op".to_owned(), json!("write"));
    op.insert("content".to_owned(), json!(mem.content));
    op.insert("category".to_owned(), json!(mem.kind));
    op.insert("condition".to_owned(), json!("if_absent_by_hash"));

    if let Some(ref v) = mem.valid_at {
        op.insert("valid_at".to_owned(), json!(v));
    }
    if let Some(ref v) = mem.invalid_at {
        op.insert("invalid_at".to_owned(), json!(v));
    }
    if let Some(s) = non_empty_str(props, "subject") {
        op.insert("subject".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "threadId") {
        op.insert("session_key".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "entityRef") {
        op.insert("entity_ref".to_owned(), json!(s));
    }
    if let Some(attrs) = props
        .get("structuredAttributes")
        .and_then(clean_structured_attributes)
    {
        op.insert("structured_attributes".to_owned(), attrs);
    }
    if let Some(tags) = props.get("tags").and_then(clean_string_array) {
        op.insert("tags".to_owned(), tags);
    }
    if let Some(s) = non_empty_str(props, "observedAt") {
        op.insert("observed_at".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "recorded_at") {
        op.insert("recorded_at".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "created").or_else(|| non_empty_str(props, "created_at"))
    {
        op.insert("created_at".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "updated").or_else(|| non_empty_str(props, "updated_at"))
    {
        op.insert("updated_at".to_owned(), json!(s));
    }
    if let Some(conf) = props.get("confidence").and_then(Value::as_f64)
        && conf.is_finite()
    {
        op.insert("confidence".to_owned(), json!(conf));
    }
    if let Some(pinned) = props.get("pinned").and_then(Value::as_bool) {
        op.insert("pinned".to_owned(), json!(pinned));
    }
    if let Some(s) = non_empty_str(props, "workspace") {
        op.insert("workspace".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "scope") {
        op.insert("scope".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "origin")
        && matches!(s, "explicit" | "inferred")
    {
        op.insert("origin".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "status")
        && matches!(
            s,
            "active"
                | "candidate"
                | "dormant"
                | "superseded"
                | "retired"
                | "archived"
                | "forgotten"
        )
    {
        op.insert("status".to_owned(), json!(s));
    }
    if let Some(corrs) = props.get("corroborations").and_then(clean_string_array) {
        op.insert("corroborations".to_owned(), corrs);
    }
    if let Some(s) = non_empty_str(props, "agent") {
        op.insert("agent".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "documentRef") {
        op.insert("document_ref".to_owned(), json!(s));
    }
    if let Some(s) = non_empty_str(props, "chunkHash") {
        op.insert("chunk_hash".to_owned(), json!(s));
    }
    if let Some(sources) = prov.get("sources").filter(|v| v.is_array()) {
        op.insert("sources".to_owned(), sources.clone());
    }

    let mut deferred_links: Vec<Value> = Vec::new();
    let mut ready_links: Vec<Value> = Vec::new();
    if let Some(links) = props.get("links").and_then(Value::as_array) {
        for link in links {
            let Some(obj) = link.as_object() else {
                continue;
            };
            let Some(tid) = obj.get("targetId").and_then(Value::as_str) else {
                continue;
            };
            if tid == mem.local_id {
                continue;
            }
            if let Some(cloud_tid) = id_map.get(tid) {
                let mut remapped = obj.clone();
                remapped.insert("targetId".to_owned(), json!(cloud_tid));
                ready_links.push(Value::Object(remapped));
            } else if known_local_ids.contains(tid) {
                deferred_links.push(link.clone());
            }
        }
    }
    if !ready_links.is_empty() {
        op.insert("links".to_owned(), Value::Array(ready_links));
    }

    if !prov.is_empty() {
        op.insert("provenance".to_owned(), Value::Object(prov.clone()));
    }

    let mut merged_props = props.clone();
    if let Some(extra) = extra_tag_props {
        for (k, v) in extra {
            merged_props.insert(k.clone(), v.clone());
        }
    }
    if !merged_props.is_empty() {
        op.insert("properties".to_owned(), Value::Object(merged_props));
    }

    let deferred = (!deferred_links.is_empty()).then_some(DeferredLinkOp {
        local_source_id: mem.local_id.clone(),
        raw_links: deferred_links,
    });

    (Value::Object(op), deferred)
}

#[must_use]
pub fn build_add_links_op(
    deferred: &DeferredLinkOp,
    id_map: &BTreeMap<String, String>,
) -> Option<Value> {
    let target_id = id_map.get(&deferred.local_source_id)?;
    let mut remapped: Vec<Value> = Vec::new();
    for link in &deferred.raw_links {
        let Some(obj) = link.as_object() else {
            continue;
        };
        let Some(tid) = obj.get("targetId").and_then(Value::as_str) else {
            continue;
        };
        let Some(cloud_tid) = id_map.get(tid) else {
            continue;
        };
        if cloud_tid == target_id {
            continue;
        }
        let mut copy = obj.clone();
        copy.insert("targetId".to_owned(), json!(cloud_tid));
        remapped.push(Value::Object(copy));
    }
    if remapped.is_empty() {
        return None;
    }
    Some(json!({
        "op": "add_links",
        "target_id": target_id,
        "links": remapped,
    }))
}

#[must_use]
pub fn build_add_edge_op(edge: &PreparedEdge, id_map: &BTreeMap<String, String>) -> Option<Value> {
    let from = id_map.get(&edge.from)?;
    let to = id_map.get(&edge.to)?;
    let mut op = Map::new();
    op.insert("op".to_owned(), json!("add_edge"));
    op.insert("type".to_owned(), json!(edge.kind));
    op.insert("from".to_owned(), json!(from));
    op.insert("to".to_owned(), json!(to));
    op.insert("condition".to_owned(), json!("if_absent"));
    if !edge.properties.is_empty() {
        op.insert(
            "properties".to_owned(),
            Value::Object(edge.properties.clone()),
        );
    }
    if let Some(ref v) = edge.valid_at {
        op.insert("valid_at".to_owned(), json!(v));
    }
    if let Some(ref v) = edge.invalid_at {
        op.insert("invalid_at".to_owned(), json!(v));
    }
    if !edge.provenance.is_empty() {
        op.insert(
            "provenance".to_owned(),
            Value::Object(edge.provenance.clone()),
        );
    }
    Some(Value::Object(op))
}

#[must_use]
pub fn extract_result_id(result: &Value) -> Option<(String, bool)> {
    let obj = result.as_object()?;
    let kind = obj.get("kind").and_then(Value::as_str)?;
    match kind {
        "written" | "node_added" | "edge_added" => obj
            .get("id")
            .and_then(Value::as_str)
            .map(|id| (id.to_owned(), false)),
        "deduplicated" => obj
            .get("kept_id")
            .and_then(Value::as_str)
            .map(|id| (id.to_owned(), true)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playbook_steps_with_identical_titles_across_playbooks_get_distinct_dedup_keys() {
        let raw_nodes = vec![
            json!({
                "id": "pb_a",
                "type": "playbook",
                "properties": {"name": "Deploy Staging", "workspace": "atlas"},
                "provenance": {}
            }),
            json!({
                "id": "pb_b",
                "type": "playbook",
                "properties": {"name": "Deploy Prod", "workspace": "atlas"},
                "provenance": {}
            }),
            json!({
                "id": "step_a1",
                "type": "step",
                "properties": {"title": "Run tests", "action": "cargo test", "order": 1},
                "provenance": {}
            }),
            json!({
                "id": "step_b1",
                "type": "step",
                "properties": {"title": "Run tests", "action": "cargo test", "order": 1},
                "provenance": {}
            }),
        ];
        let raw_edges = vec![
            json!({"id": "e1", "type": "starts_at", "from": "pb_a", "to": "step_a1", "properties": {}, "provenance": {}}),
            json!({"id": "e2", "type": "starts_at", "from": "pb_b", "to": "step_b1", "properties": {}, "provenance": {}}),
        ];

        let prepared = prepare_graph_data(&raw_nodes, &raw_edges, &SnapshotFilter::default());
        let step_a = prepared
            .entities
            .iter()
            .find(|n| n.local_id == "step_a1")
            .unwrap_or_else(|| panic!("step_a1 missing"));
        let step_b = prepared
            .entities
            .iter()
            .find(|n| n.local_id == "step_b1")
            .unwrap_or_else(|| panic!("step_b1 missing"));

        let dk_a = step_a
            .properties
            .get("dedup_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let dk_b = step_b
            .properties
            .get("dedup_key")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(dk_a.starts_with("pb:"), "{dk_a}");
        assert!(dk_b.starts_with("pb:"), "{dk_b}");
        assert_ne!(dk_a, dk_b);
        assert_ne!(step_a.dedup_key, step_b.dedup_key);
    }

    #[test]
    fn exact_diff_reports_zero_ghost_counts_and_detects_missing_items() {
        let now = Utc::now();
        let src_nodes = vec![
            json!({
                "id": "ent1",
                "type": "person",
                "properties": {"name": "Alice Chen"},
                "provenance": {}
            }),
            json!({
                "id": "m1",
                "type": "fact",
                "content": "Uses Postgres 18",
                "properties": {"status": "active"},
                "provenance": {}
            }),
            json!({
                "id": "m2",
                "type": "decision",
                "content": "Ship daily",
                "properties": {"status": "active"},
                "provenance": {}
            }),
            json!({
                "id": "derived_skip",
                "type": "entity",
                "properties": {"name": "derived"},
                "provenance": {"derived": true}
            }),
        ];
        let src_edges = vec![
            json!({
                "id": "e1",
                "type": "mentions",
                "from": "m1",
                "to": "ent1",
                "properties": {"weight": 1},
                "provenance": {}
            }),
            json!({
                "id": "e2",
                "type": "co_occurs",
                "from": "m1",
                "to": "m2",
                "properties": {},
                "provenance": {}
            }),
        ];

        let target_nodes = vec![
            json!({
                "id": "cloud_ent1",
                "type": "person",
                "properties": {"name": "  alice   chen "},
                "provenance": {}
            }),
            json!({
                "id": "cloud_m1",
                "type": "fact",
                "content": "Uses Postgres 18   \n",
                "properties": {"status": "active"},
                "provenance": {}
            }),
            json!({
                "id": "cloud_extra_1",
                "type": "fact",
                "content": "Cloud-only memory A",
                "properties": {"status": "active"},
                "provenance": {}
            }),
            json!({
                "id": "cloud_extra_2",
                "type": "fact",
                "content": "Cloud-only memory B",
                "properties": {"status": "active"},
                "provenance": {}
            }),
        ];
        let target_edges = vec![json!({
            "id": "cloud_e1",
            "type": "mentions",
            "from": "cloud_m1",
            "to": "cloud_ent1",
            "properties": {"weight": 1},
            "provenance": {}
        })];

        let prepared = prepare_graph_data(
            &src_nodes,
            &src_edges,
            &SnapshotFilter {
                include_candidates: false,
                include_history: false,
                now,
            },
        );
        let diff = diff_graph_data(&prepared, &target_nodes, &target_edges, now);
        assert_eq!(diff.local_entities, 1);
        assert_eq!(diff.already_on_cloud_entities, 1);
        assert_eq!(diff.new_entities, 0);
        assert_eq!(diff.local_memories, 2);
        assert_eq!(diff.already_on_cloud_memories, 1);
        assert_eq!(diff.new_memories, 1);
        assert_eq!(diff.local_edges, 1);
        assert_eq!(diff.already_on_cloud_edges, 1);
        assert_eq!(diff.new_edges, 0);
    }
}
