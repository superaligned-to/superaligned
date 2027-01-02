use std::collections::HashMap;
use std::sync::LazyLock;

use crate::core::access::GraphName;
use crate::core::graph::types::{Edge, Node};
use crate::core::ontology::{
    CompiledOntology, CreateGraphOntology, MAX_CHANNELS, MAX_EDGE_TYPES, MAX_LIFECYCLE_RULES,
    MAX_NODE_TYPES, MAX_PROPERTIES, MAX_RULES, MAX_SIGNALS, META_CHANNEL, META_DOMAIN,
    META_EDGE_TYPE, META_EXTENDS, META_HAS_PROPERTY, META_LIFECYCLE_RULE, META_NODE_TYPE,
    META_PROPERTY_DEF, META_RANGE, META_RULE, META_SIGNAL, OntologyDocument, compile_ontology,
};
use serde_json::{Map, Value};

use crate::service::service::{
    BatchAddEdgeOp, BatchAddNodeOp, BatchCloseEdgeOp, BatchCloseNodeOp, BatchOp,
};

pub const DEFAULT_ONTOLOGY_GRAPH: &str = "ontology_default";

pub fn parse_ontology_spec(raw: &str) -> Result<CreateGraphOntology, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("schema must not be empty".to_owned());
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "default" => return Ok(CreateGraphOntology::Default),
        "none" => return Ok(CreateGraphOntology::None),
        "metamodel" => return Ok(CreateGraphOntology::Metamodel),
        _ => {}
    }
    if let Some((graph, rev_raw)) = trimmed.split_once('@') {
        if GraphName::parse(graph).is_none() {
            return Err(format!("invalid schema profile name: {graph:?}"));
        }
        let rev = rev_raw.parse::<i64>().map_err(|_| {
            format!("invalid schema revision {rev_raw:?}; expected a non-negative integer")
        })?;
        if rev < 0 {
            return Err(format!("schema revision must be non-negative, got {rev}"));
        }
        let graph = if graph == "default" {
            DEFAULT_ONTOLOGY_GRAPH
        } else {
            graph
        };
        return Ok(CreateGraphOntology::Ref {
            graph: graph.to_owned(),
            revision: Some(rev),
        });
    }
    if GraphName::parse(trimmed).is_none() {
        return Err(format!(
            "invalid schema {trimmed:?}; expected \"default\", \"none\", \"metamodel\", \"<profile>\", \"<profile>@<rev>\", or {{\"graph\", \"revision\"?}}"
        ));
    }
    Ok(CreateGraphOntology::Ref {
        graph: trimmed.to_owned(),
        revision: None,
    })
}

#[must_use]
pub fn default_document() -> OntologyDocument {
    serde_yaml_ng::from_str(include_str!("default-ontology.yaml")).unwrap_or_else(|e| panic!("{e}"))
}

#[must_use]
pub fn default_ontology() -> &'static CompiledOntology {
    static DEFAULT: LazyLock<CompiledOntology> =
        LazyLock::new(|| compile_document(&default_document()).unwrap_or_else(|e| panic!("{e}")));
    &DEFAULT
}

pub fn document_to_batch_ops(
    doc: &OntologyDocument,
    existing_nodes: &[Node],
    existing_edges: &[Edge],
) -> Vec<BatchOp> {
    let mut ops = Vec::new();

    for edge in existing_edges {
        ops.push(BatchOp::CloseEdge(BatchCloseEdgeOp {
            id: edge.id.clone(),
        }));
    }
    for node in existing_nodes {
        ops.push(BatchOp::CloseNode(BatchCloseNodeOp {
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
        if let Some(role) = &nt.role {
            props.insert("role".to_owned(), Value::String(role.clone()));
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
        if let Some(guidance) = &nt.extract_guidance {
            props.insert(
                "extract_guidance".to_owned(),
                Value::String(guidance.clone()),
            );
        }
        if !nt.upsert_by.is_empty() {
            props.insert(
                "upsert_by".to_owned(),
                Value::Array(
                    nt.upsert_by
                        .iter()
                        .map(|s| Value::String(s.clone()))
                        .collect(),
                ),
            );
        }
        if nt.fallback {
            props.insert("fallback".to_owned(), Value::Bool(true));
        }
        ops.push(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("nt:{}", nt.name)),
            kind: META_NODE_TYPE.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            ..BatchAddNodeOp::default()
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
        ops.push(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("et:{}", et.name)),
            kind: META_EDGE_TYPE.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            ..BatchAddNodeOp::default()
        }));
    }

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
            ops.push(BatchOp::AddNode(BatchAddNodeOp {
                ref_id: Some(prop_ref.clone()),
                kind: META_PROPERTY_DEF.to_owned(),
                properties: props,
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddNodeOp::default()
            }));
            ops.push(BatchOp::AddEdge(BatchAddEdgeOp {
                kind: META_HAS_PROPERTY.to_owned(),
                from: owner_ref.clone(),
                to: prop_ref,
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddEdgeOp::default()
            }));
        }
    }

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
            ops.push(BatchOp::AddNode(BatchAddNodeOp {
                ref_id: Some(prop_ref.clone()),
                kind: META_PROPERTY_DEF.to_owned(),
                properties: props,
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddNodeOp::default()
            }));
            ops.push(BatchOp::AddEdge(BatchAddEdgeOp {
                kind: META_HAS_PROPERTY.to_owned(),
                from: owner_ref.clone(),
                to: prop_ref,
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddEdgeOp::default()
            }));
        }
    }

    for nt in &doc.node_types {
        for sup in &nt.extends {
            ops.push(BatchOp::AddEdge(BatchAddEdgeOp {
                kind: META_EXTENDS.to_owned(),
                from: format!("nt:{}", nt.name),
                to: format!("nt:{sup}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddEdgeOp::default()
            }));
        }
    }
    for et in &doc.edge_types {
        for sup in &et.extends {
            ops.push(BatchOp::AddEdge(BatchAddEdgeOp {
                kind: META_EXTENDS.to_owned(),
                from: format!("et:{}", et.name),
                to: format!("et:{sup}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddEdgeOp::default()
            }));
        }
        for dom in &et.domain {
            ops.push(BatchOp::AddEdge(BatchAddEdgeOp {
                kind: META_DOMAIN.to_owned(),
                from: format!("et:{}", et.name),
                to: format!("nt:{dom}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddEdgeOp::default()
            }));
        }
        for rng in &et.range {
            ops.push(BatchOp::AddEdge(BatchAddEdgeOp {
                kind: META_RANGE.to_owned(),
                from: format!("et:{}", et.name),
                to: format!("nt:{rng}"),
                properties: Map::new(),
                valid_at: None,
                invalid_at: None,
                provenance: Map::new(),
                ..BatchAddEdgeOp::default()
            }));
        }
    }

    for (idx, ch) in doc.channels.iter().enumerate() {
        let mut props = Map::new();
        props.insert("name".to_owned(), Value::String(ch.name.clone()));
        props.insert("ord".to_owned(), Value::from(idx as i64));
        if let Ok(spec) = serde_json::to_value(ch) {
            props.insert("spec".to_owned(), spec);
        }
        ops.push(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("ch:{idx}:{}", ch.name)),
            kind: META_CHANNEL.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            ..BatchAddNodeOp::default()
        }));
    }

    for (idx, rule) in doc.rules.iter().enumerate() {
        let mut props = Map::new();
        props.insert("name".to_owned(), Value::String(rule.name.clone()));
        props.insert("ord".to_owned(), Value::from(idx as i64));
        if let Ok(spec) = serde_json::to_value(rule) {
            props.insert("spec".to_owned(), spec);
        }
        ops.push(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("rule:{idx}:{}", rule.name)),
            kind: META_RULE.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            ..BatchAddNodeOp::default()
        }));
    }

    for (idx, lr) in doc.lifecycle_rules.iter().enumerate() {
        let name = lr
            .name
            .clone()
            .unwrap_or_else(|| format!("lifecycle_rule_{idx}"));
        let mut props = Map::new();
        props.insert("name".to_owned(), Value::String(name.clone()));
        props.insert("ord".to_owned(), Value::from(idx as i64));
        if let Ok(spec) = serde_json::to_value(lr) {
            props.insert("spec".to_owned(), spec);
        }
        ops.push(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("lr:{idx}:{name}")),
            kind: META_LIFECYCLE_RULE.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            ..BatchAddNodeOp::default()
        }));
    }

    for (idx, sig) in doc.signals.iter().enumerate() {
        let mut props = Map::new();
        props.insert("name".to_owned(), Value::String(sig.kind.clone()));
        props.insert("ord".to_owned(), Value::from(idx as i64));
        if let Ok(spec) = serde_json::to_value(sig) {
            props.insert("spec".to_owned(), spec);
        }
        ops.push(BatchOp::AddNode(BatchAddNodeOp {
            ref_id: Some(format!("sig:{idx}:{}", sig.kind)),
            kind: META_SIGNAL.to_owned(),
            properties: props,
            valid_at: None,
            invalid_at: None,
            provenance: Map::new(),
            ..BatchAddNodeOp::default()
        }));
    }

    ops
}

pub fn compile_document(doc: &OntologyDocument) -> Result<CompiledOntology, String> {
    if doc.node_types.len() > MAX_NODE_TYPES {
        return Err(format!("schema exceeds max node types ({MAX_NODE_TYPES})"));
    }
    if doc.edge_types.len() > MAX_EDGE_TYPES {
        return Err(format!("schema exceeds max edge types ({MAX_EDGE_TYPES})"));
    }
    if doc.channels.len() > MAX_CHANNELS {
        return Err(format!("schema exceeds max channels ({MAX_CHANNELS})"));
    }
    if doc.rules.len() > MAX_RULES {
        return Err(format!("schema exceeds max rules ({MAX_RULES})"));
    }
    if doc.lifecycle_rules.len() > MAX_LIFECYCLE_RULES {
        return Err(format!(
            "schema exceeds max lifecycle_rules ({MAX_LIFECYCLE_RULES})"
        ));
    }
    if doc.signals.len() > MAX_SIGNALS {
        return Err(format!("schema exceeds max signals ({MAX_SIGNALS})"));
    }
    let prop_count: usize = doc
        .node_types
        .iter()
        .map(|nt| nt.properties.len())
        .chain(doc.edge_types.iter().map(|et| et.properties.len()))
        .sum();
    if prop_count > MAX_PROPERTIES {
        return Err(format!("schema exceeds max properties ({MAX_PROPERTIES})"));
    }

    let ops = document_to_batch_ops(doc, &[], &[]);
    let mut nodes: Vec<Node> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut ref_to_id: HashMap<String, String> = HashMap::new();
    for (idx, op) in ops.into_iter().enumerate() {
        match op {
            BatchOp::AddNode(node_op) => {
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
            BatchOp::AddEdge(edge_op) => {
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
    compile_ontology(&nodes, &edges, None, None)
}

#[cfg(test)]
mod tests {
    use crate::core::ontology::{MAX_INHERITANCE_DEPTH, NodeTypeSpec, PropertyDef, PropertyType};

    use super::*;

    #[test]
    fn the_default_ontology_compiles_its_vocabulary() {
        let compiled = default_ontology();
        let v = &compiled.vocab;
        assert_eq!(v.names().len(), 11);
        assert_eq!(v.fallback(), "fact");
        assert_eq!(v.fallback_entity(), Some("topic"));
        assert_eq!(v.base_importance("correction"), 0.75);
        assert_eq!(v.base_importance("gotcha"), 0.7);
        assert_eq!(v.base_importance("principle"), 0.65);
        assert_eq!(v.base_importance("decision"), 0.55);
        assert_eq!(v.base_importance("commitment"), 0.5);
        assert_eq!(v.base_importance("preference"), 0.5);
        assert_eq!(v.base_importance("procedure"), 0.45);
        assert_eq!(v.base_importance("relationship"), 0.4);
        assert_eq!(v.base_importance("skill"), 0.38);
        assert_eq!(v.base_importance("fact"), 0.35);
        assert_eq!(v.base_importance("moment"), 0.3);
        for cat in crate::core::vocab::defaults().categories() {
            assert_eq!(
                v.base_importance(&cat.name),
                cat.base_importance,
                "{}",
                cat.name
            );
        }
        assert_eq!(v.entities().len(), 7);
        assert!(v.is_actor("person"));
        assert!(v.is_link("supports"));
        assert!(!v.is_link("about"));
        assert_eq!(v.weight("corrects"), 0.9);
        assert!(!v.timeless("relation"));

        let types = compiled.schema.node_types();
        assert_eq!(types["gotcha"].extract, Some(true));
        assert_eq!(types["correction"].extract, Some(true));
        for dormant_type in ["moment", "relationship", "skill"] {
            assert_eq!(
                types[dormant_type].extract,
                Some(false),
                "{dormant_type} should not be extracted"
            );
        }
        for (name, def) in types {
            if def.extract == Some(true) {
                assert!(
                    def.extract_guidance
                        .as_deref()
                        .is_some_and(|g| !g.trim().is_empty()),
                    "{name} is extractable and must declare extract_guidance"
                );
            }
        }
        assert!(
            compiled
                .schema
                .channels()
                .iter()
                .any(|c| c.name == "playbooks")
        );
        assert!(
            compiled
                .schema
                .rules()
                .iter()
                .any(|r| r.name == "composite_staleness")
        );
        assert!(
            compiled
                .schema
                .lifecycle_rules()
                .iter()
                .any(|r| r.name.as_deref() == Some("composite_dormancy"))
        );
        assert_eq!(compiled.schema.signals().len(), 5);
    }

    #[test]
    fn compile_document_checks_limits_in_memory() {
        let mut doc = OntologyDocument {
            name: None,
            node_types: (0..=MAX_NODE_TYPES)
                .map(|i| NodeTypeSpec {
                    name: format!("nt_{i}"),
                    description: None,
                    extends: Vec::new(),
                    properties: Vec::new(),
                    kind: None,
                    role: None,
                    base_importance: None,
                    actor: None,
                    dashed: None,
                    extract: None,
                    extract_guidance: None,
                    upsert_by: Vec::new(),
                    fallback: false,
                })
                .collect(),
            edge_types: Vec::new(),
            ..OntologyDocument::default()
        };
        let err = compile_document(&doc)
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
                role: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: None,
                extract_guidance: None,
                upsert_by: Vec::new(),
                fallback: false,
            })
            .collect();
        let err = compile_document(&doc)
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
            role: None,
            base_importance: None,
            actor: None,
            dashed: None,
            extract: None,
            extract_guidance: None,
            upsert_by: Vec::new(),
            fallback: false,
        }];
        let err = compile_document(&doc)
            .err()
            .unwrap_or_else(|| panic!("expected max properties error"));
        assert!(err.contains("max properties"), "{err}");
    }

    #[test]
    fn parse_ontology_spec_handles_modes_shorthand_and_errors() {
        assert_eq!(
            parse_ontology_spec("default"),
            Ok(CreateGraphOntology::Default)
        );
        assert_eq!(parse_ontology_spec("NONE"), Ok(CreateGraphOntology::None));
        assert_eq!(
            parse_ontology_spec("metamodel"),
            Ok(CreateGraphOntology::Metamodel)
        );
        assert_eq!(
            parse_ontology_spec("coding"),
            Ok(CreateGraphOntology::Ref {
                graph: "coding".to_owned(),
                revision: None,
            })
        );
        assert_eq!(
            parse_ontology_spec("coding@0"),
            Ok(CreateGraphOntology::Ref {
                graph: "coding".to_owned(),
                revision: Some(0),
            })
        );
        assert_eq!(
            parse_ontology_spec("onto_team@12"),
            Ok(CreateGraphOntology::Ref {
                graph: "onto_team".to_owned(),
                revision: Some(12),
            })
        );
        for bad in [
            "",
            "   ",
            "Bad-Name",
            "coding@-1",
            "coding@abc",
            "coding@",
            "@1",
            "coding@1@2",
        ] {
            assert!(parse_ontology_spec(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn starter_ontology_profiles_compile_cleanly() {
        let profiles = [
            (
                "coding",
                include_str!("../../../../docs/schemas/coding.yaml"),
                &[
                    "repository",
                    "service",
                    "module",
                    "tool",
                    "adr",
                    "issue",
                    "incident",
                    "principle",
                    "commitment",
                ][..],
                &["depends_on", "owned_by", "affects", "blocks"][..],
            ),
            (
                "personal",
                include_str!("../../../../docs/schemas/personal.yaml"),
                &["person", "project", "place", "habit", "objective", "goal"][..],
                &["knows", "works_on", "tracks"][..],
            ),
            (
                "team",
                include_str!("../../../../docs/schemas/team.yaml"),
                &[
                    "account",
                    "contact",
                    "project",
                    "milestone",
                    "risk_item",
                    "decision_record",
                ][..],
                &["belongs_to", "owned_by", "has_milestone", "threatens"][..],
            ),
            (
                "founder",
                include_str!("../../../../docs/schemas/founder.yaml"),
                &[
                    "product",
                    "repository",
                    "tool",
                    "issue",
                    "milestone",
                    "principle",
                    "commitment",
                    "hypothesis",
                ][..],
                &["part_of", "depends_on", "owned_by", "blocks", "targets"][..],
            ),
        ];

        let default_vocab = &default_ontology().vocab;
        for (expected_name, raw, req_nodes, req_edges) in profiles {
            let doc: OntologyDocument = serde_yaml_ng::from_str(raw)
                .unwrap_or_else(|e| panic!("{expected_name}.yaml parse failed: {e}"));
            assert_eq!(doc.name.as_deref(), Some(expected_name));
            let rendered = serde_yaml_ng::to_string(&doc)
                .unwrap_or_else(|e| panic!("{expected_name}.yaml serialize failed: {e}"));
            let round_tripped: OntologyDocument = serde_yaml_ng::from_str(&rendered)
                .unwrap_or_else(|e| panic!("{expected_name}.yaml round-trip failed: {e}"));
            assert_eq!(round_tripped, doc, "{expected_name}");
            let compiled = compile_document(&doc)
                .unwrap_or_else(|e| panic!("{expected_name}.yaml compile failed: {e}"));
            assert_eq!(compiled.vocab.fallback(), "fact", "{expected_name}");
            for cat in compiled.vocab.categories() {
                if default_vocab.knows(&cat.name) {
                    assert_eq!(
                        cat.base_importance,
                        default_vocab.base_importance(&cat.name),
                        "{expected_name}.{} must match default schema",
                        cat.name
                    );
                }
                assert!(
                    cat.base_importance <= default_vocab.base_importance("correction"),
                    "{expected_name}.{} exceeds correction weight",
                    cat.name
                );
            }
            assert!(
                compiled.vocab.base_importance("correction")
                    >= compiled.vocab.base_importance("decision"),
                "{expected_name} correction must be >= decision"
            );
            for nt in req_nodes {
                assert!(
                    compiled.schema.node_types().contains_key(*nt),
                    "{expected_name} missing node type {nt}"
                );
            }
            for et in req_edges {
                assert!(
                    compiled.schema.edge_types().contains_key(*et),
                    "{expected_name} missing edge type {et}"
                );
            }
        }
    }

    #[test]
    fn omitted_category_base_importance_uses_default_constant() {
        let doc = OntologyDocument {
            name: Some("minimal".to_owned()),
            node_types: vec![NodeTypeSpec {
                name: "fact".to_owned(),
                description: None,
                extends: Vec::new(),
                properties: Vec::new(),
                kind: Some("category".to_owned()),
                role: None,
                base_importance: None,
                actor: None,
                dashed: None,
                extract: Some(true),
                extract_guidance: None,
                upsert_by: Vec::new(),
                fallback: true,
            }],
            edge_types: Vec::new(),
            ..OntologyDocument::default()
        };
        let compiled = compile_document(&doc).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            compiled.vocab.base_importance("fact"),
            crate::core::vocab::DEFAULT_BASE_IMPORTANCE
        );
    }

    #[test]
    fn default_ontology_declares_playbook_and_step_composite_schema() {
        let compiled = default_ontology();
        let spec = compiled
            .schema
            .composite_spec()
            .unwrap_or_else(|| panic!("default schema must declare composites"));
        assert_eq!(spec.root_types, vec!["playbook".to_owned()]);
        assert_eq!(spec.item_types, vec!["step".to_owned()]);
        assert_eq!(spec.entry_edges, vec!["starts_at".to_owned()]);
        assert_eq!(spec.sequence_edges, vec!["next".to_owned()]);
        assert_eq!(spec.guard_edges, vec!["guarded_by".to_owned()]);
        assert_eq!(spec.dependency_edges, vec!["depends_on".to_owned()]);
        assert_eq!(spec.recovery_edges, vec!["on_failure".to_owned()]);
        assert_eq!(spec.extractable_root_types, vec!["playbook".to_owned()]);

        let valid_pb = serde_json::json!({
            "name": "Deploy API",
            "intent": "Ship backend safely",
            "workspace": "backend",
            "lifecycle": "active",
            "success_count": 2,
            "failure_count": 0
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        assert!(compiled.schema.validate_node("playbook", &valid_pb).is_ok());

        let missing_name = serde_json::json!({"intent": "missing name"})
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert!(
            compiled
                .schema
                .validate_node("playbook", &missing_name)
                .is_err()
        );

        let valid_step = serde_json::json!({
            "title": "Run migrations",
            "action": "sqlx migrate run",
            "verify": "sqlx migrate info",
            "order": 1
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        assert!(compiled.schema.validate_node("step", &valid_step).is_ok());

        let bad_order = serde_json::json!({
            "title": "Run migrations",
            "action": "sqlx migrate run",
            "order": "first"
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        assert!(compiled.schema.validate_node("step", &bad_order).is_err());

        assert!(
            compiled
                .schema
                .validate_edge("starts_at", "playbook", "step", &Map::new())
                .is_ok()
        );
        assert!(
            compiled
                .schema
                .validate_edge("starts_at", "step", "playbook", &Map::new())
                .is_err()
        );
        assert!(
            compiled
                .schema
                .validate_edge("next", "step", "step", &Map::new())
                .is_ok()
        );
        assert!(
            compiled
                .schema
                .validate_edge("guarded_by", "step", "principle", &Map::new())
                .is_ok()
        );
        assert!(
            compiled
                .schema
                .validate_edge("on_failure", "step", "fact", &Map::new())
                .is_ok()
        );
        assert!(
            compiled
                .schema
                .validate_edge("depends_on", "playbook", "tool", &Map::new())
                .is_ok()
        );
    }
}
