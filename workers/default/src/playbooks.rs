use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositePropertyDef {
    pub name: String,
    pub value_type: String,
    pub required: bool,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositeTypeDef {
    pub name: String,
    pub description: Option<String>,
    pub properties: Vec<CompositePropertyDef>,
    pub extract_guidance: Option<String>,
    pub upsert_by: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelSummary {
    pub name: String,
    pub mode: String,
    pub root_types: Vec<String>,
    pub item_types: Vec<String>,
    pub entry_edges: Vec<String>,
    pub sequence_edges: Vec<String>,
    pub context_fields: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalSummary {
    pub kind: String,
    pub target_types: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositeOntology {
    pub root_types: Vec<CompositeTypeDef>,
    pub item_types: Vec<CompositeTypeDef>,
    pub entry_edges: Vec<String>,
    pub sequence_edges: Vec<String>,
    pub guard_edges: Vec<String>,
    pub dependency_edges: Vec<String>,
    pub recovery_edges: Vec<String>,
    pub channels: Vec<ChannelSummary>,
    pub signals: Vec<SignalSummary>,
    pub has_composite_role: bool,
    pub guard_category: String,
}

fn trimmed_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn parse_string_list(raw: Option<&Value>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(Value::Array(items)) = raw {
        for item in items {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                push_unique(&mut out, s.to_owned());
            }
        }
    }
    out
}

fn parse_string_list_keys(obj: &Map<String, Value>, snake: &str, camel: &str) -> Vec<String> {
    let primary = parse_string_list(obj.get(snake));
    if !primary.is_empty() {
        return primary;
    }
    parse_string_list(obj.get(camel))
}

fn parse_properties(raw: Option<&Value>) -> Vec<CompositePropertyDef> {
    let mut out = Vec::new();
    match raw {
        Some(Value::Array(items)) => {
            for item in items {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let Some(name) = trimmed_str(obj, "name") else {
                    continue;
                };
                let value_type = trimmed_str(obj, "value_type")
                    .or_else(|| trimmed_str(obj, "valueType"))
                    .unwrap_or("string")
                    .to_owned();
                let required = obj
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let description = trimmed_str(obj, "description").map(str::to_owned);
                out.push(CompositePropertyDef {
                    name: name.to_owned(),
                    value_type,
                    required,
                    description,
                });
            }
        }
        Some(Value::Object(map)) => {
            for (fallback_name, item) in map {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                let name = trimmed_str(obj, "name").unwrap_or(fallback_name.as_str());
                if name.is_empty() {
                    continue;
                }
                let value_type = trimmed_str(obj, "value_type")
                    .or_else(|| trimmed_str(obj, "valueType"))
                    .unwrap_or("string")
                    .to_owned();
                let required = obj
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let description = trimmed_str(obj, "description").map(str::to_owned);
                out.push(CompositePropertyDef {
                    name: name.to_owned(),
                    value_type,
                    required,
                    description,
                });
            }
        }
        _ => {}
    }
    out
}

fn parse_type_def(obj: &Map<String, Value>) -> Option<CompositeTypeDef> {
    let name = trimmed_str(obj, "name")?.to_owned();
    let description = trimmed_str(obj, "description").map(str::to_owned);
    let properties = parse_properties(obj.get("properties"));
    let extract_guidance = trimmed_str(obj, "extract_guidance")
        .or_else(|| trimmed_str(obj, "extractGuidance"))
        .map(str::to_owned);
    let upsert_by = parse_string_list_keys(obj, "upsert_by", "upsertBy");
    Some(CompositeTypeDef {
        name,
        description,
        properties,
        extract_guidance,
        upsert_by,
    })
}

fn push_unique(dst: &mut Vec<String>, val: String) {
    if !dst.iter().any(|existing| existing == &val) {
        dst.push(val);
    }
}

fn push_unique_type(dst: &mut Vec<CompositeTypeDef>, def: CompositeTypeDef) {
    if !dst.iter().any(|existing| existing.name == def.name) {
        dst.push(def);
    }
}

fn bare_type_def(name: &str) -> CompositeTypeDef {
    CompositeTypeDef {
        name: name.to_owned(),
        description: None,
        properties: Vec::new(),
        extract_guidance: None,
        upsert_by: Vec::new(),
    }
}

#[must_use]
pub fn parse_composite_ontology(doc: &Value) -> Option<CompositeOntology> {
    let node_types = doc.get("node_types").and_then(Value::as_array)?;
    let mut all_defs: HashMap<String, CompositeTypeDef> = HashMap::new();
    let mut disabled_types: HashSet<String> = HashSet::new();
    let mut category_types: HashSet<String> = HashSet::new();
    let mut root_types = Vec::new();
    let mut item_types = Vec::new();
    let mut declared_composite_roots = 0usize;
    let mut extractable_composite_roots = 0usize;

    for raw_nt in node_types {
        let Some(obj) = raw_nt.as_object() else {
            continue;
        };
        let Some(def) = parse_type_def(obj) else {
            continue;
        };
        let extractable = obj.get("extract").and_then(Value::as_bool) != Some(false);
        if trimmed_str(obj, "kind") == Some("category") {
            category_types.insert(def.name.clone());
        }
        let role = trimmed_str(obj, "role");
        if role == Some("composite") {
            declared_composite_roots += 1;
            if extractable {
                extractable_composite_roots += 1;
                push_unique_type(&mut root_types, def.clone());
            }
        } else if role == Some("composite_item") && extractable {
            push_unique_type(&mut item_types, def.clone());
        }
        if !extractable {
            disabled_types.insert(def.name.clone());
        }
        all_defs.insert(def.name.clone(), def);
    }

    if declared_composite_roots > 0 && extractable_composite_roots == 0 {
        return None;
    }

    let mut entry_edges = Vec::new();
    let mut sequence_edges = Vec::new();
    let mut guard_edges = Vec::new();
    let mut dependency_edges = Vec::new();
    let mut recovery_edges = Vec::new();

    if let Some(edge_types) = doc.get("edge_types").and_then(Value::as_array) {
        for raw_et in edge_types {
            let Some(obj) = raw_et.as_object() else {
                continue;
            };
            let Some(name) = trimmed_str(obj, "name") else {
                continue;
            };
            match trimmed_str(obj, "role") {
                Some("entry") => push_unique(&mut entry_edges, name.to_owned()),
                Some("sequence") => push_unique(&mut sequence_edges, name.to_owned()),
                Some("guard") => push_unique(&mut guard_edges, name.to_owned()),
                Some("dependency") => push_unique(&mut dependency_edges, name.to_owned()),
                Some("recovery") => push_unique(&mut recovery_edges, name.to_owned()),
                _ => {}
            }
        }
    }

    let mut channels = Vec::new();
    if let Some(raw_channels) = doc.get("channels").and_then(Value::as_array) {
        for raw_ch in raw_channels {
            let Some(obj) = raw_ch.as_object() else {
                continue;
            };
            let Some(name) = trimmed_str(obj, "name") else {
                continue;
            };
            let Some(mode) = trimmed_str(obj, "mode") else {
                continue;
            };
            let ch_roots: Vec<String> = parse_string_list_keys(obj, "root_types", "rootTypes")
                .into_iter()
                .filter(|rt| !disabled_types.contains(rt))
                .collect();
            if ch_roots.is_empty() {
                continue;
            }
            let ch_items: Vec<String> = parse_string_list_keys(obj, "item_types", "itemTypes")
                .into_iter()
                .filter(|it| !disabled_types.contains(it))
                .collect();
            let ch_entry = parse_string_list_keys(obj, "entry_edges", "entryEdges");
            let ch_seq = parse_string_list_keys(obj, "sequence_edges", "sequenceEdges");
            let ch_ctx = parse_string_list_keys(obj, "context_fields", "contextFields");

            for rt in &ch_roots {
                let def = all_defs
                    .get(rt)
                    .cloned()
                    .unwrap_or_else(|| bare_type_def(rt));
                push_unique_type(&mut root_types, def);
            }
            for it in &ch_items {
                let def = all_defs
                    .get(it)
                    .cloned()
                    .unwrap_or_else(|| bare_type_def(it));
                push_unique_type(&mut item_types, def);
            }
            for e in &ch_entry {
                push_unique(&mut entry_edges, e.clone());
            }
            for e in &ch_seq {
                push_unique(&mut sequence_edges, e.clone());
            }
            if let Some(groups) = obj
                .get("edge_groups")
                .or_else(|| obj.get("edgeGroups"))
                .and_then(Value::as_array)
            {
                for raw_grp in groups {
                    let Some(grp) = raw_grp.as_object() else {
                        continue;
                    };
                    let label = trimmed_str(grp, "label")
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let edges = parse_string_list(grp.get("edges"));
                    for e in edges {
                        match label.as_str() {
                            "guard" | "guards" => push_unique(&mut guard_edges, e),
                            "recovery" | "on_failure" => push_unique(&mut recovery_edges, e),
                            "dependency" | "dependencies" => {
                                push_unique(&mut dependency_edges, e);
                            }
                            _ => {}
                        }
                    }
                }
            }

            channels.push(ChannelSummary {
                name: name.to_owned(),
                mode: mode.to_owned(),
                root_types: ch_roots,
                item_types: ch_items,
                entry_edges: ch_entry,
                sequence_edges: ch_seq,
                context_fields: ch_ctx,
            });
        }
    }

    if root_types.is_empty() {
        return None;
    }

    let mut signals = Vec::new();
    if let Some(raw_signals) = doc.get("signals").and_then(Value::as_array) {
        for raw_sig in raw_signals {
            let Some(obj) = raw_sig.as_object() else {
                continue;
            };
            let Some(kind) = trimmed_str(obj, "kind") else {
                continue;
            };
            let raw_targets = parse_string_list_keys(obj, "target_types", "targetTypes");
            let active_targets: Vec<String> = raw_targets
                .iter()
                .filter(|tt| !disabled_types.contains(*tt))
                .cloned()
                .collect();
            if !raw_targets.is_empty() && active_targets.is_empty() {
                continue;
            }
            if !signals.iter().any(|existing: &SignalSummary| {
                existing.kind == kind && existing.target_types == active_targets
            }) {
                signals.push(SignalSummary {
                    kind: kind.to_owned(),
                    target_types: active_targets,
                });
            }
        }
    }

    let guard_category = ["gotcha", "warning", "correction", "principle"]
        .into_iter()
        .find(|name| category_types.contains(*name))
        .unwrap_or("correction")
        .to_owned();

    Some(CompositeOntology {
        root_types,
        item_types,
        entry_edges,
        sequence_edges,
        guard_edges,
        dependency_edges,
        recovery_edges,
        channels,
        signals,
        has_composite_role: extractable_composite_roots > 0,
        guard_category,
    })
}

impl CompositeOntology {
    #[must_use]
    pub fn default_composite() -> Self {
        let prop = |name: &str, value_type: &str, required: bool| CompositePropertyDef {
            name: name.to_owned(),
            value_type: value_type.to_owned(),
            required,
            description: None,
        };
        Self {
            root_types: vec![CompositeTypeDef {
                name: "playbook".to_owned(),
                description: Some("A structured multi-step operational playbook".to_owned()),
                properties: vec![
                    prop("name", "string", true),
                    prop("intent", "string", false),
                    prop("workspace", "string", false),
                    prop("lifecycle", "string", false),
                    prop("stale_reason", "string", false),
                    prop("last_verified_at", "string", false),
                    prop("success_count", "integer", false),
                    prop("failure_count", "integer", false),
                    prop("last_agent", "string", false),
                ],
                extract_guidance: None,
                upsert_by: Vec::new(),
            }],
            item_types: vec![CompositeTypeDef {
                name: "step".to_owned(),
                description: Some("A single ordered step within a playbook".to_owned()),
                properties: vec![
                    prop("title", "string", true),
                    prop("action", "string", true),
                    prop("verify", "string", false),
                    prop("on_failure", "string", false),
                    prop("order", "integer", false),
                ],
                extract_guidance: None,
                upsert_by: Vec::new(),
            }],
            entry_edges: vec!["starts_at".to_owned()],
            sequence_edges: vec!["next".to_owned()],
            guard_edges: vec!["guarded_by".to_owned()],
            dependency_edges: vec!["depends_on".to_owned()],
            recovery_edges: vec!["on_failure".to_owned()],
            channels: Vec::new(),
            signals: Vec::new(),
            has_composite_role: true,
            guard_category: "gotcha".to_owned(),
        }
    }
}

fn format_type_spec(def: &CompositeTypeDef) -> String {
    let required: Vec<String> = def
        .properties
        .iter()
        .filter(|p| p.required)
        .map(|p| format!("{}:{}", p.name, p.value_type))
        .collect();
    let optional: Vec<String> = def
        .properties
        .iter()
        .filter(|p| !p.required)
        .map(|p| format!("{}:{}", p.name, p.value_type))
        .collect();
    let mut parts = Vec::new();
    if !required.is_empty() {
        parts.push(format!("required [{}]", required.join(", ")));
    }
    if !optional.is_empty() {
        parts.push(format!("optional [{}]", optional.join(", ")));
    }
    if !def.upsert_by.is_empty() {
        parts.push(format!("upsert_by [{}]", def.upsert_by.join(", ")));
    }
    if parts.is_empty() {
        def.name.clone()
    } else {
        format!("{} ({})", def.name, parts.join("; "))
    }
}

fn placeholder_for_prop(prop: &CompositePropertyDef, sample_idx: usize) -> Value {
    match prop.value_type.as_str() {
        "integer" => json!(sample_idx),
        "number" => json!(1.0),
        "boolean" => json!(true),
        "timestamp" => json!("2026-01-01T00:00:00Z"),
        "array" => json!([]),
        "object" => json!({}),
        _ => match prop.name.as_str() {
            "workspace" => json!("<workspace>"),
            "intent" => json!("<goal>"),
            "title" => json!(format!("<item_{sample_idx}_title>")),
            "action" => json!(format!("<item_{sample_idx}_action>")),
            other => json!(format!("<{other}>")),
        },
    }
}

fn build_sample_props(def: &CompositeTypeDef, is_root: bool, sample_idx: usize) -> Value {
    let mut props = Map::new();
    for p in &def.properties {
        let include = p.required
            || def.upsert_by.iter().any(|k| k == &p.name)
            || (is_root && matches!(p.name.as_str(), "workspace" | "intent"))
            || (!is_root && p.name == "order");
        if include {
            props.insert(p.name.clone(), placeholder_for_prop(p, sample_idx));
        }
    }
    if props.is_empty() {
        let key = if is_root { "name" } else { "title" };
        props.insert(key.to_owned(), json!(format!("<{key}>")));
    }
    Value::Object(props)
}

fn render_batch_example(spec: &CompositeOntology) -> Option<String> {
    let root = spec.root_types.first()?;
    let mut ops = Vec::new();
    ops.push(json!({
        "op": "add_node",
        "ref_id": "r1",
        "type": root.name,
        "properties": build_sample_props(root, true, 1),
    }));

    let mut guard_from = "r1";
    if let Some(item) = spec.item_types.first() {
        ops.push(json!({
            "op": "add_node",
            "ref_id": "i1",
            "type": item.name,
            "properties": build_sample_props(item, false, 1),
        }));
        guard_from = "i1";
        if !spec.sequence_edges.is_empty() {
            ops.push(json!({
                "op": "add_node",
                "ref_id": "i2",
                "type": item.name,
                "properties": build_sample_props(item, false, 2),
            }));
        }
        if let Some(entry) = spec.entry_edges.first() {
            ops.push(json!({
                "op": "add_edge",
                "type": entry,
                "from": "r1",
                "to": "i1",
            }));
        }
        if let Some(seq) = spec.sequence_edges.first() {
            ops.push(json!({
                "op": "add_edge",
                "type": seq,
                "from": "i1",
                "to": "i2",
            }));
        }
    }

    if let Some(guard) = spec.guard_edges.first() {
        ops.push(json!({
            "op": "write",
            "ref_id": "g1",
            "content": "<failure_guard_warning>",
            "category": spec.guard_category,
            "workspace": "<workspace>",
        }));
        ops.push(json!({
            "op": "add_edge",
            "type": guard,
            "from": guard_from,
            "to": "g1",
        }));
    }

    let snippet = json!({
        "graph": "<graph>",
        "session_key": "<session_key>",
        "agent": "<agent>",
        "operations": ops,
    });
    serde_json::to_string(&snippet).ok()
}

fn format_channel_summary(ch: &ChannelSummary) -> String {
    let mut parts = vec![format!("mode={}", ch.mode)];
    if !ch.root_types.is_empty() {
        parts.push(format!("roots=[{}]", ch.root_types.join(", ")));
    }
    if !ch.item_types.is_empty() {
        parts.push(format!("items=[{}]", ch.item_types.join(", ")));
    }
    if !ch.context_fields.is_empty() {
        parts.push(format!("context_fields=[{}]", ch.context_fields.join(", ")));
    }
    format!("{} ({})", ch.name, parts.join(", "))
}

fn format_signal_summary(sig: &SignalSummary) -> String {
    if sig.target_types.is_empty() {
        sig.kind.clone()
    } else {
        format!("{} (targets: {})", sig.kind, sig.target_types.join(", "))
    }
}

#[must_use]
pub fn render_composite_prompt_section(spec: &CompositeOntology) -> String {
    let root_names: Vec<&str> = spec.root_types.iter().map(|t| t.name.as_str()).collect();
    let item_names: Vec<&str> = spec.item_types.iter().map(|t| t.name.as_str()).collect();
    let primary_root = root_names.first().copied().unwrap_or("composite");
    let primary_item = item_names.first().copied();

    let root_specs: Vec<String> = spec.root_types.iter().map(format_type_spec).collect();
    let item_specs: Vec<String> = spec.item_types.iter().map(format_type_spec).collect();

    let mut edge_parts = Vec::new();
    if !spec.entry_edges.is_empty() {
        edge_parts.push(format!("entry: {}", spec.entry_edges.join(", ")));
    }
    if !spec.sequence_edges.is_empty() {
        edge_parts.push(format!("sequence: {}", spec.sequence_edges.join(", ")));
    }
    if !spec.guard_edges.is_empty() {
        edge_parts.push(format!("guard: {}", spec.guard_edges.join(", ")));
    }
    if !spec.dependency_edges.is_empty() {
        edge_parts.push(format!("dependency: {}", spec.dependency_edges.join(", ")));
    }
    if !spec.recovery_edges.is_empty() {
        edge_parts.push(format!("recovery: {}", spec.recovery_edges.join(", ")));
    }

    let mut lines = Vec::new();
    let heading = if spec.has_composite_role {
        format!(
            "Structured multi-step workflows (schema composite types: {}):",
            root_names.join(", ")
        )
    } else {
        format!(
            "Structured schema channels (root types: {}):",
            root_names.join(", ")
        )
    };
    lines.push(heading);
    lines.push(format!(
        "- Structured root node type(s): {}",
        root_specs.join(" | ")
    ));
    if !item_specs.is_empty() {
        lines.push(format!(
            "- Structured item node type(s): {}",
            item_specs.join(" | ")
        ));
    }
    if !edge_parts.is_empty() {
        lines.push(format!(
            "- Declared structural edges: {}",
            edge_parts.join("; ")
        ));
    }
    if !spec.channels.is_empty() {
        let ch_specs: Vec<String> = spec.channels.iter().map(format_channel_summary).collect();
        lines.push(format!(
            "- Declared recall channels: {}",
            ch_specs.join(" | ")
        ));
    }

    for def in spec.root_types.iter().chain(spec.item_types.iter()) {
        if let Some(guidance) = &def.extract_guidance {
            lines.push(format!("- Guidance for {}: {guidance}", def.name));
        }
        if !def.upsert_by.is_empty() {
            lines.push(format!(
                "- Upsert keys for {}: [{}]",
                def.name,
                def.upsert_by.join(", ")
            ));
        }
    }

    let wire_hint = match (
        primary_item,
        spec.entry_edges.first(),
        spec.sequence_edges.first(),
    ) {
        (Some(item), Some(entry), Some(seq)) => format!(
            "Create or update {primary_root} and {item} nodes with add_node/set_node and wire {primary_root} -[{entry}]-> first {item} -[{seq}]-> next {item}"
        ),
        (Some(item), Some(entry), None) => format!(
            "Create or update {primary_root} and {item} nodes with add_node/set_node and wire {primary_root} -[{entry}]-> {item}"
        ),
        (Some(item), None, _) => {
            format!("Create or update {primary_root} and {item} nodes with add_node/set_node")
        }
        (None, _, _) => format!("Create or update {primary_root} nodes with add_node/set_node"),
    };

    let mut aux_hint_parts = Vec::new();
    if let Some(g) = spec.guard_edges.first() {
        aux_hint_parts.push(format!("attach guard warnings via {g}"));
    }
    if let Some(r) = spec.recovery_edges.first() {
        aux_hint_parts.push(format!("attach recovery links via {r}"));
    }
    if let Some(d) = spec.dependency_edges.first() {
        aux_hint_parts.push(format!("link key dependencies via {d}"));
    }
    let aux_suffix = if aux_hint_parts.is_empty() {
        String::new()
    } else {
        format!("; {}", aux_hint_parts.join(", "))
    };

    let steps_rule = match (primary_item, spec.entry_edges.first()) {
        (Some(item), Some(entry)) => format!(
            " Send a new {primary_root}, its {item} nodes and its {entry} edge in one batch: a {primary_root} without a {item} is refused."
        ),
        _ => String::new(),
    };

    if spec.has_composite_role {
        lines.push(format!(
            "- Keep 1-liners flat: never decompose a trivial single-line command or note into a {primary_root} subgraph; store single-line instructions as regular flat procedure memories."
        ));
        lines.push(format!(
            "- Capture real multi-step operational workflows (2+ ordered items with verification checks, dependencies, or failure-to-recovery paths, especially when a tool call failed with status: failure and later succeeded after a workaround). {wire_hint}{aux_suffix}.{steps_rule}"
        ));
    } else {
        lines.push(format!(
            "- Populate declared channel structures when durable evidence matches the schema's root/item definitions and guidance. {wire_hint}{aux_suffix}."
        ));
    }

    if let Some(example) = render_batch_example(spec) {
        lines.push(format!("- Minimal batch example: {example}"));
    }

    let keys = spec
        .root_types
        .first()
        .filter(|_| spec.has_composite_role)
        .map(|root| root.upsert_by.join(" and "))
        .filter(|keys| !keys.is_empty());
    let entry_rule = match (primary_item, spec.entry_edges.first()) {
        (Some(item), Some(entry)) => {
            format!(", and add a {entry} edge only to replace all its {item} nodes")
        }
        _ => String::new(),
    };
    let root_rule = keys.map_or_else(
        || "get it and send set_node with its id and all its properties".to_owned(),
        |keys| {
            format!(
                "send add_node with exactly its {keys} and only the properties that change, which keeps the rest{entry_rule}"
            )
        },
    );
    let item_rule = primary_item.map_or_else(String::new, |item| {
        format!(
            " To change a {item}, get it and send set_node with its id and all its properties: set_node removes what is left out, and add_node makes another {item}."
        )
    });

    lines.push(format!(
        "- Upsert in place (never duplicate): structured {primary_root} nodes have content: NULL so lexical search alone misses them; ALWAYS call list(graph, type=\"{primary_root}\", workspace=\"<ws>\") (and inspect any delivered ids in the session prompt) before creating a new {primary_root}. If one already matches the same workspace and intent or upsert_by keys, do not create a duplicate: {root_rule}.{item_rule} Attach new edges to the affected item where that is enough."
    ));

    if spec.has_composite_role {
        lines.push(format!(
            "- Report execution outcomes with playbook_report (or emit_event): if the session lists delivered {primary_root} ids and followed one cleanly to completion, call playbook_report with outcome=\"succeeded\" and the session agent (which increments success_count and heals stale back to active). If a delivered {primary_root} hit a failure on an item AND recovered, call playbook_report with outcome=\"recovered\" (or emit_event with kind=\"playbook.recovered\"), failed_step_id, guard_content, and recovery so it gains the guard and recovery hint while staying active instead of falsely flipping stale. Reserve outcome=\"failed\" (with failed_step_id, guard_content, recovery, and optional note) for unrecovered failures."
        ));
    }

    if !spec.signals.is_empty() {
        let sig_list: Vec<String> = spec.signals.iter().map(format_signal_summary).collect();
        lines.push(format!(
            "- Schema event signals (emit via emit_event): {}. Call emit_event(graph, kind, targets, item_id?, agent, session_key, workspace, payload?) when observed outcomes match a declared signal so the engine folds state atomically onto target nodes.",
            sig_list.join(" | ")
        ));
    } else if !spec.has_composite_role {
        lines.push(
            "- Event signals: call emit_event(graph, kind, targets, item_id?, agent, session_key, workspace, payload?) when recording durable structured state transitions."
                .to_owned(),
        );
    }

    lines.join("\n")
}

fn view_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn format_prop_inline(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        other => Some(other.to_string()),
    }
}

fn format_custom_pairs(obj: &Value) -> Vec<String> {
    let Some(map) = obj
        .get("customProperties")
        .or_else(|| obj.get("custom_properties"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys.into_iter()
        .filter_map(|k| {
            map.get(k)
                .and_then(format_prop_inline)
                .map(|v| format!("{k}={v}"))
        })
        .collect()
}

#[must_use]
pub fn render_playbook_block_from_view(pb: &Value) -> Option<String> {
    let kind_upper = view_str(pb, "nodeType")
        .or_else(|| view_str(pb, "node_type"))
        .unwrap_or("playbook")
        .to_ascii_uppercase();
    let name = view_str(pb, "name")?;
    let lifecycle = view_str(pb, "lifecycle").unwrap_or("active");
    let success_count = pb
        .get("successCount")
        .or_else(|| pb.get("success_count"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let status = if lifecycle == "stale" {
        "STALE".to_owned()
    } else if success_count > 0 {
        format!("VERIFIED {success_count}×")
    } else {
        "ACTIVE".to_owned()
    };
    let ws_suffix = view_str(pb, "workspace")
        .map(|ws| format!(" | workspace: {ws}"))
        .unwrap_or_default();
    let custom_pairs = format_custom_pairs(pb);
    let custom_suffix = if custom_pairs.is_empty() {
        String::new()
    } else {
        format!(" | {}", custom_pairs.join(" | "))
    };

    let mut lines = Vec::new();
    lines.push(format!(
        "[{kind_upper}: {name} | {status}{ws_suffix}{custom_suffix}]"
    ));

    if lifecycle == "stale" {
        let reason = view_str(pb, "staleReason")
            .or_else(|| view_str(pb, "stale_reason"))
            .unwrap_or("Marked stale");
        lines.push(format!("⚠ {reason} — verify before running"));
    }

    if let Some(intent) = view_str(pb, "intent") {
        lines.push(format!("Intent: {intent}"));
    }

    let mut root_guard_ids: HashSet<&str> = HashSet::new();
    let mut root_guard_texts: HashSet<&str> = HashSet::new();
    if let Some(guards) = pb.get("guards").and_then(Value::as_array) {
        for guard in guards {
            if guard
                .get("closed")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(gid) = view_str(guard, "id") {
                root_guard_ids.insert(gid);
            }
            if let Some(content) = view_str(guard, "content")
                && root_guard_texts.insert(content)
            {
                lines.push(format!("   guard: {content}"));
            }
        }
    }

    if let Some(steps) = pb.get("steps").and_then(Value::as_array) {
        for (idx, step) in steps.iter().enumerate() {
            let num = idx + 1;
            let title = view_str(step, "title").unwrap_or("Step");
            let action = view_str(step, "action").unwrap_or_default();
            if action.is_empty() {
                lines.push(format!("{num}. {title}"));
            } else {
                lines.push(format!("{num}. {title}: {action}"));
            }
            if let Some(verify) = view_str(step, "verify") {
                lines.push(format!("   verify: {verify}"));
            }
            let step_custom = format_custom_pairs(step);
            if !step_custom.is_empty() {
                lines.push(format!("   {}", step_custom.join(", ")));
            }
            if let Some(guards) = step.get("guards").and_then(Value::as_array) {
                let mut step_guard_texts: HashSet<&str> = HashSet::new();
                for guard in guards {
                    if guard
                        .get("closed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    if view_str(guard, "id").is_some_and(|gid| root_guard_ids.contains(gid)) {
                        continue;
                    }
                    if let Some(content) = view_str(guard, "content")
                        && !root_guard_texts.contains(content)
                        && step_guard_texts.insert(content)
                    {
                        lines.push(format!("   guard: {content}"));
                    }
                }
            }
            if let Some(on_failure) =
                view_str(step, "onFailure").or_else(|| view_str(step, "on_failure"))
            {
                lines.push(format!("   on_failure: {on_failure}"));
            }
        }
    }

    Some(lines.join("\n"))
}

#[must_use]
pub fn summarize_playbook_view(pb: &Value) -> Option<String> {
    let id = view_str(pb, "id")?;
    let name = view_str(pb, "name");
    let mut step_parts = Vec::new();
    if let Some(steps) = pb.get("steps").and_then(Value::as_array) {
        for (idx, step) in steps.iter().take(8).enumerate() {
            let num = step
                .get("order")
                .and_then(Value::as_i64)
                .filter(|&o| o > 0)
                .unwrap_or((idx + 1) as i64);
            let title = view_str(step, "title").unwrap_or("step");
            if let Some(step_id) = view_str(step, "id") {
                step_parts.push(format!("{num}:{step_id}={title}"));
            } else {
                step_parts.push(format!("{num}={title}"));
            }
        }
    }
    let mut detail = Vec::new();
    if let Some(n) = name {
        detail.push(n.to_owned());
    }
    if !step_parts.is_empty() {
        detail.push(format!("steps: {}", step_parts.join(", ")));
    }
    if detail.is_empty() {
        Some(id.to_owned())
    } else {
        Some(format!("{id} ({})", detail.join(" | ")))
    }
}

#[must_use]
pub fn summarize_recalled_playbook(id: &str, name: &str, context: &str) -> String {
    let clean_id = id.trim();
    let clean_name = name.trim();
    let mut step_parts = Vec::new();
    for line in context.lines() {
        let trimmed = line.trim();
        let Some((prefix, rest)) = trimmed.split_once(". ") else {
            continue;
        };
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let title = rest.split_once(':').map_or(rest, |(t, _)| t).trim();
        if !title.is_empty() {
            step_parts.push(format!("{prefix}={title}"));
            if step_parts.len() >= 8 {
                break;
            }
        }
    }
    let mut detail = Vec::new();
    if !clean_name.is_empty() {
        detail.push(clean_name.to_owned());
    }
    if !step_parts.is_empty() {
        detail.push(format!("steps: {}", step_parts.join(", ")));
    }
    if detail.is_empty() {
        clean_id.to_owned()
    } else {
        format!("{clean_id} ({})", detail.join(" | "))
    }
}

pub const PLAYBOOK_INDEX_MAX_TOKENS: usize = 150;
pub const PLAYBOOK_INDEX_MAX_DECISIONS: usize = 3;
const PLAYBOOK_INDEX_NAME_CHARS: usize = 64;
const PLAYBOOK_INDEX_INTENT_CHARS: usize = 56;
const PLAYBOOK_INDEX_DECISION_CHARS: usize = 80;

fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[must_use]
pub fn render_playbook_index(
    workspace: Option<&str>,
    scoped: &[Value],
    global: &[Value],
    decisions: &[(&str, &str)],
) -> Option<(String, Vec<String>)> {
    let ws = workspace.map(str::trim).filter(|w| !w.is_empty());
    let tagged = scoped.iter().map(|pb| (pb, "")).chain(
        global
            .iter()
            .map(|pb| (pb, if ws.is_some() { " [global]" } else { "" })),
    );
    let mut seen = HashSet::new();
    let mut playbooks: Vec<(Option<String>, String)> = Vec::new();
    for (pb, tag) in tagged {
        let Some(name) = view_str(pb, "name") else {
            continue;
        };
        if !seen.insert(name.to_lowercase()) {
            continue;
        }
        let id = view_str(pb, "id").map(str::to_owned);
        let short = clip(name, PLAYBOOK_INDEX_NAME_CHARS);
        let intent_suffix = view_str(pb, "intent")
            .map(|intent| format!(" — {}", clip(intent, PLAYBOOK_INDEX_INTENT_CHARS)))
            .unwrap_or_default();
        let line = match id.as_deref() {
            Some(pid) => format!("- {pid}: {short}{tag}{intent_suffix}"),
            None => format!("- {short}{tag}{intent_suffix}"),
        };
        playbooks.push((id, line));
    }
    let mut seen_ids = HashSet::new();
    let decs: Vec<String> = decisions
        .iter()
        .map(|(id, content)| (id.trim(), content.trim()))
        .filter(|(id, content)| !id.is_empty() && !content.is_empty() && seen_ids.insert(*id))
        .take(PLAYBOOK_INDEX_MAX_DECISIONS)
        .map(|(id, content)| format!("- {id}: {}", clip(content, PLAYBOOK_INDEX_DECISION_CHARS)))
        .collect();
    if playbooks.is_empty() && decs.is_empty() {
        return None;
    }
    let pb_header = match ws {
        Some(w) => format!("Playbooks for `{w}` and global:"),
        None => "Global playbooks:".to_owned(),
    };
    let dec_header = match ws {
        Some(w) => format!("Decisions for `{w}`:"),
        None => "Decisions:".to_owned(),
    };
    let pb_footer = "Call `get` with a playbook id or `recall` with its name to load steps, then call `playbook_report`.";
    let dec_footer = "Call `get` with a decision id for its full text.";
    let cost = |line: &str| crate::curator::estimate_tokens(line) + 1;
    let total = playbooks.len() + decs.len();
    let mut used = cost("<superaligned-memory>")
        + cost("</superaligned-memory>")
        + cost(&format!("- +{total} more"));
    if !playbooks.is_empty() {
        used += cost(&pb_header) + cost(pb_footer);
    }
    if !decs.is_empty() {
        used += cost(&dec_header) + cost(dec_footer);
    }
    let n = playbooks.len().max(decs.len());
    let order = (0..n).flat_map(|i| [(true, i), (false, i)]);
    let mut keep_pb = vec![false; playbooks.len()];
    let mut keep_dec = vec![false; decs.len()];
    for (is_pb, i) in order {
        let (entry, keep) = if is_pb {
            match playbooks.get(i) {
                Some((_, line)) => (line, &mut keep_pb),
                None => continue,
            }
        } else {
            match decs.get(i) {
                Some(line) => (line, &mut keep_dec),
                None => continue,
            }
        };
        let c = cost(entry);
        if used + c > PLAYBOOK_INDEX_MAX_TOKENS {
            continue;
        }
        used += c;
        keep[i] = true;
    }
    let mut shown_pb_ids = Vec::new();
    let mut shown_pb = Vec::new();
    for ((id, line), kept) in playbooks.iter().zip(&keep_pb) {
        if *kept {
            if let Some(pid) = id {
                shown_pb_ids.push(pid.clone());
            }
            shown_pb.push(line);
        }
    }
    let shown_dec: Vec<&String> = decs
        .iter()
        .zip(&keep_dec)
        .filter(|(_, k)| **k)
        .map(|(e, _)| e)
        .collect();
    let shown = shown_pb.len() + shown_dec.len();
    if shown == 0 {
        return None;
    }
    let mut lines = vec!["<superaligned-memory>".to_owned()];
    if !shown_pb.is_empty() {
        lines.push(pb_header);
        lines.extend(shown_pb.into_iter().cloned());
    }
    if !shown_dec.is_empty() {
        lines.push(dec_header);
        lines.extend(shown_dec.into_iter().cloned());
    }
    if shown < total {
        lines.push(format!("- +{} more", total - shown));
    }
    if keep_pb.contains(&true) {
        lines.push(pb_footer.to_owned());
    }
    if keep_dec.contains(&true) {
        lines.push(dec_footer.to_owned());
    }
    lines.push("</superaligned-memory>".to_owned());
    Some((lines.join("\n"), shown_pb_ids))
}

fn step_line(line: &str) -> Option<(&str, &str)> {
    let (num, rest) = line.split_once(". ")?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((num, rest.split_once(": ").map_or(rest, |(t, _)| t)))
}

#[must_use]
pub fn compact_playbook(id: &str, context: &str) -> String {
    let mut lines = Vec::new();
    for (idx, line) in context.lines().enumerate() {
        if idx == 0 || line.starts_with("Intent: ") || line.starts_with('⚠') {
            lines.push(line.to_owned());
        } else if let Some((num, title)) = step_line(line) {
            lines.push(format!("{num}. {title}"));
        }
    }
    lines.push(format!(
        "Steps abbreviated: before running, read actions, verify checks and guards with `get` id `{id}` or `superaligned playbook show {id}`."
    ));
    lines.join("\n")
}

#[must_use]
pub fn playbook_fingerprint(context: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for line in context.lines() {
        if line.starts_with("Intent: ") {
            line.hash(&mut h);
        } else if let Some((num, title)) = step_line(line) {
            num.hash(&mut h);
            title.hash(&mut h);
        }
    }
    h.finish().max(1)
}

#[must_use]
pub fn pack_playbook_items(
    items: Vec<superaligned::aclp::ContextItem>,
    max_tokens: usize,
    max_bytes: usize,
) -> Vec<superaligned::aclp::ContextItem> {
    let mut kept = Vec::new();
    let mut used_tokens = 0usize;
    let mut used_bytes = 2usize;
    for item in items {
        let Some(id) = item.id.clone().filter(|s| !s.is_empty()) else {
            continue;
        };
        let compact = superaligned::aclp::ContextItem::with_id(
            id.clone(),
            compact_playbook(&id, &item.content),
        );
        for cand in [item, compact] {
            let tokens = crate::curator::estimate_tokens(&cand.content);
            let bytes = serde_json::to_vec(&cand)
                .map_or(usize::MAX, |b| b.len())
                .saturating_add(usize::from(!kept.is_empty()));
            if used_tokens.saturating_add(tokens) <= max_tokens
                && used_bytes.saturating_add(bytes) <= max_bytes
            {
                used_tokens += tokens;
                used_bytes += bytes;
                kept.push(cand);
                break;
            }
        }
    }
    kept
}
