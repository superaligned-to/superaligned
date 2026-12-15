use serde_json::json;

use super::*;

fn meta_node(id: &str, kind: &str, props: Value) -> Node {
    let properties = props.as_object().cloned().unwrap_or_default();
    Node {
        id: id.to_owned(),
        kind: kind.to_owned(),
        properties,
        ..Node::default()
    }
}

fn meta_edge(id: &str, kind: &str, from: &str, to: &str) -> Edge {
    Edge {
        id: id.to_owned(),
        kind: kind.to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
        ..Edge::default()
    }
}

#[test]
fn compiles_extends_properties_and_domain_range() {
    let nodes = vec![
        meta_node(
            "n_person",
            META_NODE_TYPE,
            json!({"name": "person", "kind": "entity", "actor": true}),
        ),
        meta_node(
            "n_emp",
            META_NODE_TYPE,
            json!({"name": "employee", "kind": "entity", "actor": true}),
        ),
        meta_node(
            "n_comp",
            META_NODE_TYPE,
            json!({"name": "company", "kind": "entity"}),
        ),
        meta_node(
            "e_works",
            META_EDGE_TYPE,
            json!({"name": "works_at", "weight": 0.7, "role": "label"}),
        ),
        meta_node(
            "p_name",
            META_PROPERTY_DEF,
            json!({"name": "name", "value_type": "string", "required": true}),
        ),
        meta_node(
            "p_age",
            META_PROPERTY_DEF,
            json!({"name": "age", "value_type": "integer"}),
        ),
        meta_node(
            "p_since",
            META_PROPERTY_DEF,
            json!({"name": "since", "value_type": "timestamp"}),
        ),
    ];
    let edges = vec![
        meta_edge("e1", META_EXTENDS, "n_emp", "n_person"),
        meta_edge("e2", META_HAS_PROPERTY, "n_person", "p_name"),
        meta_edge("e3", META_HAS_PROPERTY, "n_emp", "p_age"),
        meta_edge("e4", META_DOMAIN, "e_works", "n_person"),
        meta_edge("e5", META_RANGE, "e_works", "n_comp"),
        meta_edge("e6", META_HAS_PROPERTY, "e_works", "p_since"),
    ];

    let compiled =
        compile_ontology(&nodes, &edges, Some("onto"), Some(3)).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(compiled.ontology_graph.as_deref(), Some("onto"));
    assert_eq!(compiled.ontology_revision, Some(3));
    assert!(compiled.schema.enforces_types());
    assert!(compiled.schema.is_node_subtype("employee", "person"));
    assert!(!compiled.schema.is_node_subtype("person", "employee"));
    assert!(compiled.vocab.is_actor("person"));
    assert!(compiled.vocab.is_actor("employee"));
    assert_eq!(compiled.vocab.fallback_entity(), None);

    let ok_emp = json!({"name": "Ada", "age": 36})
        .as_object()
        .cloned()
        .unwrap_or_default();
    assert!(compiled.schema.validate_node("employee", &ok_emp).is_ok());

    let missing_name = json!({"age": 36}).as_object().cloned().unwrap_or_default();
    assert!(
        compiled
            .schema
            .validate_node("employee", &missing_name)
            .is_err()
    );

    let bad_age = json!({"name": "Ada", "age": "thirty"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    assert!(compiled.schema.validate_node("employee", &bad_age).is_err());

    assert!(compiled.schema.validate_node("alien", &Map::new()).is_err());

    let ok_edge = json!({"since": "2024-01-01T00:00:00Z"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    assert!(
        compiled
            .schema
            .validate_edge("works_at", "employee", "company", &ok_edge)
            .is_ok()
    );

    assert!(
        compiled
            .schema
            .validate_edge("works_at", "company", "employee", &ok_edge)
            .is_err()
    );

    let bad_edge = json!({"since": "not-a-timestamp"})
        .as_object()
        .cloned()
        .unwrap_or_default();
    assert!(
        compiled
            .schema
            .validate_edge("works_at", "employee", "company", &bad_edge)
            .is_err()
    );
}

#[test]
fn compiles_fallback_entity_and_rejects_multiple_entity_fallbacks() {
    let nodes = vec![
        meta_node(
            "n_topic",
            META_NODE_TYPE,
            json!({"name": "topic", "kind": "entity", "fallback": true}),
        ),
        meta_node(
            "n_person",
            META_NODE_TYPE,
            json!({"name": "person", "kind": "entity", "actor": true}),
        ),
    ];
    let compiled = compile_ontology(&nodes, &[], None, None).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(compiled.vocab.fallback_entity(), Some("topic"));

    let dup_nodes = vec![
        meta_node(
            "n_topic",
            META_NODE_TYPE,
            json!({"name": "topic", "kind": "entity", "fallback": true}),
        ),
        meta_node(
            "n_thing",
            META_NODE_TYPE,
            json!({"name": "thing", "kind": "entity", "fallback": true}),
        ),
    ];
    let Err(err) = compile_ontology(&dup_nodes, &[], None, None) else {
        panic!("expected duplicate fallback entity error");
    };
    assert!(err.contains("multiple fallback entity"), "{err}");
}

#[test]
fn rejects_extends_cycles() {
    let nodes = vec![
        meta_node("a", META_NODE_TYPE, json!({"name": "a"})),
        meta_node("b", META_NODE_TYPE, json!({"name": "b"})),
        meta_node("c", META_NODE_TYPE, json!({"name": "c"})),
    ];
    let edges = vec![
        meta_edge("e1", META_EXTENDS, "a", "b"),
        meta_edge("e2", META_EXTENDS, "b", "c"),
        meta_edge("e3", META_EXTENDS, "c", "a"),
    ];
    let Err(err) = compile_ontology(&nodes, &edges, None, None) else {
        panic!("expected cycle error");
    };
    assert!(err.contains("cycle"), "{err}");
}

#[test]
fn enforces_type_property_and_depth_caps() {
    let limits = OntologyLimits {
        max_node_types: 2,
        max_edge_types: 2,
        max_properties: 2,
        max_inheritance_depth: 1,
    };

    let nodes = vec![
        meta_node("a", META_NODE_TYPE, json!({"name": "a"})),
        meta_node("b", META_NODE_TYPE, json!({"name": "b"})),
        meta_node("c", META_NODE_TYPE, json!({"name": "c"})),
    ];
    let edges = vec![
        meta_edge("e1", META_EXTENDS, "a", "b"),
        meta_edge("e2", META_EXTENDS, "b", "c"),
    ];
    let Err(err) = compile_ontology_with_limits(
        &nodes,
        &edges,
        None,
        None,
        OntologyLimits {
            max_node_types: 10,
            ..limits
        },
    ) else {
        panic!("expected depth cap error");
    };
    assert!(err.contains("inheritance depth"), "{err}");

    let Err(err) = compile_ontology_with_limits(&nodes, &[], None, None, limits) else {
        panic!("expected node type cap error");
    };
    assert!(err.contains("max node types"), "{err}");

    let pnodes = vec![
        meta_node(
            "p1",
            META_PROPERTY_DEF,
            json!({"name": "p1", "value_type": "string"}),
        ),
        meta_node(
            "p2",
            META_PROPERTY_DEF,
            json!({"name": "p2", "value_type": "string"}),
        ),
        meta_node(
            "p3",
            META_PROPERTY_DEF,
            json!({"name": "p3", "value_type": "string"}),
        ),
    ];
    let Err(err) = compile_ontology_with_limits(&pnodes, &[], None, None, limits) else {
        panic!("expected property cap error");
    };
    assert!(err.contains("max properties"), "{err}");
}

#[test]
fn schemaless_accepts_arbitrary_valid_types() {
    let s = OntologySchema::schemaless();
    assert!(!s.enforces_types());
    assert!(!OntologySchema::metamodel().enforces_types());
    assert!(s.validate_node("anything", &Map::new()).is_ok());
    assert!(
        s.validate_edge("any_link", "foo", "bar", &Map::new())
            .is_ok()
    );
    assert!(s.validate_node("Bad Name", &Map::new()).is_err());
    assert!(s.composite_spec().is_none());
}

#[test]
fn compiles_custom_composite_roles_and_rejects_unknown_node_roles() {
    let nodes = vec![
        meta_node(
            "n_rb",
            META_NODE_TYPE,
            json!({"name": "runbook", "role": "composite", "extract": true}),
        ),
        meta_node(
            "n_st",
            META_NODE_TYPE,
            json!({"name": "stage", "role": "composite_item", "extract": true}),
        ),
        meta_node(
            "e_first",
            META_EDGE_TYPE,
            json!({"name": "first_stage", "role": "entry"}),
        ),
        meta_node(
            "e_then",
            META_EDGE_TYPE,
            json!({"name": "then", "role": "sequence"}),
        ),
        meta_node(
            "e_req",
            META_EDGE_TYPE,
            json!({"name": "requires", "role": "dependency"}),
        ),
        meta_node(
            "e_blk",
            META_EDGE_TYPE,
            json!({"name": "blocked_by", "role": "guard"}),
        ),
        meta_node(
            "e_fb",
            META_EDGE_TYPE,
            json!({"name": "fallback_to", "role": "recovery"}),
        ),
    ];
    let compiled = compile_ontology(&nodes, &[], None, None).unwrap_or_else(|e| panic!("{e}"));
    let spec = compiled
        .schema
        .composite_spec()
        .unwrap_or_else(|| panic!("expected composite spec"));
    assert_eq!(spec.root_types, vec!["runbook".to_owned()]);
    assert_eq!(spec.item_types, vec!["stage".to_owned()]);
    assert_eq!(spec.entry_edges, vec!["first_stage".to_owned()]);
    assert_eq!(spec.sequence_edges, vec!["then".to_owned()]);
    assert_eq!(spec.dependency_edges, vec!["requires".to_owned()]);
    assert_eq!(spec.guard_edges, vec!["blocked_by".to_owned()]);
    assert_eq!(spec.recovery_edges, vec!["fallback_to".to_owned()]);

    let bad_nodes = vec![meta_node(
        "n_bad",
        META_NODE_TYPE,
        json!({"name": "weird", "role": "bogus"}),
    )];
    assert!(compile_ontology(&bad_nodes, &[], None, None).is_err());
}
