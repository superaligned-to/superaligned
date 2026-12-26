use std::collections::{BTreeSet, HashMap};

use crate::core::entity_alias::{AliasEntry, Verdict, build_alias_table};
use crate::core::entity_type::bare_entity_name_in;
use crate::core::graph::build::{GraphFacts, assemble};
use crate::core::graph::types::{Edge, Node, NodeKind, entity_node_id, resolved_entity_ref};
use crate::core::vocab::{CategoryDef, EdgeDef, EdgeRole, EntityDef, Vocabulary};
use serde_json::{Map, Value, json};

use super::derive::Change;
use super::memory_tests::{AT, LATER, count, finish, memory, ok, open, target};
use super::{DERIVED, PostgresStore};
use crate::store::port::{MemoryPatch, StorageLike};

const LAST: &str = "2026-03-03T00:00:00.000Z";

type Rows = (BTreeSet<String>, BTreeSet<String>);

fn vocab(mention: &str) -> Vocabulary {
    let edge = |name: &str, role: EdgeRole| EdgeDef {
        name: name.to_owned(),
        weight: 0.5,
        timeless: true,
        role,
    };
    let entity = |prefix: &str| EntityDef {
        prefix: prefix.to_owned(),
        actor: false,
        dashed: true,
    };
    Vocabulary::new(
        vec![CategoryDef {
            name: "fact".to_owned(),
            base_importance: 0.4,
        }],
        "fact",
        vec![entity("project"), entity("person")],
        vec![
            edge(mention, EdgeRole::Mention),
            edge("supports", EdgeRole::Link),
            edge("co_occurs", EdgeRole::Thread),
        ],
    )
    .unwrap_or_else(|err| panic!("{err}"))
}

fn line(parts: &[&str]) -> String {
    parts.join(" ")
}

async fn held(store: &PostgresStore) -> Rows {
    let storage = store.storage();
    let derived = |provenance: &serde_json::Map<String, Value>| provenance.contains_key(DERIVED);
    let mut names: HashMap<String, String> = HashMap::new();
    let mut nodes = BTreeSet::new();
    for node in ok(storage.nodes_at(None).await) {
        if !derived(&node.provenance) {
            continue;
        }
        let name = node.properties["name"].as_str().unwrap_or_default();
        assert!(node.content.is_none(), "{name} carries content");
        nodes.insert(line(&[name, &node.kind]));
        names.insert(node.id, name.to_owned());
    }
    let end = |id: &str| names.get(id).cloned().unwrap_or_else(|| id.to_owned());
    let text = |val: Option<&Value>| val.and_then(Value::as_str).unwrap_or("-").to_owned();
    let edges = ok(storage.edges_at(None).await)
        .iter()
        .filter(|edge| derived(&edge.provenance))
        .map(|edge| {
            line(&[
                &edge.kind,
                &end(&edge.from),
                &end(&edge.to),
                &text(edge.properties.get("label")),
                &text(edge.properties.get("origin")),
                &edge.properties["confidence"].to_string(),
                edge.valid_at.as_deref().unwrap_or("-"),
            ])
        })
        .collect();
    (nodes, edges)
}

async fn assembled(store: &PostgresStore, vocab: &Vocabulary) -> Rows {
    let facts: Vec<GraphFacts> = ok(store.storage().graph_facts("default").await)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.indexable)
        .collect();
    let table = build_alias_table(&ok(store.storage().aliases("default").await));
    let resolve = |name: &str| table.resolve(name);
    let built = assemble(&facts, Some(&resolve), vocab);
    let mut names: HashMap<String, String> = HashMap::new();
    for f in &facts {
        let Some(raw) = &f.entity else {
            continue;
        };
        for spelling in std::iter::once(raw).chain(f.relations.iter().map(|(_, to)| to)) {
            let resolved = resolved_entity_ref(spelling, Some(&resolve));
            names.insert(
                entity_node_id(spelling, Some(&resolve)),
                bare_entity_name_in(vocab, &resolved).to_owned(),
            );
        }
    }
    let end = |id: &str| names.get(id).cloned().unwrap_or_else(|| id.to_owned());
    let nodes = built
        .nodes
        .values()
        .filter(|node| node.kind == NodeKind::Entity)
        .map(|node| line(&[&end(&node.id), node.subtype.as_deref().unwrap_or_default()]))
        .collect();
    let edges = built
        .edges
        .iter()
        .filter(|edge| edge.label.is_some() || !vocab.is_link(&edge.kind))
        .map(|edge| {
            line(&[
                &edge.kind,
                &end(&edge.from),
                &end(&edge.to),
                edge.label.as_deref().unwrap_or("-"),
                edge.origin.as_deref().unwrap_or("-"),
                &json!(edge.confidence).to_string(),
                edge.valid_at.as_deref().unwrap_or("-"),
            ])
        })
        .collect();
    (nodes, edges)
}

async fn in_step(store: &PostgresStore) -> bool {
    count(
        store,
        "select count(*) from schema_version where derived_revision = projection_revision and $1 <> ''",
        "x",
    )
    .await
        == 1
}

fn set(lines: &[&str]) -> BTreeSet<String> {
    lines.iter().map(|l| (*l).to_owned()).collect()
}

#[tokio::test]
async fn every_write_leaves_the_derived_rows_equal_to_the_assembly() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let vocab = vocab("about");
    ok(storage.materialize_with_schema(&vocab, false).await);
    let check = |step: &'static str| {
        let (store, vocab) = (&store, &vocab);
        async move {
            assert_eq!(held(store).await, assembled(store, vocab).await, "{step}");
            assert!(in_step(store).await, "{step}");
        }
    };
    let patch = |fields: Value| {
        let mut patch = MemoryPatch::new();
        for (key, val) in fields.as_object().into_iter().flatten() {
            patch.set(key, val.clone());
        }
        patch
    };

    let rev = ok(storage.revision().await);
    let first = json!({ "entityRef": "Acme", "threadId": "t", "created": AT });
    ok(storage.write_memory(memory("m1", first, "one")).await);
    assert_eq!(ok(storage.revision().await), rev + 1);
    assert_eq!(
        held(&store).await,
        (set(&["acme "]), set(&["about m1 acme - - 1.0 -"]))
    );
    check("a first record").await;

    let second = json!({ "entityRef": "project:acme", "threadId": "t", "created": LATER });
    ok(storage.write_memory(memory("m2", second, "two")).await);
    check("a second spelling").await;
    let third = json!({ "entityRef": "acme", "threadId": "t", "created": LAST, "confidence": 0.6,
        "relations": [{ "type": "uses", "target": "Ann" }] });
    ok(storage.write_memory(memory("m3", third, "three")).await);
    check("a relation").await;
    assert_eq!(
        held(&store).await.0,
        set(&["acme ", "acme project", "ann "])
    );

    let merge = AliasEntry {
        from: "project:acme".to_owned(),
        to: "acme".to_owned(),
        verdict: Verdict::Same,
        at: AT.to_owned(),
        reason: None,
    };
    ok(storage
        .add_node(crate::store::testing::alias_node("default", &merge))
        .await);
    check("an alias decision").await;
    assert_eq!(held(&store).await.0, set(&["acme project", "ann "]));

    ok(storage
        .update_memory("m1", &patch(json!({ "supersededBy": "m3" })), &[])
        .await);
    check("a supersession").await;
    ok(storage
        .update_memory("m2", &patch(json!({ "threadId": "u" })), &[])
        .await);
    check("a record leaves its thread").await;
    ok(storage
        .update_memory("m3", &patch(json!({ "status": "archived" })), &[])
        .await);
    check("a record is archived").await;
    assert_eq!(held(&store).await.0, set(&["acme project"]));
    ok(storage
        .update_memory(
            "m3",
            &patch(json!({ "status": "active", "valid_at": AT })),
            &[],
        )
        .await);
    check("a record comes back").await;
    let moved = json!({ "entityRef": "Globex", "created": AT });
    ok(storage.write_memory(memory("m1", moved, "one")).await);
    check("a record names another entity").await;
    ok(storage
        .update_memory("m1", &patch(json!({ "importance": { "score": 0.9 } })), &[])
        .await);
    check("a field the graph does not read").await;
    assert!(ok(storage.erase_node("m2").await));
    check("a purge").await;
    ok(storage
        .update_memory("m3", &patch(json!({ "status": "forgotten" })), &[])
        .await);
    check("a forgotten record").await;
    assert_eq!(
        count(
            &store,
            "select count(*) from edges where src = $1 or dst = $1 or properties->>'origin' = $1",
            "m3"
        )
        .await,
        0,
        "a forgotten record leaves no edge in any version"
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_write_counts_the_records_of_its_entity_instead_of_reading_them() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    ok(storage
        .materialize_with_schema(&vocab("about"), false)
        .await);
    let records = [
        (
            "m1",
            json!({ "entityRef": "Acme", "threadId": "t", "created": AT }),
        ),
        (
            "same-session",
            json!({ "entityRef": "Globex", "threadId": "t", "created": AT }),
        ),
        (
            "same-entity",
            json!({ "entityRef": "Acme", "threadId": "u", "created": AT }),
        ),
        (
            "related",
            json!({ "entityRef": "Initech", "created": AT,
            "relations": [{ "type": "uses", "target": "Acme" }] }),
        ),
        ("replaced", json!({ "supersededBy": "m1", "created": AT })),
    ];
    for (id, fields) in records {
        ok(storage.write_memory(memory(id, fields, id)).await);
    }

    let backend = store.backend();
    let change = Change {
        id: "m1".to_owned(),
        before: None,
        after: None,
    };
    let read: BTreeSet<String> = ok(backend.facts_around(&[change]).await)
        .into_iter()
        .map(|f| f.id)
        .collect();
    assert_eq!(read, set(&["m1", "replaced"]));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn rows_behind_their_records_are_derived_whole_at_the_next_start() {
    let Some((url, schema)) = target() else {
        return;
    };
    let vocab = vocab("about");
    let plain = open(&url, &schema).await;
    let fields = json!({ "entityRef": "Acme", "created": AT });
    ok(plain
        .storage()
        .write_memory(memory("m1", fields, "one"))
        .await);
    assert_eq!(held(&plain).await, (BTreeSet::new(), BTreeSet::new()));

    let store = open(&url, &schema).await;
    assert!(ok(store
        .storage()
        .materialize_with_schema(&vocab, false)
        .await));
    assert_eq!(held(&store).await, assembled(&store, &vocab).await);
    assert!(in_step(&store).await);

    let other = json!({ "entityRef": "person:ann", "created": AT });
    ok(plain
        .storage()
        .write_memory(memory("m2", other, "two"))
        .await);
    assert!(!in_step(&store).await);
    let own = json!({ "entityRef": "acme", "created": AT });
    ok(store
        .storage()
        .write_memory(memory("m3", own, "three"))
        .await);
    assert!(
        !in_step(&store).await,
        "a later write does not hide the gap"
    );

    assert!(ok(store
        .storage()
        .materialize_with_schema(&vocab, false)
        .await));
    let rows = held(&store).await;
    assert_eq!(rows, assembled(&store, &vocab).await);
    assert_eq!(rows.0, set(&["acme ", "ann person"]));
    assert!(in_step(&store).await);
    ok(plain.close().await);
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn pinned_derivation_never_emits_untyped_nodes_or_co_occurs_and_reconciles_bare_names() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let strict_vocab = vocab("about");
    ok(storage.materialize_with_schema(&strict_vocab, true).await);

    let explicit_project = ok(storage
        .add_node(Node {
            kind: "project".to_owned(),
            properties: std::iter::once(("name".to_owned(), Value::from("superaligned"))).collect(),
            ..Node::default()
        })
        .await);

    ok(storage
        .write_memory(memory(
            "m1",
            json!({
                "entityRef": "project:superaligned",
                "threadId": "th-1",
                "created": AT,
                "relations": [{ "type": "owned_by", "target": "person:superaligned" }]
            }),
            "superaligned project fact",
        ))
        .await);
    ok(storage
        .write_memory(memory(
            "m2",
            json!({
                "entityRef": "untyped_thing",
                "threadId": "th-1",
                "created": LATER,
                "relations": [{ "type": "touches", "target": "project:superaligned" }]
            }),
            "untyped ref in strict ontology",
        ))
        .await);

    let live_nodes = ok(storage.nodes_at(None).await);
    assert!(
        live_nodes.iter().all(|n| !n.kind.is_empty()),
        "pinned graph with no fallback entity must never materialize empty type: {live_nodes:?}"
    );
    let project_nodes: Vec<&Node> = live_nodes.iter().filter(|n| n.kind == "project").collect();
    assert_eq!(
        project_nodes.len(),
        1,
        "must reuse existing explicit project:superaligned node"
    );
    assert_eq!(project_nodes[0].id, explicit_project.id);
    assert_eq!(
        project_nodes[0]
            .properties
            .get("name")
            .and_then(Value::as_str),
        Some("superaligned")
    );

    let person_nodes: Vec<&Node> = live_nodes.iter().filter(|n| n.kind == "person").collect();
    assert_eq!(
        person_nodes.len(),
        1,
        "person:superaligned stays distinct from project:superaligned"
    );
    assert_eq!(
        person_nodes[0]
            .properties
            .get("name")
            .and_then(Value::as_str),
        Some("superaligned")
    );

    let live_edges = ok(storage.edges_at(None).await);
    assert!(
        live_edges.iter().all(|e| e.kind != "co_occurs"),
        "must not materialize co_occurs edges: {live_edges:?}"
    );
    assert!(
        live_edges
            .iter()
            .any(|e| e.kind == "about" && e.from == "m1" && e.to == explicit_project.id),
        "about edge must target reused explicit node: {live_edges:?}"
    );
    assert!(
        !live_edges.iter().any(|e| e.from == "m2" || e.to == "m2"),
        "edges touching unmaterialized untyped entity must be skipped: {live_edges:?}"
    );

    let fallback_vocab = strict_vocab
        .clone()
        .with_fallback_entity("project")
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(ok(storage
        .materialize_with_schema(&fallback_vocab, true)
        .await));
    let after_fallback = ok(storage.nodes_at(None).await);
    assert!(after_fallback.iter().all(|n| !n.kind.is_empty()));
    assert!(after_fallback.iter().any(|n| {
        n.kind == "project"
            && n.properties.get("name").and_then(Value::as_str) == Some("untyped_thing")
    }));

    let legacy_prefixed = ok(storage
        .add_node(Node {
            kind: "person".to_owned(),
            properties: std::iter::once(("name".to_owned(), Value::from("person:legacy_ann")))
                .collect(),
            provenance: std::iter::once((DERIVED.to_owned(), Value::from("migration"))).collect(),
            ..Node::default()
        })
        .await);
    ok(storage
        .add_edge(Edge {
            kind: "co_occurs".to_owned(),
            from: "m1".to_owned(),
            to: "m2".to_owned(),
            properties: Map::new(),
            provenance: std::iter::once((DERIVED.to_owned(), Value::from("migration"))).collect(),
            ..Edge::default()
        })
        .await);
    assert!(ok(storage
        .materialize_with_schema(&strict_vocab, true)
        .await));
    let cleaned_nodes = ok(storage.nodes_at(None).await);
    assert!(
        cleaned_nodes.iter().all(|n| n.id != legacy_prefixed.id),
        "stale legacy derived node must be closed"
    );
    assert!(
        cleaned_nodes.iter().any(|n| n.id == explicit_project.id),
        "explicit non-derived node must never be closed by derivation"
    );
    let cleaned_edges = ok(storage.edges_at(None).await);
    assert!(
        cleaned_edges.iter().all(|e| e.kind != "co_occurs"),
        "legacy derived co_occurs edge must be closed on re-derivation"
    );
    finish(&url, &schema, store).await;
}
