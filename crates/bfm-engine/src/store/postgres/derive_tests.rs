use std::collections::{BTreeSet, HashMap};

use crate::core::entity_alias::{AliasEntry, Verdict, build_alias_table};
use crate::core::graph::build::{GraphFacts, assemble};
use crate::core::graph::types::{NodeKind, entity_node_id, resolved_entity_ref};
use crate::core::vocab::{CategoryDef, EdgeDef, EdgeRole, EntityDef, Vocabulary};
use serde_json::{Value, json};

use super::memory_tests::{AT, LATER, count, finish, memory, ok, open, stored, target};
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
    let facts: Vec<GraphFacts> = ok(store.storage().graph_facts(&["default".to_owned()]).await)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| f.indexable)
        .collect();
    let table = build_alias_table(&ok(store.state().aliases("default").await));
    let resolve = |name: &str| table.resolve(name);
    let built = assemble(&facts, Some(&resolve), vocab);
    let mut names: HashMap<String, String> = HashMap::new();
    for f in &facts {
        let Some(raw) = &f.entity else {
            continue;
        };
        for spelling in std::iter::once(raw).chain(f.relations.iter().map(|(_, to)| to)) {
            names.insert(
                entity_node_id(spelling, Some(&resolve)),
                resolved_entity_ref(spelling, Some(&resolve)),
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
async fn a_migrated_store_gets_its_entities_and_edges_from_the_assembly_once() {
    let Some((url, schema)) = target() else {
        return;
    };
    let (client, driver) = crate::store::tests_support::v6(&url, &schema).await;
    let records = [
        json!({ "id": "m1", "category": "fact", "created": AT, "entityRef": "project:Orbit", "threadId": "t1" }),
        json!({ "id": "m2", "category": "fact", "created": LATER, "entityRef": "orbit", "threadId": "t1", "supersededBy": "m3" }),
        json!({ "id": "m3", "created": LAST, "entityRef": "Ann", "threadId": "t1", "valid_at": AT,
            "relations": [{ "type": "works_on", "target": "project:orbit" }],
            "links": [{ "kind": "supports", "targetId": "m1" }] }),
        json!({ "id": "m4", "category": "fact", "created": AT, "entityRef": "ghost", "status": "archived" }),
    ];
    for mut fm in records {
        fm["namespace"] = json!("default");
        client
            .execute(
                "insert into memories(id, namespace, frontmatter, content) values ($1, 'default', $2::text::jsonb, 'body')",
                &[&fm["id"].as_str(), &fm.to_string()],
            )
            .await
            .unwrap_or_else(|err| panic!("{err}"));
    }
    let merge = AliasEntry {
        from: "project:orbit".to_owned(),
        to: "orbit".to_owned(),
        verdict: Verdict::Same,
        at: AT.to_owned(),
        reason: None,
    };
    client
        .execute(
            "insert into stream_entries(key, body) values ('default/aliases.jsonl', convert_to($1, 'UTF8'))",
            &[&crate::core::entity_alias::alias_line(&merge)],
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    drop(client);
    let _ = driver.await;

    let store = crate::store::tests_support::upgraded(&url, &schema).await;
    assert_eq!(held(&store).await, (BTreeSet::new(), BTreeSet::new()));
    assert!(!in_step(&store).await);
    ok(store.close().await);

    let store = open(&url, &schema).await;
    let storage = store.storage();
    let about = vocab("about");
    let before = ok(storage.revision().await);
    assert!(ok(storage.materialize(&about).await));
    let after = ok(storage.revision().await);
    assert_eq!(after, before + 1, "the whole derivation is one revision");
    assert!(in_step(&store).await);
    let third = (1.0_f64 / 3.0).to_string();
    let want = (
        set(&["ann ", "orbit project"]),
        set(&[
            "about m1 orbit - - 1.0 -",
            "about m2 orbit - - 1.0 -",
            "about m3 ann - - 1.0 -",
            "supersedes m3 m2 - - 1.0 -",
            "co_occurs m1 m2 - - 0.5 -",
            &format!("co_occurs m1 m3 - - {third} -"),
            "co_occurs m2 m3 - - 0.5 -",
            &format!("relation ann orbit works_on m3 0.8 {AT}"),
        ]),
    );
    assert_eq!(held(&store).await, want);
    assert_eq!(assembled(&store, &about).await, want);
    assert_eq!(
        count(
            &store,
            "select (select count(*) from nodes where provenance = $1::text::jsonb) + (select count(*) from edges where provenance = $1::text::jsonb)",
            r#"{"derived":"migration"}"#
        )
        .await,
        10
    );
    assert_eq!(ok(storage.edges_at(Some(before)).await).len(), 1);

    assert!(!ok(storage.materialize(&about).await));
    assert_eq!(ok(storage.revision().await), after);

    let mentions = vocab("mentions");
    assert!(ok(storage.materialize(&mentions).await));
    let renamed = held(&store).await;
    assert_eq!(renamed, assembled(&store, &mentions).await);
    assert!(renamed.1.contains("mentions m1 orbit - - 1.0 -"));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn every_write_leaves_the_derived_rows_equal_to_the_assembly() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let vocab = vocab("about");
    ok(storage.materialize(&vocab).await);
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
        set(&["acme ", "ann ", "project:acme project"])
    );

    let merge = AliasEntry {
        from: "project:acme".to_owned(),
        to: "acme".to_owned(),
        verdict: Verdict::Same,
        at: AT.to_owned(),
        reason: None,
    };
    ok(store.state().add_aliases("default", &[merge]).await);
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
    let locator = stored(&storage, "m2").await.locator;
    ok(storage
        .remove_memory_file(std::path::Path::new(&locator))
        .await);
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
    assert!(ok(store.storage().materialize(&vocab).await));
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

    assert!(ok(store.storage().materialize(&vocab).await));
    let rows = held(&store).await;
    assert_eq!(rows, assembled(&store, &vocab).await);
    assert_eq!(rows.0, set(&["acme ", "person:ann person"]));
    assert!(in_step(&store).await);
    ok(plain.close().await);
    finish(&url, &schema, store).await;
}
