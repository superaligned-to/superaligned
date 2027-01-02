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

#[tokio::test]
async fn graph_stats_groups_live_nodes_by_status() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();

    assert!(ok(storage.graph_stats().await).node_statuses.is_empty());

    let with_status = |name: &str, status: &str| {
        let mut node = entity("fact", name);
        node.properties
            .insert("status".to_owned(), Value::from(status));
        node
    };
    ok(storage.add_node(with_status("a", "active")).await);
    ok(storage.add_node(with_status("b", "Active")).await);
    let candidate = ok(storage.add_node(with_status("c", "candidate")).await);
    ok(storage.add_node(with_status("d", "dormant")).await);
    ok(storage.add_node(with_status("e", " ")).await);
    ok(storage.add_node(entity("fact", "f")).await);
    let mut project_free_status = entity("project", "feat-gate-fixes");
    project_free_status.properties.insert(
        "status".to_owned(),
        Value::from("handoff written; 6 commits on feat/gate-fixes"),
    );
    ok(storage.add_node(project_free_status).await);
    let mut project_in_progress = entity("project", "wip");
    project_in_progress
        .properties
        .insert("status".to_owned(), Value::from("in_progress"));
    ok(storage.add_node(project_in_progress).await);
    let mut retracted = with_status("g", "active");
    retracted
        .properties
        .insert("supersessionCause".to_owned(), Value::from("retraction"));
    ok(storage.add_node(retracted).await);

    let stats = ok(storage.graph_stats().await);
    assert_eq!(stats.nodes, 9);
    assert_eq!(stats.node_statuses.len(), 3);
    assert_eq!(stats.node_statuses.get("active"), Some(&2));
    assert_eq!(stats.node_statuses.get("candidate"), Some(&1));
    assert_eq!(stats.node_statuses.get("dormant"), Some(&1));

    let mut promoted = candidate.clone();
    promoted
        .properties
        .insert("status".to_owned(), Value::from("active"));
    assert!(ok(storage.set_node(&promoted).await));

    let after = ok(storage.graph_stats().await);
    assert_eq!(after.node_statuses.get("active"), Some(&3));
    assert_eq!(after.node_statuses.get("candidate"), None);

    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn direct_lookups_and_filtered_lists_match_revisions_and_predicates() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();

    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let bob = ok(storage.add_node(entity("person", "bob")).await);
    let orbit = ok(storage.add_node(entity("project", "orbit")).await);
    let rev_created = ok(storage.revision().await);

    let mut ann_v2 = ann.clone();
    ann_v2
        .properties
        .insert("name".to_owned(), Value::from("Ann V2"));
    assert!(ok(storage.set_node(&ann_v2).await));
    let rev_updated = ok(storage.revision().await);

    let e1 = ok(storage.add_edge(edge("works_on", &ann.id, &orbit.id)).await);
    let e2 = ok(storage.add_edge(edge("works_on", &bob.id, &orbit.id)).await);
    let e3 = ok(storage.add_edge(edge("knows", &ann.id, &bob.id)).await);
    let rev_edges = ok(storage.revision().await);

    assert!(ok(storage.close_edge(&e2.id).await));
    assert!(ok(storage.close_node(&bob.id).await));

    assert_eq!(
        ok(storage.node_by_id(&ann.id, None).await),
        Some(ann_v2.clone())
    );
    assert_eq!(
        ok(storage.node_by_id(&ann.id, Some(rev_created)).await),
        Some(ann.clone())
    );
    assert_eq!(
        ok(storage.node_by_id(&ann.id, Some(rev_updated)).await),
        Some(ann_v2.clone())
    );
    assert_eq!(ok(storage.node_by_id(&bob.id, None).await), None);
    assert_eq!(
        ok(storage.node_by_id(&bob.id, Some(rev_edges)).await),
        Some(bob.clone())
    );
    assert_eq!(ok(storage.node_by_id("missing", None).await), None);

    let live_people = ok(storage
        .list_nodes_filtered(Some("person"), None, None, None)
        .await);
    assert_eq!(live_people, std::slice::from_ref(&ann_v2));
    let hist_people_limited = ok(storage
        .list_nodes_filtered(Some("person"), Some(rev_edges), Some(1), None)
        .await);
    assert_eq!(hist_people_limited.len(), 1);
    let hist_projects = ok(storage
        .list_nodes_filtered(Some("project"), Some(rev_edges), None, None)
        .await);
    assert_eq!(hist_projects, std::slice::from_ref(&orbit));

    assert_eq!(ok(storage.edge_by_id(&e1.id, None).await), Some(e1.clone()));
    assert_eq!(ok(storage.edge_by_id(&e2.id, None).await), None);
    assert_eq!(
        ok(storage.edge_by_id(&e2.id, Some(rev_edges)).await),
        Some(e2.clone())
    );
    assert_eq!(ok(storage.edge_by_id("missing", None).await), None);

    let live_works = ok(storage
        .list_edges_filtered(
            Some("works_on"),
            Some(&ann.id),
            Some(&orbit.id),
            None,
            None,
            None,
        )
        .await);
    assert_eq!(live_works, std::slice::from_ref(&e1));
    let hist_works_all = ok(storage
        .list_edges_filtered(
            Some("works_on"),
            None,
            Some(&orbit.id),
            Some(rev_edges),
            None,
            None,
        )
        .await);
    assert_eq!(hist_works_all.len(), 2);
    let hist_works_one = ok(storage
        .list_edges_filtered(
            Some("works_on"),
            None,
            Some(&orbit.id),
            Some(rev_edges),
            Some(1),
            None,
        )
        .await);
    assert_eq!(hist_works_one.len(), 1);
    let hist_knows = ok(storage
        .list_edges_filtered(
            Some("knows"),
            Some(&ann.id),
            Some(&bob.id),
            Some(rev_edges),
            None,
            None,
        )
        .await);
    assert_eq!(hist_knows, [e3]);

    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn filtered_lists_paginate_deterministically_by_c_collation_order() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();

    let mut created_nodes = Vec::new();
    for i in 0..5 {
        created_nodes.push(ok(storage
            .add_node(entity("item", &format!("item-{i}")))
            .await));
    }
    let anchor = ok(storage.add_node(entity("hub", "hub")).await);
    for n in &created_nodes {
        ok(storage.add_edge(edge("linked", &anchor.id, &n.id)).await);
    }

    let all_nodes = ok(storage
        .list_nodes_filtered(Some("item"), None, None, None)
        .await);
    assert_eq!(all_nodes.len(), 5);
    let all_node_ids: Vec<&str> = all_nodes.iter().map(|n| n.id.as_str()).collect();
    let mut sorted_node_ids = all_node_ids.clone();
    sorted_node_ids.sort_unstable();
    assert_eq!(all_node_ids, sorted_node_ids);

    let p0 = ok(storage
        .list_nodes_filtered(Some("item"), None, Some(2), Some(0))
        .await);
    let p1 = ok(storage
        .list_nodes_filtered(Some("item"), None, Some(2), Some(2))
        .await);
    let p2 = ok(storage
        .list_nodes_filtered(Some("item"), None, Some(2), Some(4))
        .await);
    let past = ok(storage
        .list_nodes_filtered(Some("item"), None, Some(2), Some(5))
        .await);
    let tail = ok(storage
        .list_nodes_filtered(Some("item"), None, None, Some(3))
        .await);
    assert_eq!(p0, all_nodes[0..2]);
    assert_eq!(p1, all_nodes[2..4]);
    assert_eq!(p2, all_nodes[4..5]);
    assert!(past.is_empty());
    assert_eq!(tail, all_nodes[3..5]);

    let all_edges = ok(storage
        .list_edges_filtered(Some("linked"), Some(&anchor.id), None, None, None, None)
        .await);
    assert_eq!(all_edges.len(), 5);
    let all_edge_ids: Vec<&str> = all_edges.iter().map(|e| e.id.as_str()).collect();
    let mut sorted_edge_ids = all_edge_ids.clone();
    sorted_edge_ids.sort_unstable();
    assert_eq!(all_edge_ids, sorted_edge_ids);

    let e0 = ok(storage
        .list_edges_filtered(
            Some("linked"),
            Some(&anchor.id),
            None,
            None,
            Some(2),
            Some(0),
        )
        .await);
    let e1 = ok(storage
        .list_edges_filtered(
            Some("linked"),
            Some(&anchor.id),
            None,
            None,
            Some(2),
            Some(2),
        )
        .await);
    let e2 = ok(storage
        .list_edges_filtered(
            Some("linked"),
            Some(&anchor.id),
            None,
            None,
            Some(2),
            Some(4),
        )
        .await);
    let epast = ok(storage
        .list_edges_filtered(
            Some("linked"),
            Some(&anchor.id),
            None,
            None,
            Some(2),
            Some(10),
        )
        .await);
    let etail = ok(storage
        .list_edges_filtered(Some("linked"), Some(&anchor.id), None, None, None, Some(3))
        .await);
    assert_eq!(e0, all_edges[0..2]);
    assert_eq!(e1, all_edges[2..4]);
    assert_eq!(e2, all_edges[4..5]);
    assert!(epast.is_empty());
    assert_eq!(etail, all_edges[3..5]);

    let rev = ok(storage.revision().await);
    assert!(ok(storage.close_edge(&all_edges[1].id).await));
    assert!(ok(storage.close_node(&all_nodes[1].id).await));
    let mut renamed = all_nodes[2].clone();
    renamed
        .properties
        .insert("name".to_owned(), Value::from("renamed"));
    assert!(ok(storage.set_node(&renamed).await));
    let mut old_nodes = Vec::new();
    let mut old_edges = Vec::new();
    for skip in [0, 2, 4] {
        old_nodes.extend(ok(storage
            .list_nodes_filtered(Some("item"), Some(rev), Some(2), Some(skip))
            .await));
        old_edges.extend(ok(storage
            .list_edges_filtered(Some("linked"), None, None, Some(rev), Some(2), Some(skip))
            .await));
    }
    assert_eq!(old_nodes, all_nodes);
    assert_eq!(old_edges, all_edges);

    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn erasing_an_entity_advances_the_memory_revision() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let before = ok(storage.memory_revision().await);

    assert!(ok(storage.erase_node(&ann.id).await));
    assert_ne!(ok(storage.memory_revision().await), before);
    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn node_changes_reports_added_updated_closed_and_erased_nodes_in_range() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let r0 = ok(storage.revision().await);

    assert_eq!(ok(storage.node_changes(r0, r0).await), Some(Vec::new()));
    assert_eq!(ok(storage.node_changes(r0 + 1, r0).await), None);
    assert_eq!(ok(storage.node_changes(-1, r0).await), None);

    let ann = ok(storage.add_node(entity("person", "ann")).await);
    ok(storage
        .write_memory(memory("mem-1", json!({}), "alpha guidelines"))
        .await);
    let bob = ok(storage.add_node(entity("person", "bob")).await);
    let r3 = ok(storage.revision().await);

    let mut expected_r0_r3 = vec![ann.id.clone(), bob.id.clone(), "mem-1".to_owned()];
    expected_r0_r3.sort();
    assert_eq!(ok(storage.node_changes(r0, r3).await), Some(expected_r0_r3));

    ok(storage.add_edge(edge("knows", &ann.id, &bob.id)).await);
    let r4 = ok(storage.revision().await);
    assert_eq!(ok(storage.node_changes(r3, r4).await), Some(Vec::new()));

    let mut ann_v2 = ann.clone();
    ann_v2
        .properties
        .insert("name".to_owned(), Value::from("Ann V2"));
    assert!(ok(storage.set_node(&ann_v2).await));
    let r5 = ok(storage.revision().await);
    assert_eq!(
        ok(storage.node_changes(r4, r5).await),
        Some(vec![ann.id.clone()])
    );

    assert!(ok(storage.close_node(&bob.id).await));
    let r6 = ok(storage.revision().await);
    assert_eq!(
        ok(storage.node_changes(r5, r6).await),
        Some(vec![bob.id.clone()])
    );

    assert!(ok(storage.erase_node("mem-1").await));
    let r7 = ok(storage.revision().await);
    assert_eq!(
        ok(storage.node_changes(r6, r7).await),
        Some(vec!["mem-1".to_owned()])
    );

    let mut expected_r4_r7 = vec![ann.id.clone(), bob.id.clone(), "mem-1".to_owned()];
    expected_r4_r7.sort();
    assert_eq!(ok(storage.node_changes(r4, r7).await), Some(expected_r4_r7));

    finish(&url, &schema, store).await;
}

#[tokio::test]
async fn a_reader_that_follows_the_changes_ends_with_the_same_graph() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let storage = store.storage();
    let ann = ok(storage.add_node(entity("person", "ann")).await);
    let bob = ok(storage.add_node(entity("person", "bob")).await);
    let cat = ok(storage.add_node(entity("person", "cat")).await);
    ok(storage.add_edge(edge("knows", &ann.id, &bob.id)).await);
    let gone = ok(storage.add_edge(edge("knows", &ann.id, &cat.id)).await);
    let since = ok(storage.revision().await);

    let mut renamed = ann.clone();
    renamed
        .properties
        .insert("name".to_owned(), Value::from("Ann B"));
    assert!(ok(storage.set_node(&renamed).await));
    let dan = ok(storage.add_node(entity("person", "dan")).await);
    let brief = ok(storage.add_node(entity("person", "brief")).await);
    assert!(ok(storage.close_node(&brief.id).await));
    assert!(ok(storage.close_edge(&gone.id).await));
    assert!(ok(storage.close_node(&cat.id).await));
    assert!(ok(storage.erase_node(&bob.id).await));
    let rev = ok(storage.revision().await);

    let all = ok(storage.changed_nodes(since, rev, 10, 0, None).await);
    let ids = |rows: &[Node]| rows.iter().map(|n| n.id.clone()).collect::<Vec<_>>();
    let sorted = |mut ids: Vec<String>| {
        ids.sort();
        ids
    };
    assert_eq!(ids(&all.rows), sorted(vec![ann.id.clone(), dan.id.clone()]));
    assert_eq!(
        all.rows
            .iter()
            .find(|n| n.id == ann.id)
            .and_then(|n| n.properties.get("name")),
        Some(&json!("Ann B"))
    );
    assert_eq!(
        all.removed,
        sorted(vec![bob.id.clone(), cat.id.clone(), brief.id.clone()])
    );
    assert!(all.next_after.is_none());

    let mut paged = (Vec::new(), Vec::new());
    for offset in [0, 2, 4] {
        let page = ok(storage.changed_nodes(since, rev, 2, offset, None).await);
        assert_eq!(page.next_after.is_some(), offset < 4);
        paged.0.extend(ids(&page.rows));
        paged.1.extend(page.removed);
    }
    assert_eq!(paged, (ids(&all.rows), all.removed));

    let edges = ok(storage.changed_edges(since, rev, 10, 0, None).await);
    assert!(edges.rows.is_empty());
    assert_eq!(edges.removed, vec![gone.id.clone()]);
    let first = ok(storage.changed_edges(0, since, 10, 0, None).await);
    assert_eq!(
        first.rows.iter().map(|e| &e.id).collect::<Vec<_>>(),
        [&gone.id]
    );

    let quiet = ok(storage.changed_nodes(rev, rev, 10, 0, None).await);
    assert!(quiet.rows.is_empty() && quiet.removed.is_empty() && quiet.next_after.is_none());
    finish(&url, &schema, store).await;
}
