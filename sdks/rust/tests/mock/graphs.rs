use std::collections::BTreeMap;

use bfm::{
    BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult, BatchRetract, BatchSetEdge, BatchSetNode,
    BatchWrite, BatchWriteCondition, Client, CommunityEventKind, CommunityEvolution,
    CommunityMemberQuery, CommunityRun, CreateGraph, EdgeListQuery, GraphDirection,
    GraphOntologyInit, GraphPageRank, GraphPath, GraphSeed, GraphTraverse, GraphView, HybridSearch,
    HybridWeights, LexicalSearch, Link, LinkKind, MutateBatch, NodeListQuery, NodeQuery,
    OntologyDocument, ProjectionDefinition, PutVector, QueryOrder, Source, SupersessionCause,
    TemporalConstraint, VectorSearch, VectorSpace,
};
use serde_json::json;

use crate::support::{Mock, Reply, client};

#[tokio::test]
async fn graph_catalog_crud_routes_and_statuses() {
    let info = json!({"name": "team", "ontology": {"mode": "metamodel"}, "revision": 0});
    let mock = Mock::start(vec![
        Reply::json(200, &json!({"graphs": [info]})),
        Reply::json(201, &info),
        Reply::json(200, &info),
        Reply::json(200, &json!({"name": "team", "deleted": true})),
    ])
    .await;
    let c = client(&mock);

    let list = c.graphs().list().await.unwrap();
    assert_eq!(list.graphs.len(), 1);
    assert_eq!(list.graphs[0].ontology.mode, "metamodel");

    let created = c
        .graphs()
        .create(
            &CreateGraph::new("team").ontology(GraphOntologyInit::Pinned {
                graph: "onto".to_owned(),
                revision: Some(2),
            }),
        )
        .await
        .unwrap();
    assert_eq!(created.revision, Some(0));

    let fetched = c.graphs().get("team/a").await.unwrap();
    assert_eq!(fetched.name, "team");

    let deleted = c.graphs().delete("team").await.unwrap();
    assert!(deleted.deleted);

    let seen = mock.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("GET", "/v1/graphs")
    );
    assert_eq!(seen[1].method, "POST");
    assert_eq!(
        seen[1].json(),
        json!({"name": "team", "ontology": {"graph": "onto", "revision": 2}})
    );
    assert_eq!(seen[2].path, "/v1/graphs/team%2Fa");
    assert_eq!(
        (seen[3].method.as_str(), seen[3].path.as_str()),
        ("DELETE", "/v1/graphs/team")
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
        Reply::json(200, &json!({"graph": "g", "revision": 3, "nodes": [node]})),
        Reply::json(200, &node),
        Reply::json(200, &json!({"id": "n1", "erased": true})),
        Reply::json(200, &json!({"graph": "g", "revision": 3, "edges": [edge]})),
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
                .limit(20),
        )
        .await
        .unwrap();
    assert_eq!(nodes.nodes[0].kind, "person");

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
                .limit(10),
        )
        .await
        .unwrap();
    assert_eq!(edges.edges[0].from, "n1");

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
        ]
    );
    assert_eq!(
        seen[4].query_pairs(),
        vec![("as_of".into(), "2026-11-27T10:00:00Z".into())]
    );
}

#[tokio::test]
async fn mutate_batch_encodes_all_operations_and_decodes_results() {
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
                {"kind": "node_closed", "id": "n1", "closed": true}
            ]
        }),
    )])
    .await;
    let c = client(&mock);

    let batch = MutateBatch::new([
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
                .entity_ref("project:bfm")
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

    let out = c.graphs().mutate("g", &batch).await.unwrap();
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
async fn vectors_search_and_structured_query_routes() {
    let hit = json!({
        "id": "n1",
        "type": "person",
        "score": 0.92,
        "lexical_rank": 1,
        "vector_rank": 2,
        "node": {"id": "n1", "type": "person", "properties": {"name": "Ada"}, "provenance": {}}
    });
    let mock = Mock::start(vec![
        Reply::json(200, &json!({"id": "n1", "space": "v1", "dimensions": 3})),
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 1, "space": "v1", "hits": [hit], "degraded": false}),
        ),
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 1, "hits": [hit], "degraded": false}),
        ),
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 1, "space": "v1", "hits": [hit], "degraded": false}),
        ),
        Reply::json(
            200,
            &json!({"graph": "g", "revision": 1, "nodes": [hit["node"]]}),
        ),
    ])
    .await;
    let c = client(&mock);

    let pv = c
        .graphs()
        .put_vector(
            "g",
            "n1",
            &PutVector::new(VectorSpace::new("v1").dimensions(3), vec![1.0, 0.0, 0.0]),
        )
        .await
        .unwrap();
    assert_eq!(pv.dimensions, 3);

    let vs = c
        .graphs()
        .search_vectors(
            "g",
            &VectorSearch::vector("v1", vec![1.0, 0.0, 0.0])
                .revision(1)
                .as_of("2026-11-27T00:00:00Z")
                .limit(5),
        )
        .await
        .unwrap();
    assert_eq!(vs.hits[0].id, "n1");

    let lx = c
        .graphs()
        .search_lexical("g", &LexicalSearch::new("Ada").limit(5).revision(1))
        .await
        .unwrap();
    assert_eq!(lx.hits[0].lexical_rank, Some(1));

    let hy = c
        .graphs()
        .search_hybrid(
            "g",
            &HybridSearch::new("Ada")
                .vector("v1", vec![1.0, 0.0, 0.0])
                .weights(HybridWeights::new().lexical(0.7).vector(0.3))
                .limit(5),
        )
        .await
        .unwrap();
    assert_eq!(hy.hits[0].vector_rank, Some(2));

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
                .limit(10),
        )
        .await
        .unwrap();
    assert_eq!(qr.nodes.len(), 1);

    let seen = mock.seen();
    assert_eq!(
        (seen[0].method.as_str(), seen[0].path.as_str()),
        ("PUT", "/v1/graphs/g/nodes/n1/vectors")
    );
    assert_eq!(seen[1].path, "/v1/graphs/g/vectors/search");
    assert_eq!(seen[2].path, "/v1/graphs/g/search/lexical");
    assert_eq!(seen[3].path, "/v1/graphs/g/search/hybrid");
    assert_eq!(seen[4].path, "/v1/graphs/g/query");
    assert_eq!(
        seen[4].json(),
        json!({
            "type": "person",
            "where": {"name": "Ada"},
            "order_by": "name",
            "order": "desc",
            "as_of": "2026-11-27T00:00:00Z",
            "revision": 1,
            "limit": 10
        })
    );
}

#[tokio::test]
async fn ontology_projections_and_algo_routes() {
    let proj_record = json!({
        "name": "people",
        "version": 1,
        "definition": {"node_types": ["person"], "edge_types": {"knows": 1.5}, "temporal": {"kind": "any"}},
        "created_at": "2026-11-27T10:00:00Z"
    });
    let mock = Mock::start(vec![
        Reply::json(200, &json!({"name": "onto", "node_types": [], "edge_types": []})),
        Reply::json(200, &json!({"graph": "onto", "revision": 1, "node_types": 1, "edge_types": 1})),
        Reply::json(200, &json!({"graph": "g", "projections": [proj_record]})),
        Reply::json(201, &proj_record),
        Reply::json(200, &proj_record),
        Reply::json(200, &json!({"name": "people", "deleted": true})),
        Reply::json(200, &json!({"name": "people", "versions": [proj_record]})),
        Reply::json(
            200,
            &json!({
                "graph": "g",
                "projection": "people",
                "version": 1,
                "revision": 2,
                "digest": "abc",
                "nodes": [{"id": "n1", "type": "person"}],
                "edges": [{"id": "e1", "type": "knows", "from": "n1", "to": "n2", "weight": 1.5}]
            }),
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
        Reply::json(
            200,
            &json!({
                "graph": "g", "revision": 2, "as_of": "2026-11-27T10:00:00Z",
                "found": false, "reason": "unreachable"
            }),
        ),
        Reply::json(
            200,
            &json!({
                "graph": "g", "revision": 2, "as_of": "2026-11-27T10:00:00Z",
                "iterations": 3, "converged": true, "scores": [{"id": "n1", "score": 1.0}]
            }),
        ),
    ])
    .await;
    let c = client(&mock);

    let doc = c.graphs().export_ontology("onto", Some(1)).await.unwrap();
    assert_eq!(doc.name.as_deref(), Some("onto"));

    let imp = c
        .graphs()
        .import_ontology(
            "onto",
            &OntologyDocument {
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
    assert_eq!(seen[1].json(), json!({"node_types": [], "edge_types": []}));

    assert_eq!(
        c.graphs()
            .list_projections("g")
            .await
            .unwrap()
            .projections
            .len(),
        1
    );
    let put = c
        .graphs()
        .put_projection(
            "g",
            "people",
            &ProjectionDefinition::new(["person"])
                .edge_type("knows", 1.5)
                .temporal(TemporalConstraint::Any),
        )
        .await
        .unwrap();
    assert_eq!(put.version, 1);
    assert_eq!(
        c.graphs()
            .get_projection("g", "people", Some(1))
            .await
            .unwrap()
            .name,
        "people"
    );
    assert!(
        c.graphs()
            .delete_projection("g", "people")
            .await
            .unwrap()
            .deleted
    );
    assert_eq!(
        c.graphs()
            .projection_versions("g", "people")
            .await
            .unwrap()
            .versions
            .len(),
        1
    );
    let resolved = c
        .graphs()
        .resolve_projection("g", "people", Some(1), Some(2))
        .await
        .unwrap();
    assert_eq!(resolved.digest, "abc");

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
    let path = c
        .graphs()
        .paths("g", &GraphPath::new("n1", "n2").revision(2))
        .await
        .unwrap();
    assert!(!path.found);
    assert_eq!(path.reason.as_deref(), Some("unreachable"));
    let pr = c
        .graphs()
        .pagerank("g", &GraphPageRank::new(["n1"]).revision(2))
        .await
        .unwrap();
    assert!(pr.converged);

    let _c_ref: &Client = &c;
}

#[tokio::test]
async fn community_runs_levels_members_and_evolution_routes() {
    let run = json!({
        "id": "run-1",
        "graph": "g",
        "run_key": "k1",
        "revision": 4,
        "projection": "social",
        "projection_version": 2,
        "parameters": {"resolution": 1.0},
        "seed": 42,
        "node_count": 3,
        "edge_count": 2,
        "level_count": 1,
        "capped": false,
        "created_at": "2026-11-27T10:00:00Z"
    });
    let mut detail = run.clone();
    detail["cached"] = json!(false);
    detail["levels"] = json!([{"level": 0, "community_count": 2, "modularity": 0.41}]);
    let side = |id: &str| json!({"run_id": id, "revision": 4, "level": 0, "community_count": 2, "node_count": 3});
    let mock = Mock::start(vec![
        Reply::json(201, &detail),
        Reply::json(200, &json!({"graph": "g", "runs": [run]})),
        Reply::json(200, &detail),
        Reply::json(
            200,
            &json!({"graph": "g", "run_id": "run-1", "revision": 4, "levels": [{
                "level": 0, "community_count": 2, "modularity": 0.41,
                "communities": [{"community_id": 0, "size": 2, "parent_community_id": 0}, {"community_id": 1, "size": 1}]
            }]}),
        ),
        Reply::json(
            200,
            &json!({"graph": "g", "run_id": "run-1", "revision": 4, "level": 0,
                "members": [{"level": 0, "node_id": "n1", "community_id": 1}]}),
        ),
        Reply::json(
            200,
            &json!({
                "graph": "g", "from": side("run-1"), "to": side("run-2"),
                "shared_node_count": 3, "added_nodes": ["n4"], "removed_nodes": [],
                "overlaps": [{"from_community": 0, "to_community": 0, "shared_nodes": 2, "from_size": 2, "to_size": 3, "jaccard": 0.66}],
                "events": [{"kind": "split", "from_communities": [0], "to_communities": [0, 1], "shared_nodes": 2, "jaccard": 0.5}]
            }),
        ),
        Reply::json(200, &json!({"graph": "g", "id": "run-1", "cancelled": false})),
        Reply::json(200, &json!({"graph": "g", "id": "run-1", "deleted": true})),
    ])
    .await;
    let c = client(&mock);
    let g = c.graphs();

    let created = g
        .create_community_run(
            "g",
            &CommunityRun::new()
                .projection("social")
                .resolution(1.0)
                .seed(42),
        )
        .await
        .unwrap();
    assert_eq!(created.cached, Some(false));
    assert_eq!(created.levels[0].community_count, 2);
    let listed = g.list_community_runs("g", Some(10), Some(5)).await.unwrap();
    assert_eq!(listed.runs[0].projection.as_deref(), Some("social"));
    assert!(listed.runs[0].levels.is_empty());
    assert_eq!(g.get_community_run("g", "run-1").await.unwrap().id, "run-1");
    let levels = g.community_run_levels("g", "run-1").await.unwrap();
    assert_eq!(levels.levels[0].communities[1].parent_community_id, None);
    let members = g
        .community_run_members(
            "g",
            "run-1",
            &CommunityMemberQuery::new()
                .level(0)
                .community(1)
                .node_id("n1")
                .limit(50)
                .offset(0),
        )
        .await
        .unwrap();
    assert_eq!(members.members[0].node_id, "n1");
    let evo = g
        .community_evolution(
            "g",
            &CommunityEvolution::new("run-1", "run-2")
                .from_level(0)
                .to_level(0),
        )
        .await
        .unwrap();
    assert_eq!(evo.events[0].kind, CommunityEventKind::Split);
    assert_eq!(evo.added_nodes, ["n4"]);
    assert!(
        !g.cancel_community_run("g", "run-1")
            .await
            .unwrap()
            .cancelled
    );
    assert!(g.delete_community_run("g", "run-1").await.unwrap().deleted);

    let seen = mock.seen();
    let line = |i: usize| format!("{} {}", seen[i].method, seen[i].path);
    assert_eq!(line(0), "POST /v1/graphs/g/communities/runs");
    assert_eq!(
        seen[0].json(),
        json!({"projection": "social", "resolution": 1.0, "seed": 42})
    );
    assert_eq!(line(1), "GET /v1/graphs/g/communities/runs");
    assert_eq!(seen[1].query, "limit=10&offset=5");
    assert_eq!(line(2), "GET /v1/graphs/g/communities/runs/run-1");
    assert_eq!(line(3), "GET /v1/graphs/g/communities/runs/run-1/levels");
    assert_eq!(line(4), "GET /v1/graphs/g/communities/runs/run-1/members");
    assert_eq!(
        seen[4].query,
        "level=0&community=1&node_id=n1&limit=50&offset=0"
    );
    assert_eq!(line(5), "GET /v1/graphs/g/communities/evolution");
    assert_eq!(seen[5].query, "from=run-1&to=run-2&from_level=0&to_level=0");
    assert_eq!(line(6), "POST /v1/graphs/g/communities/runs/run-1/cancel");
    assert_eq!(line(7), "DELETE /v1/graphs/g/communities/runs/run-1");
}
