#![recursion_limit = "256"]

use std::sync::Arc;

use serde_json::{Map, Value, json};
use superaligned_engine::core::access::{
    Access, Actor, CatalogScopes, Grants, GraphName, Scopes, Write,
};
use superaligned_engine::core::compat::Env;
use superaligned_engine::core::ontology::{
    CreateGraphOntology, GraphOntology, MAX_EDGE_TYPES, MAX_INHERITANCE_DEPTH, MAX_NODE_TYPES,
    MAX_PROPERTIES, META_EXTENDS, META_NODE_TYPE, OntologyDocument, OntologyRef,
};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::service::ontology::DEFAULT_ONTOLOGY_GRAPH;
use superaligned_engine::service::service::{
    ApplyRequest, BatchAddEdgeOp, BatchAddNodeOp, BatchCloseNodeOp, BatchOp, BatchOpResult,
    BatchWriteOp, GraphServices, ServiceDeps,
};
use superaligned_engine::store::postgres::Graphs;
use superaligned_tests::temp_dir;

fn access_for(graph: &str) -> (Access, GraphName) {
    let gn = GraphName::parse(graph).unwrap_or_else(|| panic!("invalid graph name {graph}"));
    let access = Access {
        actor: Actor {
            principal: "tester".to_owned(),
            token: "tok-1".to_owned(),
            on_behalf_of: None,
        },
        grants: Grants::new(Scopes::default(), vec![(gn.clone(), Scopes::ALL)]),
        catalog: CatalogScopes::default(),
        delegate: false,
    };
    (access, gn)
}

fn doc(v: Value) -> OntologyDocument {
    serde_json::from_value(v).unwrap_or_else(|e| panic!("{e}"))
}

fn props(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

#[tokio::test]
async fn ontology_graph_lifecycle_validation_extends_cycles_and_provenance() {
    let dir = temp_dir("superaligned-ontology-e2e-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let raw = json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let deps = ServiceDeps::new(cfg.clone(), Arc::new(dir.storage()));
    let services = GraphServices::new(Arc::clone(&graphs), deps);

    let onto_row = services
        .create_ontology_graph("onto_team")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(onto_row.ontology_ref, GraphOntology::Metamodel);

    let v1_doc = doc(json!({
        "name": "team",
        "node_types": [
            {
                "name": "person",
                "description": "A human member",
                "kind": "entity",
                "actor": true,
                "properties": [
                    {"name": "name", "value_type": "string", "required": true}
                ]
            },
            {
                "name": "employee",
                "description": "An employed person",
                "kind": "entity",
                "actor": true,
                "extends": ["person"],
                "properties": [
                    {"name": "level", "value_type": "integer", "required": false}
                ]
            },
            {
                "name": "company",
                "description": "An organization",
                "kind": "entity",
                "properties": [
                    {"name": "name", "value_type": "string", "required": true}
                ]
            },
            {
                "name": "fact",
                "description": "A durable assertion",
                "kind": "category",
                "base_importance": 0.4,
                "fallback": true
            }
        ],
        "edge_types": [
            {
                "name": "works_at",
                "description": "Employment relation",
                "domain": ["person"],
                "range": ["company"],
                "weight": 0.8,
                "role": "label",
                "properties": [
                    {"name": "since", "value_type": "timestamp", "required": false}
                ]
            }
        ]
    }));

    let (onto_access, onto_gn) = access_for("onto_team");
    let write_p = onto_access
        .permit::<Write>(&onto_gn)
        .unwrap_or_else(|e| panic!("{e}"));
    let v1 = services
        .import_ontology("onto_team", &v1_doc, write_p)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(v1.node_types, 4);
    assert_eq!(v1.edge_types, 1);
    assert!(v1.revision > 0);

    let onto_svc = services
        .get("onto_team")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let stored_nodes = onto_svc
        .storage()
        .nodes_at(Some(v1.revision))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(stored_nodes.iter().any(|n| n.kind == META_NODE_TYPE));
    assert!(
        stored_nodes.iter().all(
            |n| n.provenance.get("ontology_graph").and_then(Value::as_str) == Some("__metamodel__")
        ),
        "metamodel provenance must be stamped"
    );

    let person_node_id = stored_nodes
        .iter()
        .find(|n| {
            n.kind == META_NODE_TYPE
                && n.properties.get("name").and_then(Value::as_str) == Some("person")
        })
        .map(|n| n.id.clone())
        .unwrap_or_else(|| panic!("person node_type missing"));
    let employee_node_id = stored_nodes
        .iter()
        .find(|n| {
            n.kind == META_NODE_TYPE
                && n.properties.get("name").and_then(Value::as_str) == Some("employee")
        })
        .map(|n| n.id.clone())
        .unwrap_or_else(|| panic!("employee node_type missing"));

    let cycle_err = onto_svc
        .apply_batch(
            Some(
                onto_access
                    .permit::<Write>(&onto_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddEdge(BatchAddEdgeOp {
                    kind: META_EXTENDS.to_owned(),
                    from: person_node_id.clone(),
                    to: employee_node_id.clone(),
                    ..BatchAddEdgeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        cycle_err.to_string().contains("cycle"),
        "expected cycle rejection, got: {cycle_err}"
    );
    assert_eq!(
        onto_svc
            .storage()
            .revision()
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        v1.revision
    );

    let g1 = services
        .create_graph(
            "inst_a",
            CreateGraphOntology::Ref {
                graph: "onto_team".to_owned(),
                revision: Some(v1.revision),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let g2 = services
        .create_graph(
            "inst_b",
            CreateGraphOntology::Ref {
                graph: "onto_team".to_owned(),
                revision: None,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        g1.ontology_ref,
        GraphOntology::Pinned(OntologyRef {
            graph: "onto_team".to_owned(),
            revision: v1.revision,
        })
    );
    assert_eq!(g2.ontology_ref, g1.ontology_ref);

    let c1 = services
        .compiled_ontology("onto_team", v1.revision)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let c2 = services
        .compiled_ontology("onto_team", v1.revision)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(Arc::ptr_eq(&c1, &c2), "compiled ontology must be cached");

    let svc_a = services
        .get("inst_a")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (acc_a, gn_a) = access_for("inst_a");

    let ok_out = svc_a
        .apply_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("ada".to_owned()),
                        kind: "employee".to_owned(),
                        properties: props(json!({"name": "Ada", "level": 5})),
                        ..BatchAddNodeOp::default()
                    }),
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("acme".to_owned()),
                        kind: "company".to_owned(),
                        properties: props(json!({"name": "Acme"})),
                        ..BatchAddNodeOp::default()
                    }),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "works_at".to_owned(),
                        from: "ada".to_owned(),
                        to: "acme".to_owned(),
                        properties: props(json!({"since": "2024-01-01T00:00:00Z"})),
                        ..BatchAddEdgeOp::default()
                    }),
                    BatchOp::Write(BatchWriteOp::new("Ada leads platform engineering.", "fact")),
                ],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(ok_out.results.len(), 4);

    let (ada_id, acme_id) = match (&ok_out.results[0], &ok_out.results[1]) {
        (BatchOpResult::NodeAdded { id: a, .. }, BatchOpResult::NodeAdded { id: b, .. }) => {
            (a.clone(), b.clone())
        }
        other => panic!("unexpected results: {other:?}"),
    };

    let inst_nodes = svc_a
        .storage()
        .nodes_at(None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for node in &inst_nodes {
        assert_eq!(
            node.provenance
                .get("ontology_graph")
                .and_then(Value::as_str),
            Some("onto_team"),
            "node {} missing ontology_graph provenance",
            node.id
        );
        assert_eq!(
            node.provenance
                .get("ontology_revision")
                .and_then(Value::as_i64),
            Some(v1.revision),
            "node {} missing ontology_revision provenance",
            node.id
        );
    }
    let inst_edges = svc_a
        .storage()
        .edges_at(None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(inst_edges.len(), 1);
    assert_eq!(
        inst_edges[0]
            .provenance
            .get("ontology_revision")
            .and_then(Value::as_i64),
        Some(v1.revision)
    );

    let bad_type = svc_a
        .apply_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "spaceship".to_owned(),
                    properties: props(json!({"name": "Enterprise"})),
                    ..BatchAddNodeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        bad_type.to_string().contains("unknown node type"),
        "{bad_type}"
    );

    let bad_prop = svc_a
        .apply_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "employee".to_owned(),
                    properties: props(json!({"name": "Bob", "level": "senior"})),
                    ..BatchAddNodeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        bad_prop.to_string().contains("expects type integer"),
        "{bad_prop}"
    );

    let bad_domain = svc_a
        .apply_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddEdge(BatchAddEdgeOp {
                    kind: "works_at".to_owned(),
                    from: acme_id,
                    to: ada_id,
                    ..BatchAddEdgeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        bad_domain.to_string().contains("not in domain"),
        "{bad_domain}"
    );

    let parsed_doc = services
        .export_ontology_document("onto_team", Some(v1.revision))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed_doc.node_types.len(), 4);
    assert_eq!(parsed_doc.edge_types.len(), 1);

    drop(services);
    for name in ["inst_a", "inst_b", "onto_team"] {
        graphs
            .drop_graph(name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

#[tokio::test]
async fn tri_state_graph_creation_and_boot_import() {
    let dir = temp_dir("superaligned-ontology-tristate-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let raw = json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    let services = GraphServices::new(Arc::clone(&graphs), deps);

    let b1 = services
        .ensure_default_ontology()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let b2 = services
        .ensure_default_ontology()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(b1, b2);
    assert!(matches!(
        &b1,
        GraphOntology::Pinned(r) if r.graph == DEFAULT_ONTOLOGY_GRAPH && r.revision > 0
    ));

    let g_default = services
        .create_graph("uses_default", CreateGraphOntology::Default)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(g_default.ontology_ref, b1);

    let g_free = services
        .create_graph("freeform", CreateGraphOntology::None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(g_free.ontology_ref, GraphOntology::None);

    let free_svc = services
        .get("freeform")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (free_acc, free_gn) = access_for("freeform");
    free_svc
        .apply_batch(
            Some(
                free_acc
                    .permit::<Write>(&free_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "any_custom_type".to_owned(),
                    properties: props(json!({"anything": 123})),
                    ..BatchAddNodeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    drop(services);
    for name in ["uses_default", "freeform", DEFAULT_ONTOLOGY_GRAPH] {
        graphs
            .drop_graph(name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

#[tokio::test]
async fn erasing_node_in_ontology_graph_invalidates_ontology_cache() {
    use superaligned_engine::core::access::Erase;

    let dir = temp_dir("superaligned-ontology-erase-cache-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let raw = json!({});
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    let services = GraphServices::new(Arc::clone(&graphs), deps);

    services
        .create_ontology_graph("onto_cache")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (acc, gn) = access_for("onto_cache");
    let outcome = services
        .import_ontology(
            "onto_cache",
            &doc(json!({
                "node_types": [
                    {"name": "person", "properties": []},
                    {"name": "secret_type", "properties": []}
                ],
                "edge_types": []
            })),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let warmed = services
        .export_ontology_document("onto_cache", Some(outcome.revision))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        warmed.node_types.iter().any(|t| t.name == "secret_type"),
        "{warmed:?}"
    );

    let onto_svc = services
        .get("onto_cache")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let nodes = onto_svc
        .storage()
        .nodes_at(None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let secret_id = nodes
        .iter()
        .find(|n| {
            n.kind == META_NODE_TYPE
                && n.properties.get("name").and_then(Value::as_str) == Some("secret_type")
        })
        .map(|n| n.id.clone())
        .unwrap_or_else(|| panic!("secret_type node missing"));

    let erased = onto_svc
        .erase_node(
            acc.permit::<Erase>(&gn).unwrap_or_else(|e| panic!("{e}")),
            &secret_id,
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(erased);

    let after = services
        .export_ontology_document("onto_cache", Some(outcome.revision))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        after.node_types.iter().all(|t| t.name != "secret_type"),
        "stale ontology cache returned erased node type: {after:?}"
    );
}

#[tokio::test]
async fn import_ontology_rejects_limit_violations_before_mutating() {
    let dir = temp_dir("superaligned-ontology-limits-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    let services = GraphServices::new(Arc::clone(&graphs), deps);
    services
        .create_ontology_graph("onto_limits")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (acc, gn) = access_for("onto_limits");
    let initial = services
        .import_ontology(
            "onto_limits",
            &doc(json!({
                "node_types": [{ "name": "existing_type", "properties": [] }],
                "edge_types": []
            })),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let svc = services
        .get("onto_limits")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let rev1 = initial.revision;

    let too_many_nodes: Vec<Value> = (0..=MAX_NODE_TYPES)
        .map(|i| {
            json!({
                "name": format!("nt_{i}"),
                "description": "ok",
                "properties": []
            })
        })
        .collect();
    let err = services
        .import_ontology(
            "onto_limits",
            &doc(json!({ "node_types": too_many_nodes, "edge_types": [] })),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected node type limit error"));
    assert!(err.message().contains("max node types"), "{err}");

    let too_many_edges: Vec<Value> = (0..=MAX_EDGE_TYPES)
        .map(|i| json!({ "name": format!("et_{i}"), "properties": [] }))
        .collect();
    let err = services
        .import_ontology(
            "onto_limits",
            &doc(json!({ "node_types": [], "edge_types": too_many_edges })),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected edge type limit error"));
    assert!(err.message().contains("max edge types"), "{err}");

    let too_many_props: Vec<Value> = (0..=MAX_PROPERTIES)
        .map(|i| json!({ "name": format!("p_{i}"), "value_type": "string" }))
        .collect();
    let err = services
        .import_ontology(
            "onto_limits",
            &doc(json!({
                "node_types": [{ "name": "wide", "properties": too_many_props }],
                "edge_types": []
            })),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected properties limit error"));
    assert!(err.message().contains("max properties"), "{err}");

    let deep_chain: Vec<Value> = (0..=(MAX_INHERITANCE_DEPTH + 1))
        .map(|i| {
            let extends = if i == 0 {
                vec![]
            } else {
                vec![format!("chain_{}", i - 1)]
            };
            json!({ "name": format!("chain_{i}"), "extends": extends, "properties": [] })
        })
        .collect();
    let err = services
        .import_ontology(
            "onto_limits",
            &doc(json!({ "node_types": deep_chain, "edge_types": [] })),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .err()
        .unwrap_or_else(|| panic!("expected inheritance depth limit error"));
    assert!(err.message().contains("inheritance depth"), "{err}");

    assert_eq!(
        svc.storage()
            .revision()
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        rev1
    );
    let exported = services
        .export_ontology_document("onto_limits", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let names: Vec<&str> = exported
        .node_types
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert_eq!(names, vec!["existing_type"]);
}

#[tokio::test]
async fn bind_ontology_validates_live_graph_evicts_cache_and_guards_modes() {
    let dir = temp_dir("superaligned-ontology-rebind-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let cfg = parse_config(&json!({}), &Env::new()).unwrap_or_else(|e| panic!("{e}"));
    let deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    let services = GraphServices::new(Arc::clone(&graphs), deps);

    services
        .ensure_default_ontology()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    services
        .create_ontology_graph("onto_evo")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (onto_acc, onto_gn) = access_for("onto_evo");

    let v1 = services
        .import_ontology(
            "onto_evo",
            &doc(json!({
                "name": "evo",
                "node_types": [
                    {
                        "name": "fact",
                        "kind": "category",
                        "base_importance": 0.4,
                        "fallback": true
                    },
                    {
                        "name": "moment",
                        "kind": "category",
                        "base_importance": 0.35
                    },
                    {
                        "name": "person",
                        "kind": "entity",
                        "properties": [
                            {"name": "name", "value_type": "string", "required": true}
                        ]
                    },
                    {
                        "name": "company",
                        "kind": "entity",
                        "properties": [
                            {"name": "name", "value_type": "string", "required": true}
                        ]
                    }
                ],
                "edge_types": [
                    {
                        "name": "works_at",
                        "domain": ["person"],
                        "range": ["company"],
                        "role": "label"
                    }
                ]
            })),
            onto_acc
                .permit::<Write>(&onto_gn)
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    services
        .create_graph(
            "app_g",
            CreateGraphOntology::Ref {
                graph: "onto_evo".to_owned(),
                revision: Some(v1.revision),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let svc_v1 = services
        .get("app_g")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (app_acc, app_gn) = access_for("app_g");
    let seeded = svc_v1
        .apply_batch(
            Some(
                app_acc
                    .permit::<Write>(&app_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("ada".to_owned()),
                        kind: "person".to_owned(),
                        properties: props(json!({"name": "Ada"})),
                        ..BatchAddNodeOp::default()
                    }),
                    BatchOp::AddNode(BatchAddNodeOp {
                        ref_id: Some("acme".to_owned()),
                        kind: "company".to_owned(),
                        properties: props(json!({"name": "Acme"})),
                        ..BatchAddNodeOp::default()
                    }),
                    BatchOp::AddEdge(BatchAddEdgeOp {
                        kind: "works_at".to_owned(),
                        from: "ada".to_owned(),
                        to: "acme".to_owned(),
                        ..BatchAddEdgeOp::default()
                    }),
                    BatchOp::Write(BatchWriteOp::new("Ada joined Acme.", "fact")),
                ],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let ada_id = match &seeded.results[0] {
        BatchOpResult::NodeAdded { id, .. } => id.clone(),
        other => panic!("unexpected result: {other:?}"),
    };

    assert!(
        services
            .bind_ontology("missing", CreateGraphOntology::None)
            .await
            .is_err()
    );
    assert!(
        services
            .bind_ontology("onto_evo", CreateGraphOntology::None)
            .await
            .is_err()
    );
    assert!(
        services
            .bind_ontology("app_g", CreateGraphOntology::Metamodel)
            .await
            .is_err()
    );

    let v2 = services
        .import_ontology(
            "onto_evo",
            &doc(json!({
                "name": "evo",
                "node_types": [
                    {
                        "name": "fact",
                        "kind": "category",
                        "base_importance": 0.4,
                        "fallback": true
                    },
                    {
                        "name": "person",
                        "kind": "entity",
                        "properties": [
                            {"name": "name", "value_type": "string", "required": true},
                            {"name": "title", "value_type": "string", "required": false}
                        ]
                    },
                    {
                        "name": "company",
                        "kind": "entity",
                        "properties": [
                            {"name": "name", "value_type": "string", "required": true}
                        ]
                    },
                    {
                        "name": "project",
                        "kind": "entity",
                        "properties": [
                            {"name": "name", "value_type": "string", "required": true}
                        ]
                    }
                ],
                "edge_types": [
                    {
                        "name": "works_at",
                        "domain": ["person"],
                        "range": ["company"],
                        "role": "label"
                    }
                ]
            })),
            onto_acc
                .permit::<Write>(&onto_gn)
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let bound_v2 = services
        .bind_ontology(
            "app_g",
            CreateGraphOntology::Ref {
                graph: "onto_evo".to_owned(),
                revision: Some(v2.revision),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        bound_v2.ontology_ref,
        GraphOntology::Pinned(OntologyRef {
            graph: "onto_evo".to_owned(),
            revision: v2.revision,
        })
    );
    let svc_v2 = services
        .get("app_g")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        !Arc::ptr_eq(&svc_v1, &svc_v2),
        "rebinding must evict stale MemoryService"
    );
    svc_v2
        .apply_batch(
            Some(
                app_acc
                    .permit::<Write>(&app_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "project".to_owned(),
                    properties: props(json!({"name": "Apollo"})),
                    ..BatchAddNodeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let v3_required_email = services
        .import_ontology(
            "onto_evo",
            &doc(json!({
                "name": "evo",
                "node_types": [
                    {"name": "fact", "kind": "category", "base_importance": 0.4, "fallback": true},
                    {
                        "name": "person",
                        "kind": "entity",
                        "properties": [
                            {"name": "name", "value_type": "string", "required": true},
                            {"name": "email", "value_type": "string", "required": true}
                        ]
                    },
                    {"name": "company", "kind": "entity", "properties": [{"name": "name", "value_type": "string", "required": true}]},
                    {"name": "project", "kind": "entity", "properties": [{"name": "name", "value_type": "string", "required": true}]}
                ],
                "edge_types": [
                    {"name": "works_at", "domain": ["person"], "range": ["company"], "role": "label"}
                ]
            })),
            onto_acc
                .permit::<Write>(&onto_gn)
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let req_err = services
        .bind_ontology(
            "app_g",
            CreateGraphOntology::Ref {
                graph: "onto_evo".to_owned(),
                revision: Some(v3_required_email.revision),
            },
        )
        .await
        .unwrap_err();
    assert!(
        req_err.to_string().contains("missing required property"),
        "{req_err}"
    );

    let v4_bad_range = services
        .import_ontology(
            "onto_evo",
            &doc(json!({
                "name": "evo",
                "node_types": [
                    {"name": "fact", "kind": "category", "base_importance": 0.4, "fallback": true},
                    {"name": "person", "kind": "entity", "properties": [{"name": "name", "value_type": "string", "required": true}]},
                    {"name": "company", "kind": "entity", "properties": [{"name": "name", "value_type": "string", "required": true}]},
                    {"name": "project", "kind": "entity", "properties": [{"name": "name", "value_type": "string", "required": true}]}
                ],
                "edge_types": [
                    {"name": "works_at", "domain": ["person"], "range": ["project"], "role": "label"}
                ]
            })),
            onto_acc
                .permit::<Write>(&onto_gn)
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let edge_err = services
        .bind_ontology(
            "app_g",
            CreateGraphOntology::Ref {
                graph: "onto_evo".to_owned(),
                revision: Some(v4_bad_range.revision),
            },
        )
        .await
        .unwrap_err();
    assert!(edge_err.to_string().contains("not in range"), "{edge_err}");

    svc_v2
        .apply_batch(
            Some(
                app_acc
                    .permit::<Write>(&app_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::CloseNode(BatchCloseNodeOp { id: ada_id })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let bound_v3 = services
        .bind_ontology(
            "app_g",
            CreateGraphOntology::Ref {
                graph: "onto_evo".to_owned(),
                revision: Some(v3_required_email.revision),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        bound_v3.ontology_ref,
        GraphOntology::Pinned(OntologyRef {
            graph: "onto_evo".to_owned(),
            revision: v3_required_email.revision,
        })
    );

    let bound_none = services
        .bind_ontology("app_g", CreateGraphOntology::None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(bound_none.ontology_ref, GraphOntology::None);
    let svc_none = services
        .get("app_g")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    svc_none
        .apply_batch(
            Some(
                app_acc
                    .permit::<Write>(&app_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &ApplyRequest {
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    kind: "custom_untyped".to_owned(),
                    properties: props(json!({"anything": true})),
                    ..BatchAddNodeOp::default()
                })],
                ..ApplyRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    drop(services);
    for name in ["app_g", "onto_evo", DEFAULT_ONTOLOGY_GRAPH] {
        graphs
            .drop_graph(name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}
