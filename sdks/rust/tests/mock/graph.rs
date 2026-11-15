use bfm::Client;
use serde_json::json;

use crate::support::{Mock, Reply};

#[tokio::test]
async fn reading_the_graph_decodes_nodes_and_edges() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "namespace": "team",
            "namespaces": ["team"],
            "version": "0f3a",
            "asOf": "2026-11-01T00:00:00Z",
            "nodes": [
                {"id": "entity:project:orbit", "kind": "entity", "subtype": "project", "importance": 1.0, "namespace": "team"},
                {"id": "m1", "kind": "memory", "importance": 0.8, "namespace": "team", "content": "Orbit uses PostgreSQL.", "category": "decision", "created": "2026-10-30T10:00:00Z"}
            ],
            "edges": [
                {"from": "m1", "to": "entity:project:orbit", "kind": "about", "weight": 1.0, "confidence": 1.0}
            ]
        }),
    )])
    .await;
    let c = Client::builder(&mock.url)
        .namespace("team")
        .build()
        .unwrap();
    let g = c.graph(Some("2026-11-01T00:00:00Z")).await.unwrap();
    assert_eq!(g.version, "0f3a");
    assert_eq!(g.as_of.as_deref(), Some("2026-11-01T00:00:00Z"));
    assert_eq!(g.nodes[0].subtype.as_deref(), Some("project"));
    assert_eq!(
        g.nodes[1].content.as_deref(),
        Some("Orbit uses PostgreSQL.")
    );
    assert_eq!(g.edges[0].kind, "about");
    let seen = mock.only();
    assert_eq!(seen.path, "/v1/graph");
    assert_eq!(
        seen.query_pairs(),
        vec![
            ("namespace".to_owned(), "team".to_owned()),
            ("asOf".to_owned(), "2026-11-01T00:00:00Z".to_owned())
        ]
    );
}
