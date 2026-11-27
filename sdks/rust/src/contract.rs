use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::ops::{self, Op, Verb};

const DOC: &str = include_str!("../contracts/openapi.json");

const NOT_YET: &[&str] = &[
    "me",
    "diagnostics",
    "settings.get",
    "memories.confirm",
    "recalls.diagnose",
    "ingest.stream",
    "ingestLog.list",
    "ingestLog.health",
    "ingestQueue.list",
    "ingestQueue.stats",
    "ingestQueue.retry",
    "activity",
    "imports.start",
    "imports.get",
    "documents.list",
    "corrections.undo",
    "purges.run",
];

fn doc() -> Value {
    serde_json::from_str(DOC).unwrap_or_else(|e| panic!("contract is not json: {e}"))
}

fn verb_key(verb: Verb) -> &'static str {
    match verb {
        Verb::Get => "get",
        Verb::Post => "post",
        Verb::Put => "put",
        Verb::Patch => "patch",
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
fn every_route_in_the_contract_is_a_method_or_a_named_gap() {
    let doc = doc();
    let listed = operations(&doc);
    let implemented: BTreeSet<&str> = ops::ALL.iter().map(|o| o.id).collect();
    let gaps: BTreeSet<&str> = NOT_YET.iter().copied().collect();
    assert!(
        implemented.is_disjoint(&gaps),
        "a method is also listed as a gap"
    );
    let local: BTreeSet<&str> = listed.iter().map(|o| o.id.as_str()).collect();
    let expected: BTreeSet<&str> = implemented.union(&gaps).copied().collect();
    assert_eq!(
        local, expected,
        "the contract and the client disagree: add a method or list the gap"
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
    let write = crate::Write::new("Use PostgreSQL for the project datastore.", "decision");
    assert_eq!(
        serde_json::to_value(write).ok(),
        Some(request_example("memories.write"))
    );

    let patch = crate::AttributesPatch::new()
        .set("owner", "platform")
        .remove("draft");
    assert_eq!(
        serde_json::to_value(patch).ok(),
        Some(request_example("memories.update"))
    );

    let links = [crate::Link::new(
        crate::LinkKind::Supports,
        "mem-c54d686ee84cb4196aa70fc8",
    )];
    assert_eq!(
        serde_json::to_value(crate::memories::LinksAdd { links: &links }).ok(),
        Some(request_example("memories.link"))
    );

    let recall = crate::Recall::new("Which datastore do we use?").with_memories(true);
    assert_eq!(
        serde_json::to_value(recall).ok(),
        Some(request_example("recalls.run"))
    );

    let turn = crate::Turn::new("s1", crate::Role::User, "We chose sqlite for the cache.");
    assert_eq!(
        serde_json::to_value(turn).ok(),
        Some(request_example("turns.send"))
    );

    let ingest = request_example("ingest.send");
    let items: Vec<crate::Item> = vec![
        crate::Item::new(
            "billing",
            crate::Kind::Fact,
            json!({"content": "The invoice export runs nightly at 02:00.", "category": "fact"}),
        )
        .external_id("inv-1"),
        crate::Item::new(
            "ci",
            crate::Kind::Event,
            json!({"text": "build 77 passed on main"}),
        ),
    ];
    assert_eq!(
        serde_json::to_value(json!({"items": items})).ok(),
        Some(ingest)
    );

    let proj = crate::ProjectionDefinition::new(["person", "project"])
        .edge_type("works_on", 1.5)
        .temporal(crate::TemporalConstraint::Any);
    assert_eq!(
        serde_json::to_value(json!({"definition": proj})).ok(),
        Some(request_example("graphs.projections.put"))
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

    let paths = crate::GraphPath::new("node_1", "node_2")
        .edge_types(["knows", "works_on"])
        .max_hops(6)
        .max_nodes(500)
        .max_edges(5000);
    assert_eq!(
        serde_json::to_value(paths).ok(),
        Some(request_example("graphs.paths"))
    );

    let pagerank = crate::GraphPageRank::new([crate::GraphSeed::weighted("node_1", 1.0)])
        .damping(0.85)
        .max_iters(100)
        .max_nodes(5000)
        .max_edges(50000);
    assert_eq!(
        serde_json::to_value(pagerank).ok(),
        Some(request_example("graphs.pagerank"))
    );
}

#[test]
fn response_examples_decode_into_the_result_types() {
    let written: crate::Written =
        serde_json::from_value(response_example("memories.write", "200")).unwrap();
    assert_eq!(written.id.as_deref(), Some("mem-c54d686ee84cb4196aa70fc8"));

    let recall: crate::RecallResult =
        serde_json::from_value(response_example("recalls.run", "200")).unwrap();
    assert_eq!(recall.included_memories.len(), 1);
    assert_eq!(recall.memories.as_ref().map(Vec::len), Some(1));

    let turn: crate::TurnResult =
        serde_json::from_value(response_example("turns.send", "200")).unwrap();
    assert_eq!(turn.extracted, 0);

    let ingest: crate::IngestResult =
        serde_json::from_value(response_example("ingest.send", "202")).unwrap();
    assert_eq!(ingest.accepted, 2);

    let traverse: crate::GraphTraverseResponse =
        serde_json::from_value(response_example("graphs.traverse", "200")).unwrap();
    assert_eq!(traverse.graph, "team_graph");
    assert_eq!(traverse.hits.len(), 2);

    let paths: crate::GraphPathResponse =
        serde_json::from_value(response_example("graphs.paths", "200")).unwrap();
    assert!(paths.found);
    assert_eq!(paths.path.as_ref().map(|p| p.hops), Some(1));

    let pagerank: crate::GraphPageRankResponse =
        serde_json::from_value(response_example("graphs.pagerank", "200")).unwrap();
    assert!(pagerank.converged);
    assert_eq!(pagerank.scores.len(), 2);
}

#[test]
fn the_vendored_contract_names_its_source() {
    let pin: Value = serde_json::from_str(include_str!("../contracts/bfm.json")).unwrap();
    assert_eq!(pin["file"], "docs/openapi.json");
    assert_eq!(pin["sha256"].as_str().map(str::len), Some(64));
    assert!(pin["commit"].as_str().is_some_and(|c| !c.is_empty()));
}
