use std::collections::BTreeMap;

use serde_json::json;
use superaligned::{
    ApplyBatch, BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult, BatchRetract, BatchSetEdge,
    BatchSetNode, BatchWrite, BatchWriteCondition, BindGraphSchema, Client, CreateGraph,
    EdgeListQuery, GraphDirection, GraphGc, GraphSchemaInit, GraphSeed, GraphTraverse, GraphView,
    LexicalSearch, Link, LinkKind, NodeListQuery, NodeQuery, QueryOrder, Recall, SchemaDocument,
    Source, SupersessionCause, UpdateGraph,
};

use crate::support::{Mock, Reply, client};

#[tokio::test]
async fn graph_catalog_crud_routes_and_statuses() {
    let info = json!({"name": "team", "schema": {"mode": "metamodel"}, "ontology": {"mode": "metamodel"}, "is_default": false, "revision": 0});
    let updated_info = json!({"name": "work", "schema": {"mode": "metamodel"}, "ontology": {"mode": "metamodel"}, "is_default": true, "revision": 0});
    let mock = Mock::start(vec![
        Reply::json(200, &json!({"graphs": [info]})),
        Reply::json(201, &info),
        Reply::json(200, &info),
        Reply::json(200, &updated_info),
        Reply::json(200, &json!({"name": "work", "deleted": true})),
    ])
    .await;
    let c = client(&mock);

    let list = c.graphs().list().await.unwrap();
    assert_eq!(list.graphs.len(), 1);
    assert_eq!(list.graphs[0].schema.mode, "metamodel");
    assert!(!list.graphs[0].is_default);

    let created = c
        .graphs()
        .create(&CreateGraph::new("team").schema(GraphSchemaInit::Pinned {
            graph: "onto".to_owned(),
            revision: Some(2),
        }))
        .await
        .unwrap();
    assert_eq!(created.revision, Some(0));

    let fetched = c.graphs().get("team/a").await.unwrap();
    assert_eq!(fetched.name, "team");

    let updated = c
        .graphs()
        .update("team", &UpdateGraph::new().name("work").is_default(true))
        .await
        .unwrap();
    assert_eq!(updated.name, "work");
    assert!(updated.is_default);

    let deleted = c.graphs().delete("work").await.unwrap();
    assert!(deleted.deleted);

    let seen = mock.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("GET", "/v1/graphs")
    );
    assert_eq!(seen[1].method, "POST");
    assert_eq!(
        seen[1].json(),
        json!({"name": "team", "schema": {"graph": "onto", "revision": 2}})
    );
    assert_eq!(seen[2].path, "/v1/graphs/team%2Fa");
    assert_eq!(
        (seen[3].method.as_str(), seen[3].path.as_str()),
        ("PATCH", "/v1/graphs/team")
    );
    assert_eq!(seen[3].json(), json!({"name": "work", "is_default": true}));
    assert_eq!(
        (seen[4].method.as_str(), seen[4].path.as_str()),
        ("DELETE", "/v1/graphs/work")
    );
}

#[tokio::test]
async fn nodes_and_edges_pass_as_of_and_revision_filters() {
    let node = json!({
        "id": "n1",
        "type": "person",
        "properties": {"name": "Ada"},
        "provenance": {}
    });
    let edge = json!({
        "id": "e1",
        "type": "knows",
        "from": "n1",
        "to": "n2",
        "properties": {},
        "provenance": {}
    });
    let mock = Mock::start(vec![
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 3, "nodes": [node], "has_more": true, "next_offset": 30}),
        ),
        Reply::json(200, &node),
        Reply::json(200, &json!({"id": "n1", "erased": true})),
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 3, "edges": [edge], "has_more": false}),
        ),
        Reply::json(200, &edge),
    ])
    .await;
    let c = client(&mock);

    let nodes = c
        .graphs()
        .list_nodes(
            "g",
            &NodeListQuery::new()
                .node_type("person")
                .revision(3)
                .as_of("2026-11-27T10:00:00Z")
                .limit(20)
                .offset(10),
        )
        .await
        .unwrap();
    assert_eq!(nodes.nodes[0].kind, "person");
    assert_eq!(nodes.has_more, Some(true));
    assert_eq!(nodes.next_offset, Some(30));

    let n = c
        .graphs()
        .get_node(
            "g",
            "n/1",
            &GraphView::new().revision(2).as_of("2026-11-27T10:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(n.id, "n1");

    assert!(c.graphs().erase_node("g", "n1").await.unwrap().erased);

    let edges = c
        .graphs()
        .list_edges(
            "g",
            &EdgeListQuery::new()
                .edge_type("knows")
                .from("n1")
                .to("n2")
                .revision(3)
                .as_of("2026-11-27T10:00:00Z")
                .limit(10)
                .offset(5),
        )
        .await
        .unwrap();
    assert_eq!(edges.edges[0].from, "n1");
    assert_eq!(edges.has_more, Some(false));
    assert_eq!(edges.next_offset, None);

    let e = c
        .graphs()
        .get_edge("g", "e1", &GraphView::new().as_of("2026-11-27T10:00:00Z"))
        .await
        .unwrap();
    assert_eq!(e.to, "n2");

    let seen = mock.seen();
    assert_eq!(
        seen[0].query_pairs(),
        vec![
            ("type".into(), "person".into()),
            ("revision".into(), "3".into()),
            ("as_of".into(), "2026-11-27T10:00:00Z".into()),
            ("limit".into(), "20".into()),
            ("offset".into(), "10".into()),
        ]
    );
    assert_eq!(seen[1].path, "/v1/graphs/g/nodes/n%2F1");
    assert_eq!(
        seen[1].query_pairs(),
        vec![
            ("revision".into(), "2".into()),
            ("as_of".into(), "2026-11-27T10:00:00Z".into()),
        ]
    );
    assert_eq!(
        (seen[2].method.as_str(), seen[2].path.as_str()),
        ("DELETE", "/v1/graphs/g/nodes/n1")
    );
    assert_eq!(
        seen[3].query_pairs(),
        vec![
            ("type".into(), "knows".into()),
            ("from".into(), "n1".into()),
            ("to".into(), "n2".into()),
            ("revision".into(), "3".into()),
            ("as_of".into(), "2026-11-27T10:00:00Z".into()),
            ("limit".into(), "10".into()),
            ("offset".into(), "5".into()),
        ]
    );
    assert_eq!(
        seen[4].query_pairs(),
        vec![("as_of".into(), "2026-11-27T10:00:00Z".into())]
    );
}

#[tokio::test]
async fn apply_batch_encodes_all_operations_and_decodes_results() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "revision": 4,
            "idempotent_replay": false,
            "results": [
                {"kind": "node_added", "id": "n1", "ref_id": "a"},
                {"kind": "node_updated", "id": "n1", "changed": true},
                {"kind": "edge_added", "id": "e1"},
                {"kind": "edge_updated", "id": "e1", "changed": true},
                {"kind": "written", "id": "mem-1", "superseded_ids": []},
                {"kind": "links_added", "id": "mem-1", "changed": true},
                {"kind": "attributes_updated", "id": "mem-1", "changed": true},
                {"kind": "retracted", "id": "mem-1", "replay": false},
                {"kind": "edge_closed", "id": "e1", "closed": true},
                {"kind": "node_closed", "id": "n1", "closed": true},
                {"kind": "rejected", "reason": "task_brief"}
            ]
        }),
    )])
    .await;
    let c = client(&mock);

    let batch = ApplyBatch::new([
        BatchOp::add_node(
            BatchAddNode::new("person")
                .ref_id("a")
                .property("name", json!("Ada")),
        ),
        BatchOp::set_node(BatchSetNode::new("n1", "person").property("name", json!("Ada L."))),
        BatchOp::add_edge(BatchAddEdge::new("knows", "a", "b")),
        BatchOp::set_edge(BatchSetEdge::new("e1", "knows", "a", "b")),
        BatchOp::write(
            BatchWrite::new("Postgres 18", "decision")
                .entity_ref("project:superaligned")
                .source(Source::new().id("src-1").quote("Postgres 18"))
                .link(Link::new(LinkKind::Supports, "mem-0"))
                .condition(BatchWriteCondition::SupersedeByKey {
                    cause: Some(SupersessionCause::Correction),
                }),
        ),
        BatchOp::add_links("mem-1", vec![Link::new(LinkKind::Elaborates, "mem-0")]),
        BatchOp::update_attributes("mem-1", json!({"owner": "platform"})),
        BatchOp::retract(BatchRetract::new("mem-1").cause(SupersessionCause::Direct)),
        BatchOp::close_edge("e1"),
        BatchOp::close_node("n1"),
    ])
    .idempotency_key("k1")
    .session_key("s1");

    let out = c.graphs().apply("g", &batch).await.unwrap();
    assert_eq!(out.revision, 4);
    assert!(!out.idempotent_replay);
    assert!(matches!(
        out.results[0],
        BatchOpResult::NodeAdded { ref id, ref ref_id } if id == "n1" && ref_id.as_deref() == Some("a")
    ));
    assert!(matches!(
        out.results[4],
        BatchOpResult::Written { ref id, .. } if id == "mem-1"
    ));
    assert!(matches!(
        out.results[10],
        BatchOpResult::Rejected { ref reason } if reason == "task_brief"
    ));

    let body = mock.only().json();
    assert_eq!(body["idempotency_key"], "k1");
    assert_eq!(body["session_key"], "s1");
    assert_eq!(body["operations"][0]["op"], "add_node");
    assert_eq!(body["operations"][4]["op"], "write");
    assert_eq!(
        body["operations"][4]["condition"],
        json!({"supersede_by_key": {"cause": "correction"}})
    );
    assert_eq!(
        body["operations"][9],
        json!({"op": "close_node", "id": "n1"})
    );
}

#[tokio::test]
async fn lexical_search_and_structured_query_routes() {
    let hit = json!({
        "id": "n1",
        "type": "person",
        "score": 0.92,
        "lexical_rank": 1,
        "node": {"id": "n1", "type": "person", "properties": {"name": "Ada"}, "provenance": {}}
    });
    let mock = Mock::start(vec![
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 1, "hits": [hit], "has_more": true, "next_offset": 6}),
        ),
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 1, "nodes": [hit["node"]], "has_more": false}),
        ),
    ])
    .await;
    let c = client(&mock);

    let lx = c
        .graphs()
        .search_lexical(
            "g",
            &LexicalSearch::new("Ada").limit(5).offset(1).revision(1),
        )
        .await
        .unwrap();
    assert_eq!(lx.hits[0].lexical_rank, Some(1));
    assert_eq!(lx.has_more, Some(true));
    assert_eq!(lx.next_offset, Some(6));

    let qr = c
        .graphs()
        .query(
            "g",
            &NodeQuery::new()
                .node_type("person")
                .filter("name", json!("Ada"))
                .order_by("name")
                .order(QueryOrder::Desc)
                .revision(1)
                .as_of("2026-11-27T00:00:00Z")
                .limit(10)
                .offset(2),
        )
        .await
        .unwrap();
    assert_eq!(qr.nodes.len(), 1);
    assert_eq!(qr.has_more, Some(false));
    assert_eq!(qr.next_offset, None);

    let seen = mock.seen();
    assert_eq!(seen[0].path, "/v1/graphs/g/search/lexical");
    assert_eq!(
        seen[0].json(),
        json!({
            "text": "Ada",
            "revision": 1,
            "limit": 5,
            "offset": 1
        })
    );
    assert_eq!(seen[1].path, "/v1/graphs/g/query");
    assert_eq!(
        seen[1].json(),
        json!({
            "type": "person",
            "where": {"name": "Ada"},
            "order_by": "name",
            "order": "desc",
            "as_of": "2026-11-27T00:00:00Z",
            "revision": 1,
            "limit": 10,
            "offset": 2
        })
    );
}

#[tokio::test]
async fn schema_and_traverse_routes() {
    let mock = Mock::start(vec![
        Reply::json(
            200,
            &json!({"name": "onto", "node_types": [], "edge_types": []}),
        ),
        Reply::json(
            200,
            &json!({"name": "g", "schema": {"mode": "pinned", "graph": "onto_team", "revision": 2}, "ontology": {"mode": "pinned", "graph": "onto_team", "revision": 2}, "revision": 3}),
        ),
        Reply::json(
            200,
            &json!({"name": "g", "schema": {"mode": "none"}, "ontology": {"mode": "none"}, "revision": 3}),
        ),
        Reply::json(
            200,
            &json!({"graph": "onto", "revision": 1, "node_types": 1, "edge_types": 1}),
        ),
        Reply::json(
            200,
            &json!({
                "graph": "g",
                "revision": 2,
                "as_of": "2026-11-27T10:00:00Z",
                "hits": [{"id": "n1", "score": 1.0, "hops": 0}],
                "telemetry": {
                    "deepest_hop": 0, "exhausted": true, "nodes_visited": 1, "edges_walked": 0,
                    "skipped_by_max_nodes": 0, "capped_by_max_nodes": 0, "stopped_by_max_edges": false,
                    "culled_by_score": [0], "evicted_by_beam": [0]
                }
            }),
        ),
    ])
    .await;
    let c = client(&mock);

    let doc = c.graphs().export_schema("onto", Some(1)).await.unwrap();
    assert_eq!(doc.name.as_deref(), Some("onto"));

    let bound = c
        .graphs()
        .bind_schema("g/1", &BindGraphSchema::pinned("onto_team", Some(2)))
        .await
        .unwrap();
    assert_eq!(bound.schema.mode, "pinned");
    assert_eq!(bound.schema.graph.as_deref(), Some("onto_team"));
    assert_eq!(bound.schema.revision, Some(2));

    let unbound = c
        .graphs()
        .bind_schema("g", &BindGraphSchema::none())
        .await
        .unwrap();
    assert_eq!(unbound.schema.mode, "none");

    let imp = c
        .graphs()
        .import_schema(
            "onto",
            &SchemaDocument {
                name: None,
                node_types: Vec::new(),
                edge_types: Vec::new(),
                extra: BTreeMap::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(imp.node_types, 1);
    let seen = mock.seen();
    assert_eq!(seen[0].query, "revision=1");
    assert_eq!(
        (seen[1].method.as_str(), seen[1].path.as_str()),
        ("PUT", "/v1/graphs/g%2F1/schema")
    );
    assert_eq!(
        seen[1].json(),
        json!({"schema": {"graph": "onto_team", "revision": 2}})
    );
    assert_eq!(seen[2].json(), json!({"schema": "none"}));
    assert_eq!(seen[3].json(), json!({"node_types": [], "edge_types": []}));

    let trav = c
        .graphs()
        .traverse(
            "g",
            &GraphTraverse::new([GraphSeed::id("n1")])
                .direction(GraphDirection::Both)
                .revision(2),
        )
        .await
        .unwrap();
    assert!(trav.telemetry.exhausted);

    let _c_ref: &Client = &c;
}

#[tokio::test]
async fn graph_recall_posts_to_named_graph_and_decodes_result() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "context": "## Relevant memories\n\n- Use PG18.",
            "truncated": false,
            "includedMemories": [{"id": "mem-1"}],
            "omitted": [],
            "seedCount": 1,
            "expandedCount": 0,
            "settings": {"limit": 5},
            "memories": [{"id": "mem-1", "content": "Use PG18."}]
        }),
    )])
    .await;
    let c = client(&mock);

    let out = c
        .graphs()
        .recall(
            "team/a",
            &Recall::new("Which datastore?")
                .with_memories(true)
                .limit(5)
                .include_candidates(true)
                .principal("entity:person:alice"),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(out.included_memories[0].id, "mem-1");
    assert_eq!(out.memories.as_ref().map(Vec::len), Some(1));

    let seen = mock.only();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/v1/graphs/team%2Fa/recalls");
    assert_eq!(
        seen.json(),
        json!({
            "prompt": "Which datastore?",
            "withMemories": true,
            "limit": 5,
            "includeCandidates": true,
            "principal": "entity:person:alice"
        })
    );
}

#[tokio::test]
async fn graph_create_accepts_profile_schema_strings() {
    let mock = Mock::start(vec![
        Reply::json(
            201,
            &json!({"name": "founders", "schema": {"mode": "pinned", "graph": "founder"}, "ontology": {"mode": "pinned", "graph": "founder"}, "revision": 0}),
        ),
        Reply::json(
            201,
            &json!({"name": "team2", "schema": {"mode": "pinned", "graph": "onto_team", "revision": 2}, "ontology": {"mode": "pinned", "graph": "onto_team", "revision": 2}, "revision": 0}),
        ),
    ])
    .await;
    let c = client(&mock);

    let first = c
        .graphs()
        .create(
            &CreateGraph::new("founders").schema(GraphSchemaInit::Profile("founder".to_owned())),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(first.name, "founders");

    let second = c
        .graphs()
        .create(
            &CreateGraph::new("team2").schema(GraphSchemaInit::Profile("onto_team@2".to_owned())),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(second.name, "team2");

    let seen = mock.seen();
    assert_eq!(
        seen[0].json(),
        json!({"name": "founders", "schema": "founder"})
    );
    assert_eq!(
        seen[1].json(),
        json!({"name": "team2", "schema": "onto_team@2"})
    );
}

#[tokio::test]
async fn graph_stats_gets_named_graph_and_decodes_counts() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "graph": "team/a",
            "revision": 42,
            "schema": {"mode": "pinned", "graph": "ontology_default", "revision": 3}, "ontology": {"mode": "pinned", "graph": "ontology_default", "revision": 3},
            "nodes": 105,
            "edges": 340,
            "untyped_nodes": 5,
            "node_types": {"": 5, "decision": 20, "fact": 80},
            "edge_types": {"about": 200, "co_occurs": 140}
        }),
    )])
    .await;
    let c = client(&mock);

    let stats = c.graphs().stats("team/a").await.unwrap();
    assert_eq!(stats.graph, "team/a");
    assert_eq!(stats.revision, 42);
    assert_eq!(stats.schema.mode, "pinned");
    assert_eq!(stats.schema.graph.as_deref(), Some("ontology_default"));
    assert_eq!(stats.schema.revision, Some(3));
    assert_eq!(stats.nodes, 105);
    assert_eq!(stats.edges, 340);
    assert_eq!(stats.untyped_nodes, 5);
    assert_eq!(stats.node_types.get(""), Some(&5));
    assert_eq!(stats.node_types.get("fact"), Some(&80));
    assert_eq!(stats.edge_types.get("about"), Some(&200));

    let seen = mock.only();
    assert_eq!(seen.method, "GET");
    assert_eq!(seen.path, "/v1/graphs/team%2Fa/stats");
}

#[tokio::test]
async fn graph_gc_posts_to_named_graph_and_decodes_counts() {
    let mock = Mock::start(vec![
        Reply::json(
            200,
            &json!({
                "graph": "team/a",
                "dry_run": true,
                "revision": 42,
                "orphan_turns_pruned": 12,
                "co_occurs_edges_removed": 85,
                "duplicate_nodes_merged": 3,
                "prefixed_nodes_normalized": 1,
                "edges_rewired": 7,
                "edges_deduplicated": 2,
                "memories_promoted": 4,
                "empty_memories_closed": 9
            }),
        ),
        Reply::json(
            200,
            &json!({
                "graph": "team/a",
                "dry_run": false,
                "revision": 43,
                "orphan_turns_pruned": 0,
                "co_occurs_edges_removed": 0,
                "duplicate_nodes_merged": 0,
                "prefixed_nodes_normalized": 0,
                "edges_rewired": 0,
                "edges_deduplicated": 0,
                "memories_promoted": 0,
                "empty_memories_closed": 0
            }),
        ),
    ])
    .await;
    let c = client(&mock);

    let preview = c
        .graphs()
        .gc("team/a", &GraphGc::new().dry_run(true))
        .await
        .unwrap();
    assert_eq!(preview.graph, "team/a");
    assert!(preview.dry_run);
    assert_eq!(preview.revision, 42);
    assert_eq!(preview.orphan_turns_pruned, 12);
    assert_eq!(preview.co_occurs_edges_removed, 85);
    assert_eq!(preview.duplicate_nodes_merged, 3);
    assert_eq!(preview.prefixed_nodes_normalized, 1);
    assert_eq!(preview.edges_rewired, 7);
    assert_eq!(preview.edges_deduplicated, 2);
    assert_eq!(preview.memories_promoted, 4);
    assert_eq!(preview.empty_memories_closed, 9);

    let applied = c.graphs().gc("team/a", &GraphGc::new()).await.unwrap();
    assert!(!applied.dry_run);
    assert_eq!(applied.revision, 43);

    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/v1/graphs/team%2Fa/gc");
    assert_eq!(seen[0].json(), json!({"dry_run": true}));
    assert_eq!(seen[1].method, "POST");
    assert_eq!(seen[1].path, "/v1/graphs/team%2Fa/gc");
    assert_eq!(seen[1].json(), json!({}));
}

#[tokio::test]
#[expect(deprecated, reason = "the old names must keep working")]
async fn old_ontology_names_send_the_schema_calls() {
    let info = json!({"name": "g", "schema": {"mode": "none"}, "ontology": {"mode": "none"}, "revision": 1});
    let mock = Mock::start(vec![
        Reply::json(201, &info),
        Reply::json(200, &info),
        Reply::json(200, &json!({"node_types": [], "edge_types": []})),
        Reply::json(
            200,
            &json!({"graph": "onto", "revision": 1, "node_types": 0, "edge_types": 0}),
        ),
    ])
    .await;
    let c = client(&mock);

    let created = c
        .graphs()
        .create(&CreateGraph::new("g").ontology(superaligned::GraphOntologyInit::None))
        .await
        .unwrap();
    assert_eq!(created.ontology, created.schema);
    c.graphs()
        .bind_ontology("g", &superaligned::BindGraphOntology::default_ontology())
        .await
        .unwrap();
    let doc: superaligned::OntologyDocument = c.graphs().export_ontology("g", None).await.unwrap();
    c.graphs().import_ontology("onto", &doc).await.unwrap();

    let seen = mock.seen();
    assert_eq!(seen[0].json(), json!({"name": "g", "schema": "none"}));
    assert_eq!(seen[1].path, "/v1/graphs/g/schema");
    assert_eq!(seen[1].json(), json!({"schema": "default"}));
    assert_eq!(seen[2].path, "/v1/graphs/g/schema");
    assert_eq!(seen[3].path, "/v1/graphs/onto/schema/import");
}
