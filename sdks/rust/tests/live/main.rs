//! Tests against a real BFM server started on a schema of its own in a PostgreSQL database.
//!
//! Run with `BFM_LIVE_BIN=/path/to/bfm BFM_LIVE_DATABASE_URL=postgres://... cargo test --test live -- --ignored`.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use bfm::{
    BatchAddEdge, BatchAddNode, BatchOp, BatchOpResult, BatchWrite, Client, CreateGraph,
    EdgeListQuery, ErrorKind, GraphOntologyInit, GraphPageRank, GraphPath, GraphTraverse,
    GraphView, HybridSearch, LexicalSearch, Link, LinkKind, MutateBatch, NodeListQuery, NodeQuery,
    OntologyDocument, ProjectionDefinition, PutVector, Recall, Source, TemporalConstraint,
    VectorSearch, VectorSpace,
};
use serde_json::json;
use tokio::process::{Child, Command};

struct Server {
    url: String,
    dir: PathBuf,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn free_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a free port");
    listener.local_addr().expect("local addr").port()
}

async fn start() -> Server {
    let bin = std::env::var("BFM_LIVE_BIN")
        .unwrap_or_else(|_| panic!("set BFM_LIVE_BIN to a bfm binary"));
    let db = std::env::var("BFM_LIVE_DATABASE_URL")
        .unwrap_or_else(|_| panic!("set BFM_LIVE_DATABASE_URL to a PostgreSQL database"));
    let sep = if db.contains('?') { '&' } else { '?' };
    let port = free_port().await;
    let dir = std::env::temp_dir().join(format!("bfm-live-{}-{port}", std::process::id()));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("create the home dir");
    let cfg = dir.join("bfm.toml");
    std::fs::write(
        &cfg,
        format!(
            "data_dir = \"{}\"\ndatabase_url = \"{db}{sep}schema=live_rust_{}_{port}\"\nembedding_driver = \"none\"\nlisten_address = \"127.0.0.1\"\nlisten_port = {port}\n",
            dir.join("data").display(),
            std::process::id()
        ),
    )
    .expect("write the config");
    std::fs::set_permissions(&cfg, std::fs::Permissions::from_mode(0o600))
        .expect("chmod the config");
    let child = Command::new(bin)
        .arg("serve")
        .arg("--config")
        .arg(&cfg)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("start the server");
    let server = Server {
        url: format!("http://127.0.0.1:{port}"),
        dir,
        child,
    };
    let client = Client::builder(&server.url).build().expect("client");
    for _ in 0..150 {
        if client.health().await.is_ok_and(|h| h.ok) {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("the server did not become healthy");
}

#[tokio::test]
#[ignore = "needs BFM_LIVE_BIN and BFM_LIVE_DATABASE_URL"]
async fn write_then_recall_against_a_real_server() {
    let server = start().await;
    let client = Client::builder(&server.url).build().unwrap();

    let health = client.health().await.unwrap();
    assert!(health.ok);

    let write = |content: &str| {
        MutateBatch::new([BatchOp::write(
            BatchWrite::new(content, "decision").entity_ref("project-db"),
        )])
    };
    let written = client
        .graphs()
        .mutate(
            "default",
            &write("Use PostgreSQL for the project datastore.").idempotency_key("k1"),
        )
        .await
        .unwrap();
    assert!(!written.idempotent_replay);
    let id = match &written.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };
    assert!(id.starts_with("mem-"), "{id}");

    let again = client
        .graphs()
        .mutate(
            "default",
            &write("Use PostgreSQL for the project datastore.").idempotency_key("k1"),
        )
        .await
        .unwrap();
    assert!(again.idempotent_replay);

    let recall = client
        .recalls()
        .run(
            &Recall::new("Which datastore do we use?")
                .with_memories(true)
                .trace(true),
        )
        .await
        .unwrap();
    let packed = recall.memories.clone().unwrap_or_default();
    assert!(
        packed
            .iter()
            .any(|m| m.id == id && m.content.contains("PostgreSQL")),
        "recall did not return the memory: {recall:?}"
    );
    assert!(recall.context.contains("PostgreSQL"));
    assert!(recall.included_memories.iter().any(|m| m.id == id));
    assert!(recall.trace.is_some());

    let missing = client
        .graphs()
        .get_node(
            "default",
            "mem-000000000000000000000000",
            &GraphView::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);

    let linked = client
        .graphs()
        .mutate(
            "default",
            &MutateBatch::new([BatchOp::write(
                BatchWrite::new("PostgreSQL was chosen for its JSON support.", "fact")
                    .source(
                        Source::new()
                            .kind("doc")
                            .id("adr-7")
                            .quote("jsonb settled it"),
                    )
                    .link(Link::new(LinkKind::Supports, &id).weight(0.5)),
            )]),
        )
        .await
        .unwrap();
    let linked = match &linked.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    let edges = client
        .graphs()
        .list_edges("default", &EdgeListQuery::new().from(&linked))
        .await
        .unwrap();
    assert!(
        edges
            .edges
            .iter()
            .any(|e| e.to == id && e.kind == "supports")
    );
}

#[tokio::test]
#[ignore = "needs BFM_LIVE_BIN and BFM_LIVE_DATABASE_URL"]
async fn graph_api_routes_work_against_a_real_server() {
    let server = start().await;
    let client = Client::builder(&server.url).build().unwrap();
    let graphs = client.graphs();

    // 1. Ontology graph + import/export.
    let onto = graphs
        .create(&CreateGraph::new("onto_live").ontology(GraphOntologyInit::Metamodel))
        .await
        .unwrap();
    assert_eq!(onto.name, "onto_live");
    assert_eq!(onto.ontology.mode, "metamodel");

    let doc = OntologyDocument {
        name: Some("onto_live".to_owned()),
        node_types: vec![json!({
            "name": "person",
            "properties": [{"name": "name", "value_type": "string", "required": true}]
        })],
        edge_types: vec![json!({
            "name": "knows",
            "domain": ["person"],
            "range": ["person"]
        })],
        extra: Default::default(),
    };
    let imported = graphs.import_ontology("onto_live", &doc).await.unwrap();
    assert_eq!(imported.node_types, 1);
    assert_eq!(imported.edge_types, 1);

    let exported = graphs.export_ontology("onto_live", None).await.unwrap();
    assert!(exported.node_types.iter().any(|t| t["name"] == "person"));

    // 2. Data graph pinned to ontology + catalog inspection.
    let data = graphs
        .create(
            &CreateGraph::new("data_live").ontology(GraphOntologyInit::Pinned {
                graph: "onto_live".to_owned(),
                revision: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(data.ontology.mode, "pinned");
    assert!(
        graphs
            .list()
            .await
            .unwrap()
            .graphs
            .iter()
            .any(|g| g.name == "data_live")
    );
    assert_eq!(graphs.get("data_live").await.unwrap().name, "data_live");

    // 3. Batch mutate + on-behalf-of attribution + revision history.
    let delegated = client.with_on_behalf_of("tok-origin-rs").unwrap();
    let batch1 = delegated
        .graphs()
        .mutate(
            "data_live",
            &MutateBatch::new([
                BatchOp::add_node(
                    BatchAddNode::new("person")
                        .ref_id("a")
                        .property("name", json!("Ada"))
                        .valid_at("2026-01-01T00:00:00Z"),
                ),
                BatchOp::add_node(
                    BatchAddNode::new("person")
                        .ref_id("b")
                        .property("name", json!("Grace"))
                        .valid_at("2026-01-01T00:00:00Z"),
                ),
                BatchOp::add_edge(BatchAddEdge::new("knows", "a", "b")),
            ])
            .idempotency_key("live-batch-1"),
        )
        .await
        .unwrap();
    assert!(!batch1.idempotent_replay);
    let rev1 = u64::try_from(batch1.revision).unwrap();
    let node_a = match &batch1.results[0] {
        BatchOpResult::NodeAdded { id, .. } => id.clone(),
        other => panic!("expected NodeAdded, got {other:?}"),
    };
    let node_b = match &batch1.results[1] {
        BatchOpResult::NodeAdded { id, .. } => id.clone(),
        other => panic!("expected NodeAdded, got {other:?}"),
    };
    let edge_ab = match &batch1.results[2] {
        BatchOpResult::EdgeAdded { id } => id.clone(),
        other => panic!("expected EdgeAdded, got {other:?}"),
    };

    let fetched_a = graphs
        .get_node("data_live", &node_a, &GraphView::new().revision(rev1))
        .await
        .unwrap();
    assert_eq!(
        fetched_a.provenance["actor"]["onBehalfOf"]["token"],
        json!("tok-origin-rs")
    );
    assert_eq!(
        graphs
            .list_nodes(
                "data_live",
                &NodeListQuery::new().node_type("person").revision(rev1)
            )
            .await
            .unwrap()
            .nodes
            .len(),
        2
    );
    assert_eq!(
        graphs
            .list_edges(
                "data_live",
                &EdgeListQuery::new()
                    .edge_type("knows")
                    .from(&node_a)
                    .to(&node_b)
            )
            .await
            .unwrap()
            .edges
            .len(),
        1
    );
    assert_eq!(
        graphs
            .get_edge("data_live", &edge_ab, &GraphView::new())
            .await
            .unwrap()
            .id,
        edge_ab
    );

    // 4. Vectors, lexical, hybrid, structured query.
    let pv = graphs
        .put_vector(
            "data_live",
            &node_a,
            &PutVector::new(VectorSpace::new("v1").dimensions(3), vec![1.0, 0.0, 0.0]),
        )
        .await
        .unwrap();
    assert_eq!(pv.dimensions, 3);
    assert_eq!(
        graphs
            .search_vectors(
                "data_live",
                &VectorSearch::vector("v1", vec![1.0, 0.0, 0.0]).limit(5)
            )
            .await
            .unwrap()
            .hits[0]
            .id,
        node_a
    );
    assert_eq!(
        graphs
            .search_lexical("data_live", &LexicalSearch::new("Ada").limit(5))
            .await
            .unwrap()
            .hits[0]
            .id,
        node_a
    );
    assert_eq!(
        graphs
            .search_hybrid(
                "data_live",
                &HybridSearch::new("Ada")
                    .vector("v1", vec![1.0, 0.0, 0.0])
                    .limit(5)
            )
            .await
            .unwrap()
            .hits[0]
            .id,
        node_a
    );
    assert_eq!(
        graphs
            .query(
                "data_live",
                &NodeQuery::new()
                    .node_type("person")
                    .filter("name", json!("Ada"))
            )
            .await
            .unwrap()
            .nodes[0]
            .id,
        node_a
    );

    // 5. Projections.
    let proj = graphs
        .put_projection(
            "data_live",
            "people",
            &ProjectionDefinition::new(["person"])
                .edge_type("knows", 1.5)
                .temporal(TemporalConstraint::Any),
        )
        .await
        .unwrap();
    assert_eq!(proj.version, 1);
    assert_eq!(
        graphs
            .list_projections("data_live")
            .await
            .unwrap()
            .projections
            .len(),
        1
    );
    assert_eq!(
        graphs
            .get_projection("data_live", "people", Some(1))
            .await
            .unwrap()
            .name,
        "people"
    );
    assert_eq!(
        graphs
            .projection_versions("data_live", "people")
            .await
            .unwrap()
            .versions
            .len(),
        1
    );
    let resolved = graphs
        .resolve_projection("data_live", "people", Some(1), Some(rev1))
        .await
        .unwrap();
    assert_eq!(resolved.nodes.len(), 2);
    assert!(
        graphs
            .delete_projection("data_live", "people")
            .await
            .unwrap()
            .deleted
    );

    // 6. Memory write.
    let mem_batch = graphs
        .mutate(
            "data_live",
            &MutateBatch::new([BatchOp::write(
                BatchWrite::new("Ada built the analytical engine.", "fact")
                    .session_key("sess-live")
                    .entity_ref("ada")
                    .source(
                        Source::new()
                            .id("obs-live-1")
                            .observed_at("2026-06-01T00:00:00.000Z"),
                    ),
            )]),
        )
        .await
        .unwrap();
    let mem_id = match &mem_batch.results[0] {
        BatchOpResult::Written { id, .. } => id.clone(),
        other => panic!("expected Written, got {other:?}"),
    };

    assert!(!mem_id.is_empty());

    // 7. Traverse, paths, pagerank (including as_of).
    let trav = graphs
        .traverse(
            "data_live",
            &GraphTraverse::new([node_a.as_str()])
                .edge_types(["knows"])
                .as_of("2026-06-01T00:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(trav.hits.len(), 2);

    let path = graphs
        .paths(
            "data_live",
            &GraphPath::new(&node_a, &node_b).revision(rev1),
        )
        .await
        .unwrap();
    assert!(path.found);
    assert_eq!(path.path.unwrap().hops, 1);

    let pr = graphs
        .pagerank(
            "data_live",
            &GraphPageRank::new([node_a.as_str()]).revision(rev1),
        )
        .await
        .unwrap();
    assert!(!pr.scores.is_empty());

    // 8. Erase node + delete graphs.
    assert!(
        graphs
            .erase_node("data_live", &node_a)
            .await
            .unwrap()
            .erased
    );
    assert!(graphs.delete("data_live").await.unwrap().deleted);
    assert!(graphs.delete("onto_live").await.unwrap().deleted);
}
