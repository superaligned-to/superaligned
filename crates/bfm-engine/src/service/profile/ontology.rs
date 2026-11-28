//! Conversion between BFM profile TOML / `OntologyDocument` and atomic
//! mutation batch operations for ontology graphs.

use std::collections::{HashMap, HashSet};

use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{
    EdgeTypeSpec, MAX_EDGE_TYPES, MAX_NODE_TYPES, MAX_PROPERTIES, META_DOMAIN, META_EDGE_TYPE,
    META_EXTENDS, META_HAS_PROPERTY, META_NODE_TYPE, META_PROPERTY_DEF, META_RANGE, NodeTypeSpec,
    OntologyDocument, compile_ontology, edge_role_str,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::parse::parse_profile;
use super::types::Vocabulary as ProfileVocabulary;
use crate::service::service::{
    BatchAddEdgeOp, BatchAddNodeOp, BatchCloseEdgeOp, BatchCloseNodeOp, BatchMutation,
};

/// Wire format accepted by ontology import and produced by ontology export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OntologyFormat {
    Json,
    ProfileToml,
}

impl OntologyFormat {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" | "application/json" => Some(Self::Json),
            "toml" | "profile-toml" | "profile_toml" | "application/toml" => {
                Some(Self::ProfileToml)
            }
            _ => None,
        }
    }
}

/// Parses an ontology import payload in the given format into an [`OntologyDocument`].
pub fn parse_ontology_payload(
    format: OntologyFormat,
    payload: &str,
) -> Result<OntologyDocument, String> {
    match format {
        OntologyFormat::Json => serde_json::from_str::<OntologyDocument>(payload)
            .map_err(|e| format!("invalid ontology JSON: {e}")),
        OntologyFormat::ProfileToml => parse_profile_toml_to_document(payload),
    }
}

/// Parses a profile TOML string into an [`OntologyDocument`].
pub fn parse_profile_toml_to_document(toml_text: &str) -> Result<OntologyDocument, String> {
    let profile = parse_profile(toml_text, None).map_err(|e| e.to_string())?;
    let vocab = ProfileVocabulary {
        instructions: profile.instructions,
        entity_types: profile.entity_types,
        categories: profile.categories,
        edge_types: profile.edge_types,
    };
    Ok(profile_to_document(&vocab, Some(&profile.id)))
}

/// Converts a resolved [`ProfileVocabulary`] into an [`OntologyDocument`].
#[must_use]
pub fn profile_to_document(profile: &ProfileVocabulary, name: Option<&str>) -> OntologyDocument {
    let mut node_types = Vec::new();
    let mut node_names = HashSet::new();

    for (idx, cat) in profile.categories.iter().enumerate() {
        if !node_names.insert(cat.name.clone()) {
            continue;
        }
        node_types.push(NodeTypeSpec {
            name: cat.name.clone(),
            description: (!cat.desc.is_empty()).then(|| cat.desc.clone()),
            extends: Vec::new(),
            properties: Vec::new(),
            kind: Some("category".to_owned()),
            base_importance: Some(cat.base_importance),
            actor: None,
            dashed: None,
            extract: Some(cat.extract),
            fallback: idx == 0,
        });
    }

    for ent in &profile.entity_types {
        if !node_names.insert(ent.prefix.clone()) {
            continue;
        }
        node_types.push(NodeTypeSpec {
            name: ent.prefix.clone(),
            description: (!ent.desc.is_empty()).then(|| ent.desc.clone()),
            extends: Vec::new(),
            properties: Vec::new(),
            kind: Some("entity".to_owned()),
            base_importance: None,
            actor: Some(ent.actor),
            dashed: Some(ent.dashed),
            extract: Some(ent.extract),
            fallback: false,
        });
    }

    let mut edge_types = Vec::new();
    let mut edge_names = HashSet::new();
    for edge in &profile.edge_types {
        if !edge_names.insert(edge.name.clone()) {
            continue;
        }
        let domain: Vec<String> = edge
            .from
            .iter()
            .filter(|n| node_names.contains(*n))
            .cloned()
            .collect();
        let range: Vec<String> = edge
            .to
            .iter()
            .filter(|n| node_names.contains(*n))
            .cloned()
            .collect();
        edge_types.push(EdgeTypeSpec {
            name: edge.name.clone(),
            description: (!edge.desc.is_empty()).then(|| edge.desc.clone()),
            extends: Vec::new(),
            domain,
            range,
            properties: Vec::new(),
            weight: Some(edge.weight),
            timeless: Some(edge.timeless),
            role: edge.role.map(|r| edge_role_str(r).to_owned()),
        });
    }

    OntologyDocument {
        name: name.map(str::to_owned),
        node_types,
        edge_types,
    }
}

/// Exports an [`OntologyDocument`] to JSON or profile TOML text.
pub fn render_ontology_payload(
    format: OntologyFormat,
    doc: &OntologyDocument,
) -> Result<String, String> {
    match format {
        OntologyFormat::Json => {
            serde_json::to_string_pretty(doc).map_err(|e| format!("serialize ontology JSON: {e}"))
        }
        OntologyFormat::ProfileToml => Ok(document_to_profile_toml(doc)),
    }
}

/// Renders an [`OntologyDocument`] in BFM profile TOML format.
#[must_use]
pub fn document_to_profile_toml(doc: &OntologyDocument) -> String {
    let mut out = String::new();
    let id = doc.name.as_deref().unwrap_or("exported");
    out.push_str(&format!("id = {}\n", toml_quote(id)));

    for nt in &doc.node_types {
        if nt.kind.as_deref() == Some("category") {
            out.push_str("\n[[categories]]\n");
            out.push_str(&format!("name = {}\n", toml_quote(&nt.name)));
            let desc = nt.description.as_deref().unwrap_or(&nt.name);
            out.push_str(&format!("desc = {}\n", toml_quote(desc)));
            if let Some(imp) = nt.base_importance {
                out.push_str(&format!("base_importance = {imp}\n"));
            }
            if nt.extract == Some(false) {
                out.push_str("extract = false\n");
            }
        }
    }

    for nt in &doc.node_types {
        if nt.kind.as_deref() != Some("category") {
            out.push_str("\n[[entity_types]]\n");
            out.push_str(&format!("prefix = {}\n", toml_quote(&nt.name)));
            let desc = nt.description.as_deref().unwrap_or(&nt.name);
            out.push_str(&format!("desc = {}\n", toml_quote(desc)));
            if nt.actor == Some(true) {
                out.push_str("actor = true\n");
            }
            if nt.dashed == Some(true) {
                out.push_str("dashed = true\n");
            }
            if nt.extract == Some(false) {
                out.push_str("extract = false\n");
            }
        }
    }

    for et in &doc.edge_types {
        out.push_str("\n[[edge_types]]\n");
        out.push_str(&format!("name = {}\n", toml_quote(&et.name)));
        let desc = et.description.as_deref().unwrap_or(&et.name);
        out.push_str(&format!("desc = {}\n", toml_quote(desc)));
        if let Some(role) = &et.role {
            out.push_str(&format!("role = {}\n", toml_quote(role)));
        }
        if !et.domain.is_empty() {
            let items: Vec<String> = et.domain.iter().map(|d| toml_quote(d)).collect();
            out.push_str(&format!("from = [{}]\n", items.join(", ")));
        }
        if !et.range.is_empty() {
            let items: Vec<String> = et.range.iter().map(|r| toml_quote(r)).collect();
            out.push_str(&format!("to = [{}]\n", items.join(", ")));
        }
        if let Some(w) = et.weight {
            out.push_str(&format!("weight = {w}\n"));
        }
        if et.timeless == Some(true) {
            out.push_str("timeless = true\n");
        }
    }

    out
}

fn toml_quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

/// Translates an [`OntologyDocument`] into atomic [`BatchMutation`] operations
/// that replace the current ontology graph snapshot while preserving prior
/// revisions as history.
#[must_use]
pub fn document_to_batch_ops(
    doc: &OntologyDocument,
    existing_nodes: &[Node],
    existing_edges: &[Edge],
) -> Vec<BatchMutation> {
    let mut ops = Vec::new();

    for edge in existing_edges {
        ops.push(BatchMutation::CloseEdge(BatchCloseEdgeOp {
            id: edge.id.clone(),
        }));
    }
    for node in existing_nodes {
        ops.push(BatchMutation::CloseNode(BatchCloseNodeOp {
            id: node.id.clone(),
        }));
    }

    for nt in &doc.node_types {
        let mut props = Map::new();
        props.insert("name".to_owned(), Value::String(nt.name.clone()));
        if let Some(desc) = &nt.description {
            props.insert("description".to_owned(), Value::String(desc.clone()));
        }
        if let Some(kind) = &nt.kind {
            props.insert("kind".to_owned(), Value::String(kind.clone()));
        }
        if let Some(imp) = nt.base_importance {
            props.insert("base_importance".to_owned(), Value::from(imp));
        }
        if let Some(actor) = nt.actor {
            props.insert("actor".to_owned(), Value::Bool(actor));
        }
        if let Some(dashed) = nt.dashed {
            props.insert("dashed".to_owned(), Value::Bool(dashed));
        }
        if let Some(extract) = nt.extract {
            props.insert("extract".to_owned(), Value::Bool(extract));
        }
        if nt.fallback {
            props.insert("fallback".to_owned(), Value::Bool(true));
        }
        ops.push(BatchMutation::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("nt:{}", nt.name)),
            kind: META_NODE_TYPE.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
        }));
    }

    for et in &doc.edge_types {
        let mut props = Map::new();
        props.insert("name".to_owned(), Value::String(et.name.clone()));
        if let Some(desc) = &et.description {
            props.insert("description".to_owned(), Value::String(desc.clone()));
        }
        if let Some(w) = et.weight {
            props.insert("weight".to_owned(), Value::from(w));
        }
        if let Some(timeless) = et.timeless {
            props.insert("timeless".to_owned(), Value::Bool(timeless));
        }
        if let Some(role) = &et.role {
            props.insert("role".to_owned(), Value::String(role.clone()));
        }
        ops.push(BatchMutation::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("et:{}", et.name)),
            kind: META_EDGE_TYPE.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
        }));
    }

    // Properties for node types
    for nt in &doc.node_types {
        let owner_ref = format!("nt:{}", nt.name);
        for prop in &nt.properties {
            let prop_ref = format!("prop:nt:{}:{}", nt.name, prop.name);
            let mut props = Map::new();
            props.insert("name".to_owned(), Value::String(prop.name.clone()));
            props.insert(
                "value_type".to_owned(),
                Value::String(prop.value_type.as_str().to_owned()),
            );
            if prop.required {
                props.insert("required".to_owned(), Value::Bool(true));
            }
            if let Some(desc) = &prop.description {
                props.insert("description".to_owned(), Value::String(desc.clone()));
            }
            ops.push(BatchMutation::AddNode(BatchAddNodeOp {
                ref_id: Some(prop_ref.clone()),
                kind: META_PROPERTY_DEF.to_owned(),
                properties: props,
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
            ops.push(BatchMutation::AddEdge(BatchAddEdgeOp {
                kind: META_HAS_PROPERTY.to_owned(),
                from: owner_ref.clone(),
                to: prop_ref,
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
        }
    }

    // Properties for edge types
    for et in &doc.edge_types {
        let owner_ref = format!("et:{}", et.name);
        for prop in &et.properties {
            let prop_ref = format!("prop:et:{}:{}", et.name, prop.name);
            let mut props = Map::new();
            props.insert("name".to_owned(), Value::String(prop.name.clone()));
            props.insert(
                "value_type".to_owned(),
                Value::String(prop.value_type.as_str().to_owned()),
            );
            if prop.required {
                props.insert("required".to_owned(), Value::Bool(true));
            }
            if let Some(desc) = &prop.description {
                props.insert("description".to_owned(), Value::String(desc.clone()));
            }
            ops.push(BatchMutation::AddNode(BatchAddNodeOp {
                ref_id: Some(prop_ref.clone()),
                kind: META_PROPERTY_DEF.to_owned(),
                properties: props,
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
            ops.push(BatchMutation::AddEdge(BatchAddEdgeOp {
                kind: META_HAS_PROPERTY.to_owned(),
                from: owner_ref.clone(),
                to: prop_ref,
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
        }
    }

    // Extends edges
    for nt in &doc.node_types {
        for sup in &nt.extends {
            ops.push(BatchMutation::AddEdge(BatchAddEdgeOp {
                kind: META_EXTENDS.to_owned(),
                from: format!("nt:{}", nt.name),
                to: format!("nt:{sup}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
        }
    }
    for et in &doc.edge_types {
        for sup in &et.extends {
            ops.push(BatchMutation::AddEdge(BatchAddEdgeOp {
                kind: META_EXTENDS.to_owned(),
                from: format!("et:{}", et.name),
                to: format!("et:{sup}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
        }
        for dom in &et.domain {
            ops.push(BatchMutation::AddEdge(BatchAddEdgeOp {
                kind: META_DOMAIN.to_owned(),
                from: format!("et:{}", et.name),
                to: format!("nt:{dom}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
        }
        for rng in &et.range {
            ops.push(BatchMutation::AddEdge(BatchAddEdgeOp {
                kind: META_RANGE.to_owned(),
                from: format!("et:{}", et.name),
                to: format!("nt:{rng}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
            }));
        }
    }

    ops
}

/// Validates an [`OntologyDocument`] in memory (type/property caps, metamodel
/// schemas, cycles, inheritance depth, and dangling type references) before
/// translating it into batch mutations against storage.
pub fn validate_ontology_document(doc: &OntologyDocument) -> Result<(), String> {
    if doc.node_types.len() > MAX_NODE_TYPES {
        return Err(format!(
            "ontology exceeds max node types ({MAX_NODE_TYPES})"
        ));
    }
    if doc.edge_types.len() > MAX_EDGE_TYPES {
        return Err(format!(
            "ontology exceeds max edge types ({MAX_EDGE_TYPES})"
        ));
    }
    let prop_count: usize = doc
        .node_types
        .iter()
        .map(|nt| nt.properties.len())
        .chain(doc.edge_types.iter().map(|et| et.properties.len()))
        .sum();
    if prop_count > MAX_PROPERTIES {
        return Err(format!(
            "ontology exceeds max properties ({MAX_PROPERTIES})"
        ));
    }

    let ops = document_to_batch_ops(doc, &[], &[]);
    let mut nodes: Vec<Node> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut ref_to_id: HashMap<String, String> = HashMap::new();
    for (idx, op) in ops.into_iter().enumerate() {
        match op {
            BatchMutation::AddNode(node_op) => {
                let id = format!("syn:{idx}");
                if let Some(ref_id) = node_op.ref_id
                    && ref_to_id.insert(ref_id.clone(), id.clone()).is_some()
                {
                    let name = node_op
                        .properties
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&ref_id);
                    return Err(format!("{} {name:?} is defined twice", node_op.kind));
                }
                nodes.push(Node {
                    id,
                    kind: node_op.kind,
                    properties: node_op.properties,
                    content: None,
                    valid_at: node_op.valid_at,
                    invalid_at: node_op.invalid_at,
                    provenance: node_op.provenance,
                });
            }
            BatchMutation::AddEdge(edge_op) => {
                let from = ref_to_id
                    .get(&edge_op.from)
                    .cloned()
                    .unwrap_or(edge_op.from);
                let to = ref_to_id.get(&edge_op.to).cloned().unwrap_or(edge_op.to);
                edges.push(Edge {
                    id: format!("syn-edge:{idx}"),
                    kind: edge_op.kind,
                    from,
                    to,
                    properties: edge_op.properties,
                    valid_at: edge_op.valid_at,
                    invalid_at: edge_op.invalid_at,
                    provenance: edge_op.provenance,
                });
            }
            _ => {}
        }
    }
    compile_ontology(&nodes, &edges, None, None).map(|_| ())
}

#[cfg(test)]
mod tests {
    use crate::core::ontology::{MAX_INHERITANCE_DEPTH, PropertyDef, PropertyType};

    use super::*;

    #[test]
    fn validate_ontology_document_checks_limits_in_memory() {
        let mut doc = OntologyDocument {
            name: None,
            node_types: (0..=MAX_NODE_TYPES)
                .map(|i| NodeTypeSpec {
                    name: format!("nt_{i}"),
                    description: None,
                    extends: Vec::new(),
                    properties: Vec::new(),
                    kind: None,
                    base_importance: None,
                    actor: None,
                    dashed: None,
                    extract: None,
                    fallback: false,
                })
                .collect(),
            edge_types: Vec::new(),
        };
        let err = validate_ontology_document(&doc)
            .err()
            .unwrap_or_else(|| panic!("expected max node types error"));
        assert!(err.contains("max node types"), "{err}");

        doc.node_types = (0..=(MAX_INHERITANCE_DEPTH + 1))
            .map(|i| NodeTypeSpec {
                name: format!("c_{i}"),
                description: None,
                extends: if i == 0 {
                    Vec::new()
                } else {
                    vec![format!("c_{}", i - 1)]
                },
                properties: Vec::new(),
                kind: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                fallback: false,
            })
            .collect();
        let err = validate_ontology_document(&doc)
            .err()
            .unwrap_or_else(|| panic!("expected inheritance depth error"));
        assert!(err.contains("inheritance depth"), "{err}");

        doc.node_types = vec![NodeTypeSpec {
            name: "wide".to_owned(),
            description: None,
            extends: Vec::new(),
            properties: (0..=MAX_PROPERTIES)
                .map(|i| PropertyDef {
                    name: format!("p_{i}"),
                    value_type: PropertyType::String,
                    required: false,
                    description: None,
                })
                .collect(),
            kind: None,
            base_importance: None,
            actor: None,
            dashed: None,
            extract: None,
            fallback: false,
        }];
        let err = validate_ontology_document(&doc)
            .err()
            .unwrap_or_else(|| panic!("expected max properties error"));
        assert!(err.contains("max properties"), "{err}");
    }
}
