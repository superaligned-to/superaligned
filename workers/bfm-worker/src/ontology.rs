//! Dynamic ontology introspection and extraction schema / prompt generation.
//!
//! Reads the destination graph's [`OntologyDocument`] returned by
//! `GET /v1/graphs/{graph}/ontology` and derives:
//! - A strict JSON Schema for extraction output (`build_extraction_schema`)
//! - An OpenAI-compatible function tool specification (`build_extraction_tool`)
//! - A system prompt describing declared node types, edge types, properties,
//!   domain/range constraints, per-graph extraction instructions, and related
//!   existing nodes (`build_system_prompt`).

use std::fmt::Write as _;

use bfm::graphs::{GraphNodeRecord, OntologyDocument};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const SNIPPET: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Related {
    pub id: String,
    pub kind: String,
    pub text: String,
}

impl Related {
    #[must_use]
    pub fn of(node: &GraphNodeRecord) -> Option<Self> {
        if node.kind == "turn" || node.kind == "alias" {
            return None;
        }
        let text = node.content.clone().or_else(|| {
            node.properties
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })?;
        Some(Self {
            id: node.id.clone(),
            kind: node.kind.clone(),
            text: text.chars().take(SNIPPET).collect(),
        })
    }
}

/// Property declaration attached to a node type or edge type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertySpec {
    pub name: String,
    #[serde(default = "default_value_type")]
    pub value_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
}

fn default_value_type() -> String {
    "any".to_owned()
}

/// Node type declared by a graph's ontology.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeTypeSpec {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub extends: Vec<String>,
    #[serde(default)]
    pub properties: Vec<PropertySpec>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub extract: Option<bool>,
    #[serde(default)]
    pub fallback: bool,
}

/// Edge type declared by a graph's ontology.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeTypeSpec {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub extends: Vec<String>,
    #[serde(default)]
    pub domain: Vec<String>,
    #[serde(default)]
    pub range: Vec<String>,
    #[serde(default)]
    pub properties: Vec<PropertySpec>,
}

/// Typed representation of a destination graph's ontology.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OntologySpec {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub node_types: Vec<NodeTypeSpec>,
    #[serde(default)]
    pub edge_types: Vec<EdgeTypeSpec>,
}

impl OntologySpec {
    /// Parses an SDK [`OntologyDocument`] into a typed [`OntologySpec`].
    #[must_use]
    pub fn from_document(doc: &OntologyDocument) -> Self {
        let node_types = doc
            .node_types
            .iter()
            .filter_map(|v| serde_json::from_value::<NodeTypeSpec>(v.clone()).ok())
            .collect();
        let edge_types = doc
            .edge_types
            .iter()
            .filter_map(|v| serde_json::from_value::<EdgeTypeSpec>(v.clone()).ok())
            .collect();
        Self {
            name: doc.name.clone(),
            node_types,
            edge_types,
        }
    }

    #[must_use]
    pub fn declares(&self, node: &str, edge: &str) -> bool {
        self.is_schemaless()
            || (self.node_types.iter().any(|nt| nt.name == node)
                && (edge.is_empty() || self.edge_types.iter().any(|et| et.name == edge)))
    }

    /// True when the graph has no declared node or edge types (schemaless).
    #[must_use]
    pub fn is_schemaless(&self) -> bool {
        self.node_types.is_empty() && self.edge_types.is_empty()
    }

    /// True when the ontology declares memory-profile categories (`kind == "category"`).
    #[must_use]
    pub fn is_memory_profile(&self) -> bool {
        self.node_types
            .iter()
            .any(|nt| nt.kind.as_deref() == Some("category"))
    }

    /// Node types eligible for extraction (`extract != Some(false)`).
    #[must_use]
    pub fn extractable_node_types(&self) -> Vec<&NodeTypeSpec> {
        self.node_types
            .iter()
            .filter(|nt| nt.extract != Some(false))
            .collect()
    }

    /// Memory category names when the ontology uses memory-profile categories.
    #[must_use]
    pub fn memory_categories(&self) -> Vec<String> {
        self.node_types
            .iter()
            .filter(|nt| nt.kind.as_deref() == Some("category") && nt.extract != Some(false))
            .map(|nt| nt.name.clone())
            .collect()
    }

    /// Fallback node type declared by the ontology, or the first extractable node type.
    #[must_use]
    pub fn fallback_node_type(&self) -> Option<&NodeTypeSpec> {
        let extractable = self.extractable_node_types();
        extractable
            .iter()
            .copied()
            .find(|nt| nt.fallback)
            .or_else(|| extractable.first().copied())
    }
}

fn json_schema_for_property(prop: &PropertySpec) -> Value {
    let mut obj = Map::new();
    match prop.value_type.as_str() {
        "string" => {
            obj.insert("type".to_owned(), json!("string"));
        }
        "number" => {
            obj.insert("type".to_owned(), json!("number"));
        }
        "integer" => {
            obj.insert("type".to_owned(), json!("integer"));
        }
        "boolean" => {
            obj.insert("type".to_owned(), json!("boolean"));
        }
        "timestamp" => {
            obj.insert("type".to_owned(), json!("string"));
            obj.insert("format".to_owned(), json!("date-time"));
        }
        "array" => {
            obj.insert("type".to_owned(), json!("array"));
        }
        "object" => {
            obj.insert("type".to_owned(), json!("object"));
        }
        _ => {}
    }
    if let Some(desc) = &prop.description
        && !desc.trim().is_empty()
    {
        obj.insert("description".to_owned(), json!(desc));
    }
    Value::Object(obj)
}

fn properties_object_schema(props: &[PropertySpec]) -> Value {
    let mut prop_map = Map::new();
    let mut required = Vec::new();
    for p in props {
        prop_map.insert(p.name.clone(), json_schema_for_property(p));
        if p.required {
            required.push(json!(p.name));
        }
    }
    let mut schema = Map::new();
    schema.insert("type".to_owned(), json!("object"));
    if !prop_map.is_empty() {
        schema.insert("properties".to_owned(), Value::Object(prop_map));
    }
    if !required.is_empty() {
        schema.insert("required".to_owned(), Value::Array(required));
    }
    Value::Object(schema)
}

fn node_item_schema(ontology: &OntologySpec) -> Value {
    let extractable = ontology.extractable_node_types();
    if extractable.is_empty() {
        return json!({
            "type": "object",
            "properties": {
                "ref_id": { "type": "string", "description": "Optional intra-batch reference id for edge wiring." },
                "type": { "type": "string" },
                "properties": { "type": "object" },
                "valid_at": { "type": "string", "format": "date-time" }
            },
            "required": ["type", "properties"]
        });
    }

    let variants: Vec<Value> = extractable
        .iter()
        .map(|nt| {
            let mut variant = Map::new();
            variant.insert("type".to_owned(), json!("object"));
            if let Some(desc) = &nt.description {
                variant.insert("description".to_owned(), json!(desc));
            }
            variant.insert(
                "properties".to_owned(),
                json!({
                    "ref_id": {
                        "type": "string",
                        "description": "Optional intra-batch reference id that edges in this batch can point to."
                    },
                    "type": { "const": nt.name },
                    "properties": properties_object_schema(&nt.properties),
                    "valid_at": { "type": "string", "format": "date-time" }
                }),
            );
            variant.insert("required".to_owned(), json!(["type", "properties"]));
            Value::Object(variant)
        })
        .collect();

    let type_names: Vec<Value> = extractable.iter().map(|nt| json!(nt.name)).collect();
    json!({
        "type": "object",
        "properties": {
            "ref_id": { "type": "string" },
            "type": { "type": "string", "enum": type_names },
            "properties": { "type": "object" },
            "valid_at": { "type": "string", "format": "date-time" }
        },
        "required": ["type", "properties"],
        "anyOf": variants
    })
}

fn edge_item_schema(ontology: &OntologySpec) -> Value {
    if ontology.edge_types.is_empty() {
        return json!({
            "type": "object",
            "properties": {
                "type": { "type": "string" },
                "from": { "type": "string", "description": "Existing node id or intra-batch ref_id." },
                "to": { "type": "string", "description": "Existing node id or intra-batch ref_id." },
                "properties": { "type": "object" },
                "valid_at": { "type": "string", "format": "date-time" }
            },
            "required": ["type", "from", "to"]
        });
    }

    let variants: Vec<Value> = ontology
        .edge_types
        .iter()
        .map(|et| {
            let mut desc_parts = Vec::new();
            if let Some(d) = &et.description {
                desc_parts.push(d.clone());
            }
            if !et.domain.is_empty() || !et.range.is_empty() {
                desc_parts.push(format!(
                    "domain: [{}] -> range: [{}]",
                    et.domain.join(", "),
                    et.range.join(", ")
                ));
            }
            let mut variant = Map::new();
            variant.insert("type".to_owned(), json!("object"));
            if !desc_parts.is_empty() {
                variant.insert("description".to_owned(), json!(desc_parts.join(" | ")));
            }
            variant.insert(
                "properties".to_owned(),
                json!({
                    "type": { "const": et.name },
                    "from": { "type": "string", "description": "Source node id or intra-batch ref_id." },
                    "to": { "type": "string", "description": "Target node id or intra-batch ref_id." },
                    "properties": properties_object_schema(&et.properties),
                    "valid_at": { "type": "string", "format": "date-time" }
                }),
            );
            variant.insert("required".to_owned(), json!(["type", "from", "to"]));
            Value::Object(variant)
        })
        .collect();

    let edge_names: Vec<Value> = ontology
        .edge_types
        .iter()
        .map(|et| json!(et.name))
        .collect();
    json!({
        "type": "object",
        "properties": {
            "type": { "type": "string", "enum": edge_names },
            "from": { "type": "string" },
            "to": { "type": "string" },
            "properties": { "type": "object" },
            "valid_at": { "type": "string", "format": "date-time" }
        },
        "required": ["type", "from", "to"],
        "anyOf": variants
    })
}

/// Generates a JSON Schema for extraction output dynamically from `ontology`.
#[must_use]
pub fn build_extraction_schema(ontology: &OntologySpec) -> Value {
    let mut root_props = Map::new();

    root_props.insert(
        "nodes".to_owned(),
        json!({
            "type": "array",
            "description": "New graph nodes to add according to the destination graph's ontology.",
            "items": node_item_schema(ontology)
        }),
    );

    root_props.insert(
        "edges".to_owned(),
        json!({
            "type": "array",
            "description": "New graph edges connecting existing node ids or intra-batch ref_ids.",
            "items": edge_item_schema(ontology)
        }),
    );

    let update_type_schema = {
        let names: Vec<Value> = ontology
            .extractable_node_types()
            .iter()
            .map(|nt| json!(nt.name))
            .collect();
        if names.is_empty() {
            json!({ "type": "string" })
        } else {
            json!({ "type": "string", "enum": names })
        }
    };
    root_props.insert(
        "updates".to_owned(),
        json!({
            "type": "array",
            "description": "Updates to existing open graph nodes by id.",
            "items": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "type": update_type_schema,
                    "properties": { "type": "object" },
                    "valid_at": { "type": "string", "format": "date-time" }
                },
                "required": ["id", "type", "properties"]
            }
        }),
    );

    root_props.insert(
        "close_nodes".to_owned(),
        json!({
            "type": "array",
            "description": "Existing node ids to close because they are superseded or retired.",
            "items": { "type": "string" }
        }),
    );

    root_props.insert(
        "close_edges".to_owned(),
        json!({
            "type": "array",
            "description": "Existing edge ids to close because the relationship no longer holds.",
            "items": { "type": "string" }
        }),
    );

    if ontology.is_schemaless() || ontology.is_memory_profile() {
        let cats = ontology.memory_categories();
        let category_schema = if cats.is_empty() {
            json!({ "type": "string", "enum": ["fact", "preference", "decision", "event"] })
        } else {
            json!({ "type": "string", "enum": cats })
        };
        root_props.insert(
            "memories".to_owned(),
            json!({
                "type": "array",
                "description": "Durable memories to write when operating on a memory-profile or schemaless graph.",
                "items": {
                    "type": "object",
                    "properties": {
                        "content": { "type": "string" },
                        "category": category_schema,
                        "entity_ref": { "type": ["string", "null"] },
                        "tags": { "type": "array", "items": { "type": "string" } },
                        "valid_at": { "type": ["string", "null"], "format": "date-time" }
                    },
                    "required": ["content", "category"]
                }
            }),
        );
        root_props.insert(
            "retractions".to_owned(),
            json!({
                "type": "array",
                "description": "Existing memory ids to retract when invalidated.",
                "items": {
                    "type": "object",
                    "properties": {
                        "target_id": { "type": "string" },
                        "reason": { "type": "string" }
                    },
                    "required": ["target_id"]
                }
            }),
        );
    }

    root_props.insert(
        "aliases".to_owned(),
        json!({
            "type": "array",
            "description": "Entity resolution decisions linking an alias or duplicate name to a canonical entity.",
            "items": {
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "same": { "type": "boolean" },
                    "reason": { "type": "string" }
                },
                "required": ["from", "to", "same"]
            }
        }),
    );

    json!({
        "type": "object",
        "properties": Value::Object(root_props),
        "additionalProperties": false
    })
}

/// Builds an OpenAI-compatible function tool specification from `ontology`.
#[must_use]
pub fn build_extraction_tool(ontology: &OntologySpec) -> Value {
    let label = ontology.name.as_deref().unwrap_or("destination");
    json!({
        "type": "function",
        "function": {
            "name": "commit_extraction",
            "description": format!(
                "Commit extracted nodes, edges, updates, maintenance closures, and entity aliases conforming to the {label} ontology."
            ),
            "parameters": build_extraction_schema(ontology)
        }
    })
}

/// Builds the extraction system prompt dynamically from the destination graph's
/// ontology, optional per-graph extraction instructions, and related existing nodes.
#[must_use]
pub fn build_system_prompt(
    ontology: &OntologySpec,
    graph: &str,
    instructions: Option<&str>,
    related: &[Related],
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "You are a knowledge extraction worker targeting BFM graph \"{graph}\"."
    );

    if let Some(name) = &ontology.name {
        let _ = writeln!(out, "Destination ontology: {name}.");
    }

    if ontology.is_schemaless() {
        let _ = writeln!(
            out,
            "The destination graph is schemaless. You may emit durable memories (fact, preference, decision, event) or typed nodes and edges."
        );
    } else {
        let _ = writeln!(
            out,
            "Organize all extracted knowledge strictly according to the destination graph's declared ontology below. Do NOT invent undeclared node types or edge types."
        );

        let extractable = ontology.extractable_node_types();
        if !extractable.is_empty() {
            let _ = writeln!(out, "\nDeclared node types:");
            for nt in extractable {
                let _ = write!(out, "- {}", nt.name);
                if !nt.extends.is_empty() {
                    let _ = write!(out, " (extends: {})", nt.extends.join(", "));
                }
                if let Some(desc) = &nt.description {
                    let _ = write!(out, ": {desc}");
                }
                let _ = writeln!(out);
                for p in &nt.properties {
                    let req = if p.required { ", required" } else { "" };
                    let _ = write!(out, "    * {}: {}{req}", p.name, p.value_type);
                    if let Some(desc) = &p.description {
                        let _ = write!(out, " — {desc}");
                    }
                    let _ = writeln!(out);
                }
            }
        }

        if !ontology.edge_types.is_empty() {
            let _ = writeln!(out, "\nDeclared edge types:");
            for et in &ontology.edge_types {
                let _ = write!(out, "- {}", et.name);
                if !et.domain.is_empty() || !et.range.is_empty() {
                    let _ = write!(
                        out,
                        " ([{}] -> [{}])",
                        et.domain.join(", "),
                        et.range.join(", ")
                    );
                }
                if let Some(desc) = &et.description {
                    let _ = write!(out, ": {desc}");
                }
                let _ = writeln!(out);
                for p in &et.properties {
                    let req = if p.required { ", required" } else { "" };
                    let _ = write!(out, "    * {}: {}{req}", p.name, p.value_type);
                    if let Some(desc) = &p.description {
                        let _ = write!(out, " — {desc}");
                    }
                    let _ = writeln!(out);
                }
            }
        }
    }

    if let Some(instr) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = writeln!(out, "\nGraph-specific extraction instructions:\n{instr}");
    }

    if !related.is_empty() {
        let _ = writeln!(
            out,
            "\nRelated existing nodes in graph \"{graph}\" (reuse or update ids, retract stale memories, emit aliases for duplicate entities):"
        );
        for n in related {
            let _ = writeln!(out, "- {} (type: {}): {}", n.id, n.kind, n.text);
        }
    }

    let _ = writeln!(
        out,
        "\nReturn strict JSON matching the extraction schema (or invoke the `commit_extraction` tool). \
         Use `ref_id` on new nodes so `edges` in the same batch can connect them. \
         Return empty arrays if nothing durable is present."
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incident_ontology() -> OntologySpec {
        let doc = OntologyDocument {
            name: Some("incident_ops".to_owned()),
            node_types: vec![
                json!({
                    "name": "incident",
                    "description": "A production outage or degradation",
                    "properties": [
                        { "name": "title", "value_type": "string", "required": true },
                        { "name": "severity", "value_type": "string", "required": true }
                    ]
                }),
                json!({
                    "name": "service",
                    "description": "A deployable service",
                    "properties": [
                        { "name": "name", "value_type": "string", "required": true },
                        { "name": "tier", "value_type": "integer", "required": false }
                    ]
                }),
            ],
            edge_types: vec![json!({
                "name": "affects",
                "description": "Links an incident to an impacted service",
                "domain": ["incident"],
                "range": ["service"]
            })],
            extra: Default::default(),
        };
        OntologySpec::from_document(&doc)
    }

    #[test]
    fn generates_dynamic_schema_for_custom_incident_ontology() {
        let spec = incident_ontology();
        assert!(!spec.is_schemaless());
        assert!(!spec.is_memory_profile());

        let schema = build_extraction_schema(&spec);
        let node_enum = schema
            .pointer("/properties/nodes/items/properties/type/enum")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(node_enum, vec![json!("incident"), json!("service")]);

        let edge_enum = schema
            .pointer("/properties/edges/items/properties/type/enum")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        assert_eq!(edge_enum, vec![json!("affects")]);

        // Custom non-memory ontology should not force memory categories.
        assert!(schema.pointer("/properties/memories").is_none());

        let tool = build_extraction_tool(&spec);
        assert_eq!(
            tool.pointer("/function/name"),
            Some(&json!("commit_extraction"))
        );
    }

    #[test]
    fn generates_prompt_with_ontology_and_graph_instructions() {
        let spec = incident_ontology();
        let related = [Related {
            id: "n1".to_owned(),
            kind: "service".to_owned(),
            text: "checkout api".to_owned(),
        }];

        let prompt = build_system_prompt(
            &spec,
            "ops",
            Some("Always capture P0 and P1 severities."),
            &related,
        );
        assert!(prompt.contains("incident_ops"));
        assert!(prompt.contains("- incident"));
        assert!(prompt.contains("title: string, required"));
        assert!(prompt.contains("- affects ([incident] -> [service])"));
        assert!(prompt.contains("Always capture P0 and P1 severities."));
        assert!(prompt.contains("- n1 (type: service): checkout api"));
    }
}
