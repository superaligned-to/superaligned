use serde_json::{Map, Value};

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
}

fn trimmed_str<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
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
    Some(CompositeTypeDef {
        name,
        description,
        properties,
    })
}

fn push_unique(dst: &mut Vec<String>, val: String) {
    if !dst.iter().any(|existing| existing == &val) {
        dst.push(val);
    }
}

#[must_use]
pub fn parse_composite_ontology(doc: &Value) -> Option<CompositeOntology> {
    let node_types = doc.get("node_types").and_then(Value::as_array)?;
    let mut root_types = Vec::new();
    let mut item_types = Vec::new();

    for raw_nt in node_types {
        let Some(obj) = raw_nt.as_object() else {
            continue;
        };
        let extractable = obj.get("extract").and_then(Value::as_bool) != Some(false);
        if !extractable {
            continue;
        }
        match trimmed_str(obj, "role") {
            Some("composite") => {
                if let Some(def) = parse_type_def(obj) {
                    root_types.push(def);
                }
            }
            Some("composite_item") => {
                if let Some(def) = parse_type_def(obj) {
                    item_types.push(def);
                }
            }
            _ => {}
        }
    }

    if root_types.is_empty() {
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

    Some(CompositeOntology {
        root_types,
        item_types,
        entry_edges,
        sequence_edges,
        guard_edges,
        dependency_edges,
        recovery_edges,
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
            }],
            entry_edges: vec!["starts_at".to_owned()],
            sequence_edges: vec!["next".to_owned()],
            guard_edges: vec!["guarded_by".to_owned()],
            dependency_edges: vec!["depends_on".to_owned()],
            recovery_edges: vec!["on_failure".to_owned()],
        }
    }
}

fn format_type_spec(def: &CompositeTypeDef) -> String {
    if def.properties.is_empty() {
        return def.name.clone();
    }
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
    format!("{} ({})", def.name, parts.join("; "))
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
    lines.push(format!(
        "Structured multi-step workflows (ontology composite types: {}):",
        root_names.join(", ")
    ));
    lines.push(format!(
        "- Composite root node type(s): {}",
        root_specs.join(" | ")
    ));
    if !item_specs.is_empty() {
        lines.push(format!(
            "- Ordered item node type(s): {}",
            item_specs.join(" | ")
        ));
    }
    if !edge_parts.is_empty() {
        lines.push(format!(
            "- Declared composite edges: {}",
            edge_parts.join("; ")
        ));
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

    lines.push(format!(
        "- Keep 1-liners flat: never decompose a trivial single-line command or note into a {primary_root} subgraph; store single-line instructions as regular flat procedure memories."
    ));
    lines.push(format!(
        "- Capture real multi-step operational workflows (2+ ordered items with verification checks, dependencies, or failure-to-recovery paths, especially when a tool call failed with status: failure and later succeeded after a workaround). {wire_hint}{aux_suffix}."
    ));
    lines.push(format!(
        "- Upsert in place (never duplicate): before creating a new {primary_root}, inspect existing workspace {primary_root} nodes via search/list (and any delivered ids in the session prompt). If one already matches the same workspace and intent, patch it with set_node or attach new guard/recovery edges to the affected item instead of creating a duplicate."
    ));
    lines.push(format!(
        "- Report execution outcomes with playbook_report: if the session lists delivered {primary_root} ids and followed one cleanly to completion, call playbook_report with outcome=\"succeeded\" and the session agent (which increments success_count and heals stale back to active). If a delivered {primary_root} hit a failure on an item and recovered, call playbook_report with outcome=\"failed\", failed_step_id, guard_content, and recovery."
    ));

    lines.join("\n")
}

fn view_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[must_use]
pub fn render_playbook_block_from_view(pb: &Value) -> Option<String> {
    let kind_upper = view_str(pb, "nodeType")
        .unwrap_or("playbook")
        .to_ascii_uppercase();
    let name = view_str(pb, "name")?;
    let lifecycle = view_str(pb, "lifecycle").unwrap_or("active");
    let success_count = pb.get("successCount").and_then(Value::as_i64).unwrap_or(0);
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

    let mut lines = Vec::new();
    lines.push(format!("[{kind_upper}: {name} | {status}{ws_suffix}]"));

    if lifecycle == "stale" {
        let reason = view_str(pb, "staleReason").unwrap_or("Marked stale");
        lines.push(format!("⚠ {reason} — verify before running"));
    }

    if let Some(intent) = view_str(pb, "intent") {
        lines.push(format!("Intent: {intent}"));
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
            if let Some(guards) = step.get("guards").and_then(Value::as_array) {
                for guard in guards {
                    if guard
                        .get("closed")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    if let Some(content) = view_str(guard, "content") {
                        lines.push(format!("   guard: {content}"));
                    }
                }
            }
            if let Some(on_failure) = view_str(step, "onFailure") {
                lines.push(format!("   on_failure: {on_failure}"));
            }
        }
    }

    Some(lines.join("\n"))
}
