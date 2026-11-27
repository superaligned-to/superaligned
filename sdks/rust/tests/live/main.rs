//! Tests against a real BFM server started on a schema of its own in a PostgreSQL database.
//!
//! Run with `BFM_LIVE_BIN=/path/to/bfm BFM_LIVE_DATABASE_URL=postgres://... cargo test --test live -- --ignored`.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use bfm::{
    AliasEntryInput, AliasVerdict, AttributesPatch, BatchAddEdge, BatchAddNode, BatchOp,
    BatchOpResult, BatchWrite, Client, CreateGraph, EdgeListQuery, ErrorKind, Feedback,
    GraphOntologyInit, GraphPageRank, GraphPath, GraphTraverse, GraphView, HybridSearch, Item,
    Kind, LexicalSearch, Link, LinkKind, MemoryQuery, MutateBatch, NodeListQuery, NodeQuery,
    OntologyDocument, OntologyImport, ProjectionDefinition, ProvenanceSearch, PutVector, Recall,
    RecallQuery, RecordSourceTurn, Search, Source, SourceTurnQuery, TemporalConstraint,
    VectorSearch, VectorSpace, Verdict, Write,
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
    let (port, aclp) = (free_port().await, free_port().await);
    let dir = std::env::temp_dir().join(format!("bfm-live-{}-{port}", std::process::id()));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("create the home dir");
    let cfg = dir.join("bfm.toml");
    std::fs::write(
        &cfg,
        format!(
            "data_dir = \"{}\"\nstorage_driver = \"postgres\"\ndatabase_url = \"{db}{sep}schema=live_rust_{}_{port}\"\nembedding_driver = \"none\"\nlisten_address = \"127.0.0.1\"\nlisten_port = {port}\naclp_listen_port = {aclp}\n",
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

    let written = client
        .memories()
        .write(
            &Write::new("Use PostgreSQL for the project datastore.", "decision")
                .entity_ref("project-db")
                .idempotency_key("k1"),
        )
        .await
        .unwrap();
    let id = written.id.clone().unwrap();
    assert!(id.starts_with("mem-"), "{id}");
    assert!(!written.duplicate);

    let again = client
        .memories()
        .write(
            &Write::new("Use PostgreSQL for the project datastore.", "decision")
                .entity_ref("project-db")
                .idempotency_key("k1"),
        )
        .await
        .unwrap();
    assert!(again.duplicate);

    let repeat = client
        .memories()
        .write(
            &Write::new("Use PostgreSQL for the project datastore.", "decision")
                .entity_ref("project-db"),
        )
        .await
        .unwrap();
    assert!(repeat.duplicate);
    assert_eq!(repeat.id, written.id);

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

    let listed = client
        .memories()
        .list(&MemoryQuery::new().limit(10))
        .await
        .unwrap();
    assert!(listed.items.iter().any(|m| m.id == id));

    let found = client
        .memories()
        .search(&Search::new("PostgreSQL").limit(5))
        .await
        .unwrap();
    assert!(found.items.iter().any(|m| m.id == id), "{found:?}");

    let file = client.memories().get(&id).await.unwrap();
    assert!(file.content.contains("PostgreSQL"));

    let past = client
        .recalls()
        .list(&RecallQuery::new().limit(5).summary())
        .await
        .unwrap();
    assert!(
        past.items
            .iter()
            .any(|r| r.prompt == "Which datastore do we use?")
    );

    let feedback = client
        .recalls()
        .feedback(&Feedback::new([id.clone()], Verdict::Used))
        .await
        .unwrap();
    assert_eq!(feedback.accepted, vec![id.clone()]);

    let queued = client
        .ingest()
        .send_batch(&[
            Item::new("live-test", Kind::Event, json!({"text": "live test ran"}))
                .external_id("e-1"),
            Item::new("live-test", Kind::Event, json!({"text": "live test ran"}))
                .external_id("e-1"),
        ])
        .await
        .unwrap();
    assert_eq!(queued.results.len(), 2);

    let missing = client
        .memories()
        .get("mem-000000000000000000000000")
        .await
        .unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);

    let linked = client
        .memories()
        .write(
            &Write::new("PostgreSQL was chosen for its JSON support.", "fact")
                .source(
                    Source::new()
                        .kind("doc")
                        .id("adr-7")
                        .quote("jsonb settled it"),
                )
                .link(Link::new(LinkKind::Supports, &id).weight(0.5)),
        )
        .await
        .unwrap()
        .id
        .unwrap();
    let patched = client
        .memories()
        .update(&linked, &AttributesPatch::new().set("owner", "platform"))
        .await
        .unwrap();
    assert_eq!(
        patched.frontmatter.structured_attributes.get("owner"),
        Some(&json!("platform"))
    );
    assert_eq!(
        patched.frontmatter.sources[0].quote.as_deref(),
        Some("jsonb settled it")
    );
    assert_eq!(patched.frontmatter.links[0].target_id, id);
    assert_eq!(patched.frontmatter.attribute_edits.len(), 1);
    let back = [Link::new(LinkKind::Elaborates, &linked)];
    let cycle = client.memories().link(&id, &back).await.unwrap();
    assert_eq!(cycle.frontmatter.links.len(), 1);
    assert_eq!(cycle.frontmatter.links[0].target_id, linked);
    let again = client.memories().link(&id, &back).await.unwrap();
    assert_eq!(again.frontmatter.links, cycle.frontmatter.links);

    let graph = client.graph_with_attributes(None).await.unwrap();
    let node = graph.nodes.iter().find(|n| n.id == linked).unwrap();
    assert_eq!(
        node.structured_attributes.get("owner"),
        Some(&json!("platform"))
    );
    assert!(graph.edges.iter().any(|e| e.from == linked
        && e.to == id
        && e.kind == "supports"
        && (e.weight - 0.5).abs() < f64::EPSILON));

    assert!(client.memories().forget(&id).await.unwrap());
}

#[tokio::test]
#[ignore = "needs BFM_LIVE_BIN and BFM_LIVE_DATABASE_URL"]
async fn graph_api_routes_work_against_a_real_server() {
    let server = start().await;
    let client = Client::builder(&server.url).build().unwrap();
    let graphs = client.graphs();

    // 1. Ontology graph + import/export (JSON & TOML).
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
    let imported = graphs
        .import_ontology("onto_live", &OntologyImport::document(doc))
        .await
        .unwrap();
    assert_eq!(imported.node_types, 1);
    assert_eq!(imported.edge_types, 1);

    let exported = graphs.export_ontology("onto_live", None).await.unwrap();
    assert!(exported.node_types.iter().any(|t| t["name"] == "person"));
    let exported_toml = graphs
        .export_ontology_toml("onto_live", None)
        .await
        .unwrap();
    assert!(exported_toml.contains("person"));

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

    // 6. Memory write + aliases + source turns + recurrence + corrections + snapshot.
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

    let committed = graphs
        .commit_aliases(
            "data_live",
            &[AliasEntryInput::new("lovelace", "ada", AliasVerdict::Same)],
        )
        .await
        .unwrap();
    assert_eq!(committed.committed, 1);
    assert_eq!(
        graphs
            .list_aliases("data_live")
            .await
            .unwrap()
            .entries
            .len(),
        1
    );

    let turn_res = graphs
        .record_source_turn(
            "data_live",
            &RecordSourceTurn::with_observation_id(
                "obs-live-1",
                "sess-live",
                "user",
                "Ada built the analytical engine.",
            ),
        )
        .await
        .unwrap();
    assert!(turn_res.stored);
    let turn_id = turn_res.turn.unwrap().id;
    assert_eq!(
        graphs
            .list_source_turns("data_live", &SourceTurnQuery::new().ids([turn_id.clone()]))
            .await
            .unwrap()
            .turns
            .len(),
        1
    );
    assert_eq!(
        graphs
            .get_source_turn("data_live", &turn_id)
            .await
            .unwrap()
            .id,
        turn_id
    );

    let bumped = graphs
        .bump_recurrence("data_live", &mem_id, None)
        .await
        .unwrap();
    assert_eq!(bumped.recurrence.count, 1);

    let cands = graphs
        .correction_candidates(
            "data_live",
            &ProvenanceSearch::new("analytical engine").sessions(["sess-live"]),
        )
        .await
        .unwrap();
    assert!(!cands.candidates.is_empty());

    let snap = graphs.extraction_snapshot("data_live", None).await.unwrap();
    assert!(!snap.corpus.is_empty());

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
