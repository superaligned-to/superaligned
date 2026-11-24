//! Tests against a real BFM server started on a schema of its own in a PostgreSQL database.
//!
//! Run with `BFM_LIVE_BIN=/path/to/bfm BFM_LIVE_DATABASE_URL=postgres://... cargo test --test live -- --ignored`.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use bfm::{
    AttributesPatch, Client, ErrorKind, Feedback, Item, Kind, Link, LinkKind, MemoryQuery, Recall,
    RecallQuery, Search, Source, Verdict, Write,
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
    let dir = std::env::temp_dir().join(format!("bfm-live-{}", std::process::id()));
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("create the home dir");
    let (port, aclp) = (free_port().await, free_port().await);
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
