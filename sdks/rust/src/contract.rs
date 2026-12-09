use std::collections::BTreeSet;

use serde_json::Value;

use crate::ops::{self, Op, Verb};

const DOC: &str = include_str!("../contracts/openapi.json");

fn doc() -> Value {
    serde_json::from_str(DOC).unwrap_or_else(|e| panic!("contract is not json: {e}"))
}

fn verb_key(verb: Verb) -> &'static str {
    match verb {
        Verb::Get => "get",
        Verb::Post => "post",
        Verb::Put => "put",
        Verb::Delete => "delete",
    }
}

struct Operation {
    id: String,
    verb: String,
    path: String,
    node: Value,
}

fn operations(doc: &Value) -> Vec<Operation> {
    let mut out = Vec::new();
    let paths = doc["paths"]
        .as_object()
        .unwrap_or_else(|| panic!("no paths"));
    for (path, item) in paths {
        let item = item.as_object().unwrap_or_else(|| panic!("bad path item"));
        for (verb, node) in item {
            if !["get", "post", "put", "patch", "delete"].contains(&verb.as_str()) {
                continue;
            }
            out.push(Operation {
                id: node["operationId"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{verb} {path} has no operationId"))
                    .to_owned(),
                verb: verb.clone(),
                path: path.clone(),
                node: node.clone(),
            });
        }
    }
    out
}

fn find(ops: &[Operation], op: Op) -> Option<&Operation> {
    ops.iter().find(|o| o.id == op.id)
}

#[test]
fn every_method_has_a_route_in_the_contract() {
    let doc = doc();
    let listed = operations(&doc);
    for op in ops::ALL {
        let found =
            find(&listed, *op).unwrap_or_else(|| panic!("{} is not in the contract", op.id));
        assert_eq!(found.verb, verb_key(op.verb), "{}", op.id);
        assert_eq!(found.path, op.path, "{}", op.id);
    }
}

#[test]
fn every_route_in_the_contract_is_a_method() {
    let doc = doc();
    let listed = operations(&doc);
    let implemented: BTreeSet<&str> = ops::ALL.iter().map(|o| o.id).collect();
    let local: BTreeSet<&str> = listed.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(
        local, implemented,
        "the contract and the client disagree: add or remove a method"
    );
    for op in &listed {
        if op.path.starts_with("/v1/graphs") {
            assert!(
                implemented.contains(op.id.as_str()),
                "graph route {} ({}) must be implemented",
                op.id,
                op.path
            );
        }
    }
}

fn example(node: &Value, pointer: &str) -> Option<Value> {
    node.pointer(pointer).cloned()
}

fn op_node(id: &str) -> Value {
    let doc = doc();
    operations(&doc)
        .into_iter()
        .find(|o| o.id == id)
        .unwrap_or_else(|| panic!("{id} is not in the contract"))
        .node
}

fn request_example(id: &str) -> Value {
    example(
        &op_node(id),
        "/requestBody/content/application~1json/example",
    )
    .unwrap_or_else(|| panic!("{id} has no request example"))
}

fn response_example(id: &str, status: &str) -> Value {
    example(
        &op_node(id),
        &format!("/responses/{status}/content/application~1json/example"),
    )
    .unwrap_or_else(|| panic!("{id} has no {status} example"))
}

#[test]
fn request_examples_are_what_the_builders_produce() {
    let recall = crate::Recall::new("Which datastore do we use?").with_memories(true);
    assert_eq!(
        serde_json::to_value(&recall).ok(),
        Some(request_example("recalls.run"))
    );
    assert_eq!(
        serde_json::to_value(recall).ok(),
        Some(request_example("graphs.recall"))
    );

    let bind = crate::BindGraphOntology::pinned("onto_team", Some(2));
    assert_eq!(
        serde_json::to_value(bind).ok(),
        Some(request_example("graphs.ontology.bind"))
    );

    let traverse = crate::GraphTraverse::new(["node_1"])
        .edge_types(["works_on"])
        .edge_weight("works_on", 0.9)
        .max_hops(3)
        .max_nodes(100)
        .max_edges(1000);
    assert_eq!(
        serde_json::to_value(traverse).ok(),
        Some(request_example("graphs.traverse"))
    );

    let gc = crate::GraphGc::new().dry_run(true);
    assert_eq!(
        serde_json::to_value(gc).ok(),
        Some(request_example("graphs.gc"))
    );
}

#[test]
fn response_examples_decode_into_the_result_types() {
    let recall: crate::RecallResult =
        serde_json::from_value(response_example("recalls.run", "200")).unwrap();
    assert_eq!(recall.included_memories.len(), 1);
    assert_eq!(recall.memories.as_ref().map(Vec::len), Some(1));

    let graph_recall: crate::RecallResult =
        serde_json::from_value(response_example("graphs.recall", "200")).unwrap();
    assert_eq!(graph_recall.included_memories.len(), 1);
    assert_eq!(graph_recall.memories.as_ref().map(Vec::len), Some(1));

    let traverse: crate::GraphTraverseResponse =
        serde_json::from_value(response_example("graphs.traverse", "200")).unwrap();
    assert_eq!(traverse.graph, "team_graph");
    assert_eq!(traverse.hits.len(), 2);

    let stats: crate::GraphStats =
        serde_json::from_value(response_example("graphs.stats", "200")).unwrap();
    assert_eq!(stats.graph, "default");
    assert_eq!(stats.nodes, 105);
    assert_eq!(stats.edges, 340);
    assert_eq!(stats.untyped_nodes, 5);
    assert_eq!(stats.node_types.get("fact"), Some(&80));
    assert_eq!(stats.edge_types.get("about"), Some(&200));

    let gc: crate::GraphGcResponse =
        serde_json::from_value(response_example("graphs.gc", "200")).unwrap();
    assert_eq!(gc.graph, "default");
    assert!(gc.dry_run);
    assert_eq!(gc.revision, 42);
    assert_eq!(gc.orphan_turns_pruned, 12);
    assert_eq!(gc.co_occurs_edges_removed, 85);
    assert_eq!(gc.duplicate_nodes_merged, 3);
    assert_eq!(gc.prefixed_nodes_normalized, 1);
    assert_eq!(gc.edges_rewired, 7);
    assert_eq!(gc.edges_deduplicated, 2);
    assert_eq!(gc.memories_promoted, 4);
    assert_eq!(gc.empty_memories_closed, 9);
}
