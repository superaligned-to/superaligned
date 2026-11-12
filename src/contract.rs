use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::ops::{self, Op, Verb};

const DOC: &str = include_str!("../contracts/openapi.json");

const NOT_YET: &[&str] = &[
    "capabilities",
    "diagnostics",
    "settings.get",
    "settings.update",
    "settings.testConnections",
    "memories.counts",
    "memories.changes",
    "memories.confirm",
    "graph",
    "recalls.diagnose",
    "recalls.diagnosis",
    "ingest.stream",
    "ingestLog.list",
    "ingestLog.health",
    "ingestQueue.list",
    "ingestQueue.stats",
    "ingestQueue.retry",
    "activity",
    "overview",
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
        Verb::Delete => "delete",
    }
}

struct Operation {
    id: String,
    verb: String,
    path: String,
    hosted: bool,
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
                hosted: node.get("x-edition").and_then(Value::as_str) == Some("ee"),
                node: node.clone(),
            });
        }
    }
    out
}

fn find<'a>(ops: &'a [Operation], op: Op) -> Option<&'a Operation> {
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
        assert!(!found.hosted, "{} is hosted-only", op.id);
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
    let local: BTreeSet<&str> = listed
        .iter()
        .filter(|o| !o.hosted)
        .map(|o| o.id.as_str())
        .collect();
    let expected: BTreeSet<&str> = implemented.union(&gaps).copied().collect();
    assert_eq!(
        local, expected,
        "the contract and the client disagree: add a method or list the gap"
    );
}

#[test]
fn hosted_routes_have_no_method() {
    let doc = doc();
    let hosted: BTreeSet<String> = operations(&doc)
        .into_iter()
        .filter(|o| o.hosted)
        .map(|o| o.id)
        .collect();
    assert!(!hosted.is_empty());
    for op in ops::ALL {
        assert!(!hosted.contains(op.id), "{} is hosted-only", op.id);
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
}

#[test]
fn the_vendored_contract_names_its_source() {
    let pin: Value = serde_json::from_str(include_str!("../contracts/bfm.json")).unwrap();
    assert_eq!(pin["file"], "openapi.json");
    assert_eq!(pin["sha256"].as_str().map(str::len), Some(64));
    assert!(pin["commit"].as_str().is_some_and(|c| !c.is_empty()));
}
