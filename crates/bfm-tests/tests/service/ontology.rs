#![recursion_limit = "256"]
#![allow(clippy::unwrap_used)]

//! End-to-end integration tests for END-3488:
//! storing ontologies as graphs, compiling to cached vocabularies,
//! validating mutation batches, tri-state graph creation, boot import,
//! import/export (profile TOML + JSON), provenance stamping, and never-store screening.

use std::sync::Arc;

use bfm_engine::core::access::{Access, Actor, CatalogScopes, Grants, GraphName, Scopes, Write};
use bfm_engine::core::compat::Env;
use bfm_engine::core::ontology::{
    CreateGraphOntology, GraphOntology, MAX_EDGE_TYPES, MAX_INHERITANCE_DEPTH, MAX_NODE_TYPES,
    MAX_PROPERTIES, META_EXTENDS, META_NODE_TYPE, OntologyDocument, OntologyRef,
};
use bfm_engine::service::config::parse_config;
use bfm_engine::service::profile::OntologyFormat;
use bfm_engine::service::sanitize::never_store_rule;
use bfm_engine::service::service::{
    BatchAddEdgeOp, BatchAddNodeOp, BatchMutation, BatchOpResult, BatchWriteOp, GraphServices,
    MutationBatchRequest, ServiceDeps, default_ontology_graph_name,
};
use bfm_engine::store::postgres::Graphs;
use bfm_tests::temp_dir;
use serde_json::{Map, Value, json};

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

fn props(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

#[tokio::test]
async fn ontology_graph_lifecycle_validation_extends_cycles_and_provenance() {
    let dir = temp_dir("bfm-ontology-e2e-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let raw = json!({
        "data_dir": dir.path(),
        "default_ontology": "default",
    });
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let deps = ServiceDeps::new(cfg.clone(), Arc::new(dir.storage()));
    let services = GraphServices::new(Arc::clone(&graphs), deps);

    // 1. Create an ontology graph governed by the fixed metamodel.
    let onto_row = services
        .create_ontology_graph("onto_team")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(onto_row.ontology_ref, GraphOntology::Metamodel);

    // 2. Import v1 ontology via JSON (goes through mutation batch -> nodes/edges, revisions, provenance).
    let v1_json = json!({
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
    })
    .to_string();

    let (onto_access, onto_gn) = access_for("onto_team");
    let write_p = onto_access
        .permit::<Write>(&onto_gn)
        .unwrap_or_else(|e| panic!("{e}"));
    let v1 = services
        .import_ontology("onto_team", OntologyFormat::Json, &v1_json, write_p)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(v1.node_types, 4);
    assert_eq!(v1.edge_types, 1);
    assert!(v1.revision > 0);

    // Verify ontology is stored as real graph nodes & edges with provenance.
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

    // 3. Reject a cycle inside the transaction (leaving ontology state untouched).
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
        .mutate_batch(
            Some(
                onto_access
                    .permit::<Write>(&onto_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &MutationBatchRequest {
                operations: vec![BatchMutation::AddEdge(BatchAddEdgeOp {
                    kind: META_EXTENDS.to_owned(),
                    from: person_node_id.clone(),
                    to: employee_node_id.clone(),
                    ..BatchAddEdgeOp::default()
                })],
                ..MutationBatchRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        cycle_err.to_string().contains("cycle"),
        "expected cycle rejection, got: {cycle_err}"
    );
    // Revision must not have advanced on rolled-back cycle transaction.
    assert_eq!(
        onto_svc
            .storage()
            .revision()
            .await
            .unwrap_or_else(|e| panic!("{e}")),
        v1.revision
    );

    // 4. Two instance graphs pin the same ontology at v1.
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

    // Compiled ontology is cached per (ontology, revision).
    let c1 = services
        .compiled_ontology("onto_team", v1.revision)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let c2 = services
        .compiled_ontology("onto_team", v1.revision)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(Arc::ptr_eq(&c1, &c2), "compiled ontology must be cached");

    // 5. Validate instance graph mutations: type, property types, extends inheritance, domain/range, provenance.
    let svc_a = services
        .get("inst_a")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (acc_a, gn_a) = access_for("inst_a");

    // Valid batch: employee (subtype of person) -> works_at -> company, plus a memory record.
    let ok_out = svc_a
        .mutate_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &MutationBatchRequest {
                operations: vec![
                    BatchMutation::AddNode(BatchAddNodeOp {
                        ref_id: Some("ada".to_owned()),
                        kind: "employee".to_owned(),
                        properties: props(json!({"name": "Ada", "level": 5})),
                        ..BatchAddNodeOp::default()
                    }),
                    BatchMutation::AddNode(BatchAddNodeOp {
                        ref_id: Some("acme".to_owned()),
                        kind: "company".to_owned(),
                        properties: props(json!({"name": "Acme"})),
                        ..BatchAddNodeOp::default()
                    }),
                    BatchMutation::AddEdge(BatchAddEdgeOp {
                        kind: "works_at".to_owned(),
                        from: "ada".to_owned(),
                        to: "acme".to_owned(),
                        properties: props(json!({"since": "2024-01-01T00:00:00Z"})),
                        ..BatchAddEdgeOp::default()
                    }),
                    BatchMutation::Write(BatchWriteOp::new(
                        "Ada leads platform engineering.",
                        "fact",
                    )),
                ],
                ..MutationBatchRequest::default()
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

    // Every instance node and edge records the ontology_graph and ontology_revision in provenance.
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

    // Invalid: unknown node type
    let bad_type = svc_a
        .mutate_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &MutationBatchRequest {
                operations: vec![BatchMutation::AddNode(BatchAddNodeOp {
                    kind: "spaceship".to_owned(),
                    properties: props(json!({"name": "Enterprise"})),
                    ..BatchAddNodeOp::default()
                })],
                ..MutationBatchRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        bad_type.to_string().contains("unknown node type"),
        "{bad_type}"
    );

    // Invalid: wrong property type (level expects integer, got string)
    let bad_prop = svc_a
        .mutate_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &MutationBatchRequest {
                operations: vec![BatchMutation::AddNode(BatchAddNodeOp {
                    kind: "employee".to_owned(),
                    properties: props(json!({"name": "Bob", "level": "senior"})),
                    ..BatchAddNodeOp::default()
                })],
                ..MutationBatchRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        bad_prop.to_string().contains("expects type integer"),
        "{bad_prop}"
    );

    // Invalid: domain/range violation (company -> works_at -> employee)
    let bad_domain = svc_a
        .mutate_batch(
            Some(
                acc_a
                    .permit::<Write>(&gn_a)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &MutationBatchRequest {
                operations: vec![BatchMutation::AddEdge(BatchAddEdgeOp {
                    kind: "works_at".to_owned(),
                    from: acme_id,
                    to: ada_id,
                    ..BatchAddEdgeOp::default()
                })],
                ..MutationBatchRequest::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        bad_domain.to_string().contains("not in domain"),
        "{bad_domain}"
    );

    // 6. Export ontology (JSON + Profile TOML) and check historical as-of export after v2 import.
    let exported_json = services
        .export_ontology("onto_team", OntologyFormat::Json, Some(v1.revision))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let parsed_doc: OntologyDocument =
        serde_json::from_str(&exported_json).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed_doc.node_types.len(), 4);
    assert_eq!(parsed_doc.edge_types.len(), 1);

    let exported_toml = services
        .export_ontology("onto_team", OntologyFormat::ProfileToml, Some(v1.revision))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        exported_toml.contains("prefix = \"employee\""),
        "{exported_toml}"
    );
    assert!(
        exported_toml.contains("name = \"works_at\""),
        "{exported_toml}"
    );

    // Clean up sibling graphs
    drop(services);
    for name in ["inst_a", "inst_b", "onto_team"] {
        graphs
            .drop_graph(name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

#[tokio::test]
async fn tri_state_graph_creation_boot_import_and_never_store_screening() {
    let dir = temp_dir("bfm-ontology-tristate-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let raw = json!({
        "data_dir": dir.path(),
        "default_ontology": "default",
    });
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg.clone(), Arc::new(dir.storage()));
    deps.never_store =
        vec![never_store_rule("TOP_SECRET_MARKER").unwrap_or_else(|e| panic!("{e}"))];
    let services = GraphServices::new(Arc::clone(&graphs), deps);

    // Boot imports the default profile through the public import path (idempotent on second call).
    let b1 = services
        .ensure_default_ontology(&cfg)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let b2 = services
        .ensure_default_ontology(&cfg)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(b1, b2);
    let default_onto_name = default_ontology_graph_name("default");
    assert!(matches!(
        &b1,
        GraphOntology::Pinned(r) if r.graph == default_onto_name && r.revision > 0
    ));

    // Tri-state 1: Absent (Default) resolves default_ontology.
    let g_default = services
        .create_graph("uses_default", CreateGraphOntology::Default)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(g_default.ontology_ref, b1);

    // Tri-state 2: Explicit None is schemaless.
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
        .mutate_batch(
            Some(
                free_acc
                    .permit::<Write>(&free_gn)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            None,
            &MutationBatchRequest {
                operations: vec![BatchMutation::AddNode(BatchAddNodeOp {
                    kind: "any_custom_type".to_owned(),
                    properties: props(json!({"anything": 123})),
                    ..BatchAddNodeOp::default()
                })],
                ..MutationBatchRequest::default()
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    // Never-store screening covers ontology text (descriptions, property names/values, etc.).
    services
        .create_ontology_graph("onto_screened")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (sc_acc, sc_gn) = access_for("onto_screened");
    let bad_toml = r#"
id = "leaked"
[[entity_types]]
prefix = "secret_thing"
desc = "Contains TOP_SECRET_MARKER in description"
"#;
    let err = services
        .import_ontology(
            "onto_screened",
            OntologyFormat::ProfileToml,
            bad_toml,
            sc_acc
                .permit::<Write>(&sc_gn)
                .unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("write refused"),
        "expected never-store refusal, got: {err}"
    );

    drop(services);
    for name in [
        "uses_default",
        "freeform",
        "onto_screened",
        &default_onto_name,
    ] {
        graphs
            .drop_graph(name)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }
}

#[tokio::test]
async fn erasing_node_in_ontology_graph_invalidates_ontology_cache() {
    use bfm_engine::core::access::Erase;

    let dir = temp_dir("bfm-ontology-erase-cache-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let raw = json!({"data_dir": dir.path()});
    let cfg =
        parse_config(&raw, &Env::new(), "/nonexistent-home").unwrap_or_else(|e| panic!("{e}"));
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
            OntologyFormat::Json,
            &json!({
                "node_types": [
                    {"name": "person", "properties": []},
                    {"name": "secret_type", "properties": []}
                ],
                "edge_types": []
            })
            .to_string(),
            acc.permit::<Write>(&gn).unwrap_or_else(|e| panic!("{e}")),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    // Warm ontology_cache at `outcome.revision`.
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
    let dir = temp_dir("bfm-ontology-limits-");
    let graphs = Arc::new(Graphs::new(dir.store().clone()));
    let cfg = parse_config(
        &json!({ "data_dir": dir.path() }),
        &Env::new(),
        "/nonexistent-home",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let mut deps = ServiceDeps::new(cfg, Arc::new(dir.storage()));
    deps.never_store =
        vec![never_store_rule("TOP_SECRET_MARKER").unwrap_or_else(|e| panic!("{e}"))];
    let services = GraphServices::new(Arc::clone(&graphs), deps);
    services
        .create_ontology_graph("onto_limits")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let (acc, gn) = access_for("onto_limits");
    let initial = services
        .import_ontology(
            "onto_limits",
            OntologyFormat::Json,
            &json!({
                "node_types": [{ "name": "existing_type", "properties": [] }],
                "edge_types": []
            })
            .to_string(),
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
                "description": if i == 0 { "TOP_SECRET_MARKER" } else { "ok" },
                "properties": []
            })
        })
        .collect();
    let err = services
        .import_ontology(
            "onto_limits",
            OntologyFormat::Json,
            &json!({ "node_types": too_many_nodes, "edge_types": [] }).to_string(),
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
            OntologyFormat::Json,
            &json!({ "node_types": [], "edge_types": too_many_edges }).to_string(),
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
            OntologyFormat::Json,
            &json!({
                "node_types": [{ "name": "wide", "properties": too_many_props }],
                "edge_types": []
            })
            .to_string(),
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
            OntologyFormat::Json,
            &json!({ "node_types": deep_chain, "edge_types": [] }).to_string(),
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
