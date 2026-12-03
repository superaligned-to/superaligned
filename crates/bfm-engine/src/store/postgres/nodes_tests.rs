use crate::core::graph::types::{Edge, Node};
use serde_json::{Value, json};

use super::Graphs;
use super::memory_tests::{
    AT, LATER, count, edges_of, fields, finish, memory, node_at, ok, open, stored, target,
};
use crate::store::port::{StorageLike, StoreError};

fn entity(kind: &str, name: &str) -> Node {
    Node {
        kind: kind.to_owned(),
        properties: fields(json!({ "name": name })),
        ..Node::default()
    }
}

fn edge(kind: &str, from: &str, to: &str) -> Edge {
    Edge {
        kind: kind.to_owned(),
        from: from.to_owned(),
        to: to.to_owned(),
        ..Edge::default()
    }
}

#[tokio::test]
async fn a_node_reads_at_each_revision_as_it_was_then() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let empty = ok(storage.revision().await);

    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let added = ok(storage.revision().await);
    assert_eq!(added, empty + 1);
    let mut renamed = ann.clone();
    renamed
        .properties
        .insert("name".to_owned(), Value::from("Ann B"));
    renamed.valid_at = Some(AT.to_owned());
    assert!(ok(storage.set_node(&renamed).await));
    let updated = ok(storage.revision().await);
    assert!(ok(storage.close_node(&ann.id).await));
    let closed = ok(storage.revision().await);
    assert_eq!(closed, empty + 3);
    ok(storage.add_node(entity("person", "bob")).await);

    assert_eq!(node_at(&storage, &ann.id, Some(empty)).await, None);
    assert_eq!(
        node_at(&storage, &ann.id, Some(added)).await,
        Some(ann.clone())
    );
    assert_eq!(
        node_at(&storage, &ann.id, Some(updated)).await,
        Some(renamed)
    );
    assert_eq!(node_at(&storage, &ann.id, Some(closed)).await, None);
    assert_eq!(node_at(&storage, &ann.id, None).await, None);
    assert_eq!(
        count(
            &store,
            "select count(*) from nodes where id = $1 and revision_to is not null",
            &ann.id
        )
        .await,
        2,
        "the update and the close each closed a version"
    );
    assert!(!ok(storage.set_node(&ann).await));
    assert!(!ok(storage.close_node(&ann.id).await));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn an_edge_reads_at_each_revision_and_closes_with_its_node() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let acme = ok(storage.add_node(entity("company", "acme")).await);

    let works = ok(storage.add_edge(edge("works_at", &ann.id, &acme.id)).await);
    let added = ok(storage.revision().await);
    let mut since = works.clone();
    since.properties.insert("since".to_owned(), json!(2020));
    since.invalid_at = Some(LATER.to_owned());
    assert!(ok(storage.set_edge(&since).await));
    let updated = ok(storage.revision().await);
    assert!(ok(storage.close_edge(&works.id).await));
    let closed = ok(storage.revision().await);
    assert!(!ok(storage.close_edge(&works.id).await));
    assert!(!ok(storage.set_edge(&works).await));

    let founded = ok(storage.add_edge(edge("founded", &ann.id, &acme.id)).await);
    let again = ok(storage.revision().await);
    assert!(ok(storage.close_node(&acme.id).await));

    assert_eq!(edges_of(&storage, &ann.id, Some(added - 1)).await, []);
    assert_eq!(
        edges_of(&storage, &ann.id, Some(added)).await,
        std::slice::from_ref(&works)
    );
    assert_eq!(edges_of(&storage, &ann.id, Some(updated)).await, [since]);
    assert_eq!(edges_of(&storage, &ann.id, Some(closed)).await, []);
    assert_eq!(edges_of(&storage, &ann.id, Some(again)).await, [founded]);
    assert_eq!(
        edges_of(&storage, &ann.id, None).await,
        [],
        "closing a node closes the edges that touch it"
    );
    assert_eq!(node_at(&storage, &ann.id, None).await, Some(ann));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn the_writes_of_one_transaction_share_its_revision() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let before = ok(storage.revision().await);

    let (ann, bob) = ok(storage
        .with_lock(
            "batch",
            Box::pin(async {
                let ann = storage.add_node(entity("person", "ann")).await?;
                let mut renamed = ann.clone();
                renamed
                    .properties
                    .insert("name".to_owned(), Value::from("Ann B"));
                storage.set_node(&renamed).await?;
                let bob = storage.add_node(entity("person", "bob")).await?;
                let knows = storage.add_edge(edge("knows", &ann.id, &bob.id)).await?;
                let mut since = knows.clone();
                since.properties.insert("since".to_owned(), json!(2020));
                storage.set_edge(&since).await?;
                storage.close_node(&bob.id).await?;
                let likes = storage.add_edge(edge("likes", &ann.id, &ann.id)).await?;
                storage.close_edge(&likes.id).await?;
                storage
                    .write_memory(memory("mem-1", json!({}), "first"))
                    .await?;
                storage
                    .write_memory(memory("mem-1", json!({}), "second"))
                    .await?;
                Ok::<_, StoreError>((renamed, bob))
            }),
        )
        .await);

    let after = ok(storage.revision().await);
    assert_eq!(after, before + 1);
    assert_eq!(ok(storage.nodes_at(Some(before)).await), []);
    assert_eq!(
        node_at(&storage, &ann.id, Some(after)).await.as_ref(),
        Some(&ann)
    );
    assert_eq!(ok(storage.edges_at(Some(after)).await), []);
    assert_eq!(stored(&storage, "mem-1").await.content, "second");
    let versions = "select count(*) from nodes where id = $1";
    assert_eq!(
        count(&store, versions, &ann.id).await,
        1,
        "a version rewritten before it commits leaves no copy"
    );
    assert_eq!(count(&store, versions, "mem-1").await, 1);
    assert_eq!(
        count(
            &store,
            "select count(*) from node_ids where id = $1",
            &bob.id
        )
        .await,
        0,
        "a node added and closed in one transaction never existed"
    );
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn an_edge_to_a_missing_node_is_refused() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let gone = ok(storage.add_node(entity("person", "bob")).await);
    assert!(ok(storage.close_node(&gone.id).await));
    let before = ok(storage.revision().await);

    for (from, to) in [
        (ann.id.as_str(), "nowhere"),
        ("nowhere", ann.id.as_str()),
        (ann.id.as_str(), gone.id.as_str()),
    ] {
        let missing = if from == ann.id { to } else { from };
        assert_eq!(
            storage
                .add_edge(edge("knows", from, to))
                .await
                .err()
                .map(|e| e.to_string()),
            Some(format!(
                "edge endpoint {missing} is not a node of this graph"
            ))
        );
    }
    assert_eq!(ok(storage.edges_at(None).await), []);
    assert_eq!(ok(storage.revision().await), before);
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn entity_nodes_and_typed_edges_round_trip_beside_the_memories() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    ok(storage
        .write_memory(memory("mem-1", json!({}), "ann leads orbit"))
        .await);
    let mut ann = entity("person", "ann");
    ann.id = "person:ann".to_owned();
    ann.valid_at = Some(AT.to_owned());
    ann.provenance = fields(json!({ "source": "mem-1" }));
    let ann = ok(storage.add_node(ann).await);
    assert_ne!(ann.id, "person:ann", "the id is minted");
    let orbit = ok(storage.add_node(entity("project", "orbit")).await);
    let mut about = edge("about", "mem-1", &ann.id);
    about.properties = fields(json!({ "weight": 0.7 }));
    about.provenance = fields(json!({ "source": "mem-1" }));
    let about = ok(storage.add_edge(about).await);
    let mut leads = edge("relation", &ann.id, &orbit.id);
    leads.properties = fields(json!({ "label": "leads" }));
    leads.valid_at = Some(AT.to_owned());
    let leads = ok(storage.add_edge(leads).await);

    assert_eq!(node_at(&storage, &ann.id, None).await, Some(ann.clone()));
    assert_eq!(node_at(&storage, &orbit.id, None).await, Some(orbit));
    let mut edges = ok(storage.edges_at(None).await);
    edges.sort_by(|a, b| a.kind.cmp(&b.kind));
    assert_eq!(edges, [about, leads]);
    assert_eq!(ok(storage.nodes_at(None).await).len(), 3);

    let ids: Vec<String> = ok(storage.read_all_memories(None).await)
        .iter()
        .filter_map(|file| file.frontmatter.id().map(str::to_owned))
        .collect();
    assert_eq!(ids, ["mem-1"], "an entity is not a memory");
    assert_eq!(ok(storage.get_memory_by_id(&ann.id, None).await), None);
    ok(storage.record_access(&ann.id, AT).await);
    assert_eq!(
        count(
            &store,
            "select count(*) from node_counters where node_id = $1",
            &ann.id
        )
        .await,
        0
    );

    let mut record = entity("fact", "x");
    record.content = Some("text".to_owned());
    assert!(storage.add_node(record.clone()).await.is_err());
    record.id = "mem-1".to_owned();
    assert!(storage.set_node(&record).await.is_err());
    record.content = None;
    assert!(
        !ok(storage.set_node(&record).await),
        "a record is not rewritten as an entity"
    );
    assert!(!ok(storage.close_node("mem-1").await));
    assert_eq!(stored(&storage, "mem-1").await.content, "ann leads orbit");
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn two_graphs_keep_their_own_nodes_and_revisions() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let graphs = Graphs::new(store.clone());
    let other = ok(graphs.create_graph("other").await);
    let (here, there) = (store.storage(), other.storage());

    let ann = ok(here.add_node(entity("person", "ann")).await);
    ok(here.write_memory(memory("mem-1", json!({}), "here")).await);
    assert_eq!(ok(here.revision().await), 2);
    assert_eq!(ok(there.revision().await), 0);
    assert_eq!(ok(there.nodes_at(None).await), []);

    let bob = ok(there.add_node(entity("person", "bob")).await);
    assert_eq!(ok(there.revision().await), 1);
    assert_eq!(ok(here.revision().await), 2);
    assert_eq!(
        ok(there.nodes_at(Some(1)).await),
        std::slice::from_ref(&bob)
    );
    assert_eq!(ok(here.nodes_at(Some(1)).await), std::slice::from_ref(&ann));

    for (from, to) in [(&bob.id, &ann.id), (&bob.id, &"mem-1".to_owned())] {
        assert_eq!(
            there
                .add_edge(edge("knows", from, to))
                .await
                .err()
                .map(|e| e.to_string()),
            Some(format!("edge endpoint {to} is not a node of this graph"))
        );
    }
    assert_eq!(ok(there.edges_at(None).await), []);
    assert_eq!(ok(there.revision().await), 1);

    assert_eq!(graphs.drop_graph("other").await.ok(), Some(true));
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn graph_stats_aggregates_live_nodes_and_edges_only() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();

    let empty = ok(storage.graph_stats().await);
    assert_eq!(empty.nodes, 0);
    assert_eq!(empty.edges, 0);
    assert_eq!(empty.untyped_nodes, 0);
    assert!(empty.node_types.is_empty());
    assert!(empty.edge_types.is_empty());

    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let bob = ok(storage.add_node(entity("person", "bob")).await);
    let orbit = ok(storage.add_node(entity("project", "orbit")).await);
    let untyped = ok(storage.add_node(entity("", "mystery")).await);
    let mut renamed = ann.clone();
    renamed
        .properties
        .insert("name".to_owned(), Value::from("Ann B"));
    assert!(ok(storage.set_node(&renamed).await));

    let e1 = ok(storage.add_edge(edge("works_on", &ann.id, &orbit.id)).await);
    let e2 = ok(storage.add_edge(edge("works_on", &bob.id, &orbit.id)).await);
    let e3 = ok(storage.add_edge(edge("knows", &ann.id, &bob.id)).await);
    let mut e1_updated = e1.clone();
    e1_updated
        .properties
        .insert("role".to_owned(), json!("lead"));
    assert!(ok(storage.set_edge(&e1_updated).await));

    let stats = ok(storage.graph_stats().await);
    assert_eq!(stats.nodes, 4);
    assert_eq!(stats.untyped_nodes, 1);
    assert_eq!(stats.edges, 3);
    assert_eq!(stats.node_types.get("person"), Some(&2));
    assert_eq!(stats.node_types.get("project"), Some(&1));
    assert_eq!(stats.node_types.get(""), Some(&1));
    assert_eq!(stats.edge_types.get("works_on"), Some(&2));
    assert_eq!(stats.edge_types.get("knows"), Some(&1));

    assert!(ok(storage.close_edge(&e2.id).await));
    assert!(ok(storage.close_node(&untyped.id).await));
    let _ = e3;

    let after = ok(storage.graph_stats().await);
    assert_eq!(after.nodes, 3);
    assert_eq!(after.untyped_nodes, 0);
    assert_eq!(after.edges, 2);
    assert_eq!(after.node_types.get(""), None);
    assert_eq!(after.node_types.get("person"), Some(&2));
    assert_eq!(after.node_types.get("project"), Some(&1));
    assert_eq!(after.edge_types.get("works_on"), Some(&1));
    assert_eq!(after.edge_types.get("knows"), Some(&1));

    finish(&url, &schema, store).await;
}
