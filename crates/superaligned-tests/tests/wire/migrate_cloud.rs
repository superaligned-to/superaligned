#![recursion_limit = "256"]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use superaligned_cli::dispatch::main_fn;
use superaligned_cli::sys::Sys;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::store::testing::{database_url, drop_schema, url_in};
use superaligned_migrate::{
    EndpointConfig, MigrateError, MigrateEvent, MigrateOptions, RetryPolicy, cloud_graph_alias,
    default_checkpoint_dir, execute, load_checkpoint, plan, resume, save_checkpoint,
};
use superaligned_tests::http_bridge::{exchange, parse, wire};
use superaligned_tests::temp_dir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

struct SchemaGuard {
    schema: String,
}

impl Drop for SchemaGuard {
    fn drop(&mut self) {
        let schema = self.schema.clone();
        let url = database_url();
        tokio::spawn(async move {
            drop_schema(&url, &schema).await;
        });
    }
}

static SCHEMA_SEQ: AtomicUsize = AtomicUsize::new(1);

async fn start_engine(tag: &str) -> (Booted, SchemaGuard) {
    let seq = SCHEMA_SEQ.fetch_add(1, Ordering::SeqCst);
    let pid = std::process::id() % 10_000;
    let prefix: String = tag
        .chars()
        .filter(char::is_ascii_lowercase)
        .take(3)
        .collect();
    let schema = format!("{prefix}_{pid}_{seq}");
    let mut extra = json!({});
    extra["database_url"] = Value::String(url_in(&schema));
    extra["listen_address"] = json!("127.0.0.1");
    let cfg = parse_config(&extra, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, SchemaGuard { schema })
}

async fn http_req(port: u16, method: &str, target: &str, body: Option<&Value>) -> (u16, Value) {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    let mut spec = json!({"method": method, "target": target});
    if let Some(b) = body {
        headers.push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    spec["headers"] = Value::Array(headers);
    let parsed = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let val = serde_json::from_str(&parsed.body).unwrap_or(Value::Null);
    (parsed.status, val)
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn make_sys(home_dir: &Path) -> Sys {
    let home = home_dir.to_string_lossy().into_owned();
    Sys {
        cwd: home.clone(),
        home,
        env: Env::new(),
    }
}

async fn read_http_request(sock: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..split]);
            let content_len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if buf.len() >= split + 4 + content_len {
                break;
            }
        }
    }
    (!buf.is_empty()).then_some(buf)
}

async fn forward_to_backend(port: u16, raw_req: &[u8]) -> Vec<u8> {
    let Some(split) = raw_req.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Vec::new();
    };
    let head = String::from_utf8_lossy(&raw_req[..split]);
    let body = &raw_req[split + 4..];
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut rebuilt = format!("{first}\r\n");
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("host:") || lower.starts_with("connection:") {
            continue;
        }
        rebuilt.push_str(line);
        rebuilt.push_str("\r\n");
    }
    rebuilt.push_str(&format!("Host: 127.0.0.1:{port}\r\n"));
    rebuilt.push_str("Connection: close\r\n\r\n");
    let mut out = rebuilt.into_bytes();
    out.extend_from_slice(body);
    exchange(port, out).await
}

struct ProxyServer {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn spawn_proxy<F>(backend_port: u16, intercept: F) -> ProxyServer
where
    F: Fn(&str) -> Option<(u16, Vec<(String, String)>, String)> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let port = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("{e}"))
        .port();
    let intercept = Arc::new(intercept);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let intercept = Arc::clone(&intercept);
            tokio::spawn(async move {
                let Some(raw) = read_http_request(&mut sock).await else {
                    return;
                };
                let text = String::from_utf8_lossy(&raw).into_owned();
                if let Some((status, extra_headers, body)) = intercept(&text) {
                    let mut resp =
                        format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n");
                    for (k, v) in extra_headers {
                        resp.push_str(&format!("{k}: {v}\r\n"));
                    }
                    resp.push_str(&format!(
                        "content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    ));
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                    return;
                }
                let upstream = forward_to_backend(backend_port, &raw).await;
                let _ = sock.write_all(&upstream).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    ProxyServer {
        url: format!("http://127.0.0.1:{port}"),
        task,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_cloud_full_lossless_dry_run_and_idempotent() {
    let (local, _local_dir) = start_engine("mig-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-dst-").await;
    let lp = local.port();
    let cp = cloud.port();
    let local_url = format!("http://127.0.0.1:{lp}");
    let cloud_url = format!("http://127.0.0.1:{cp}");

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "team_ont", "ontology": "metamodel"})),
    )
    .await;
    assert_eq!(st, 201, "create custom ontology: {body}");

    let custom_ont_doc = json!({
        "name": "team_ont",
        "node_types": [
            { "name": "fact", "is_memory": true },
            { "name": "decision", "is_memory": true },
            {
                "name": "service_component",
                "is_memory": false,
                "properties": [
                    { "name": "name", "value_type": "string", "required": true },
                    { "name": "tier", "value_type": "string", "required": false }
                ]
            }
        ],
        "edge_types": [
            { "name": "owned_by", "domain": ["fact", "decision"], "range": ["service_component"] }
        ]
    });
    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/team_ont/ontology/import",
        Some(&custom_ont_doc),
    )
    .await;
    assert_eq!(st, 200, "import custom ontology: {body}");

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "work_notes", "ontology": "team_ont"})),
    )
    .await;
    assert_eq!(st, 201, "create work_notes: {body}");

    let proj_graph = "project_550e8400_e29b_41d4_a716_446655440000";
    assert_eq!(cloud_graph_alias(proj_graph), "default");
    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": proj_graph, "ontology": "default"})),
    )
    .await;
    assert_eq!(st, 201, "create project graph: {body}");

    let default_seed = json!({
        "session_key": "seed-mig",
        "agent": "claude-code",
        "operations": [
            {
                "op": "add_node",
                "ref_id": "ent_alice",
                "type": "person",
                "properties": { "name": "Alice Chen", "role": "staff" },
                "provenance": { "agent": "cursor" }
            },
            {
                "op": "write",
                "ref_id": "mem_guard",
                "content": "Always take a database snapshot before schema migrations.",
                "category": "principle",
                "entity_ref": "person:alice chen",
                "workspace": "atlas",
                "scope": "workspace",
                "origin": "explicit",
                "status": "active",
                "confidence": 0.95,
                "pinned": true,
                "tags": ["db", "safety"],
                "valid_at": "2025-12-01T00:00:00.000Z",
                "observed_at": "2025-12-01T01:00:00.000Z",
                "recorded_at": "2025-12-01T02:00:00.000Z",
                "updated_at": "2025-12-02T03:00:00.000Z",
                "structured_attributes": { "owner": "alice", "critical": true },
                "sources": [{
                    "kind": "pr",
                    "id": "PR-101",
                    "title": "DB migration checklist",
                    "observedAt": "2025-12-01T01:00:00.000Z"
                }],
                "properties": { "custom_region": "eu-central", "custom_rank": 9 }
            },
            {
                "op": "write",
                "ref_id": "mem_linked",
                "content": "Atlas uses Postgres 18 with streaming replication.",
                "category": "decision",
                "workspace": "atlas",
                "links": [{ "kind": "supports", "targetId": "$mem_guard", "weight": 0.9 }]
            },
            {
                "op": "write",
                "ref_id": "mem_candidate",
                "content": "Alice prefers concise PR summaries.",
                "category": "preference",
                "origin": "inferred",
                "status": "candidate",
                "corroborations": ["sess-c1"]
            },
            {
                "op": "write",
                "ref_id": "mem_dormant",
                "content": "Old staging cluster lived in us-east-1.",
                "category": "fact",
                "status": "dormant",
                "valid_at": "2025-01-01T00:00:00.000Z",
                "invalid_at": "2025-06-01T00:00:00.000Z"
            },
            {
                "op": "add_node",
                "ref_id": "pb_staging",
                "type": "playbook",
                "properties": {
                    "name": "Deploy Staging",
                    "intent": "Ship staging build",
                    "workspace": "atlas",
                    "lifecycle": "active"
                }
            },
            {
                "op": "add_node",
                "ref_id": "pb_staging_step1",
                "type": "step",
                "properties": {
                    "title": "Run tests",
                    "action": "cargo test",
                    "order": 1
                }
            },
            {
                "op": "add_node",
                "ref_id": "pb_staging_step2",
                "type": "step",
                "properties": {
                    "title": "Push staging",
                    "action": "deploy staging",
                    "order": 2
                }
            },
            {
                "op": "add_node",
                "ref_id": "pb_prod",
                "type": "playbook",
                "properties": {
                    "name": "Deploy Prod",
                    "intent": "Ship production build",
                    "workspace": "atlas",
                    "lifecycle": "active"
                }
            },
            {
                "op": "add_node",
                "ref_id": "pb_prod_step1",
                "type": "step",
                "properties": {
                    "title": "Run tests",
                    "action": "cargo test",
                    "order": 1
                }
            },
            {
                "op": "add_edge",
                "type": "starts_at",
                "from": "$pb_staging",
                "to": "$pb_staging_step1"
            },
            {
                "op": "add_edge",
                "type": "next",
                "from": "$pb_staging_step1",
                "to": "$pb_staging_step2"
            },
            {
                "op": "add_edge",
                "type": "starts_at",
                "from": "$pb_prod",
                "to": "$pb_prod_step1"
            },
            {
                "op": "add_edge",
                "type": "guarded_by",
                "from": "$pb_prod_step1",
                "to": "$mem_guard"
            },
            {
                "op": "add_edge",
                "type": "elaborates",
                "from": "$mem_linked",
                "to": "$mem_guard",
                "properties": { "note": "db topology" }
            }
        ]
    });
    let (st, body) = http_req(lp, "POST", "/v1/graphs/default/apply", Some(&default_seed)).await;
    assert_eq!(st, 200, "seed default: {body}");

    let work_seed = json!({
        "operations": [
            {
                "op": "add_node",
                "ref_id": "svc_auth",
                "type": "service_component",
                "properties": { "name": "Auth Gateway", "tier": "p0" }
            },
            {
                "op": "write",
                "ref_id": "m_auth",
                "content": "Auth Gateway enforces strict bearer validation.",
                "category": "fact"
            },
            {
                "op": "add_edge",
                "type": "owned_by",
                "from": "$m_auth",
                "to": "$svc_auth"
            }
        ]
    });
    let (st, body) = http_req(lp, "POST", "/v1/graphs/work_notes/apply", Some(&work_seed)).await;
    assert_eq!(st, 200, "seed work_notes: {body}");

    let proj_seed = json!({
        "operations": [{
            "op": "write",
            "content": "Project graph memory kept in the default cloud graph.",
            "category": "fact",
            "workspace": "proj-550e"
        }]
    });
    let (st, body) = http_req(
        lp,
        "POST",
        &format!("/v1/graphs/{proj_graph}/apply"),
        Some(&proj_seed),
    )
    .await;
    assert_eq!(st, 200, "seed project graph: {body}");

    let home_dir = temp_dir("mig-cli-home-");
    let sys = make_sys(home_dir.path());

    let dry_res = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--dry-run",
            "--include-candidates",
            "--include-history",
            "--json",
            "--local-url",
            &local_url,
            "--url",
            &cloud_url,
        ]),
        &sys,
    )
    .await;
    assert_eq!(dry_res.exit_code, 0, "dry-run failed: {:?}", dry_res.err);
    let dry_json: Value = serde_json::from_str(&dry_res.out.join("\n"))
        .unwrap_or_else(|e| panic!("invalid dry-run json: {e}\n{:?}", dry_res.out));
    assert_eq!(dry_json["dry_run"], json!(true));
    assert_eq!(dry_json["total_new_graphs"], json!(2));
    assert_eq!(dry_json["total_new_entities"], json!(7));
    assert_eq!(dry_json["total_new_memories"], json!(6));
    assert_eq!(dry_json["total_new_edges"], json!(6));

    let (st, cloud_graphs_before) = http_req(cp, "GET", "/v1/graphs", None).await;
    assert_eq!(st, 200);
    let before_names: Vec<&str> = cloud_graphs_before["graphs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g["name"].as_str())
        .collect();
    assert!(!before_names.contains(&"work_notes"), "{before_names:?}");

    let run_res = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--include-candidates",
            "--include-history",
            "--ndjson",
            "--local-url",
            &local_url,
            "--url",
            &cloud_url,
        ]),
        &sys,
    )
    .await;
    assert_eq!(run_res.exit_code, 0, "migrate failed: {:?}", run_res.err);
    let mut saw_plan = false;
    let mut saw_ont = false;
    let mut saw_verified = false;
    let mut saw_done = false;
    for line in &run_res.out {
        let ev: MigrateEvent = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid ndjson line {line:?}: {e}"));
        match ev {
            MigrateEvent::Plan { .. } => saw_plan = true,
            MigrateEvent::OntologySynced { imported: true, .. } => saw_ont = true,
            MigrateEvent::GraphVerified { .. } => saw_verified = true,
            MigrateEvent::Done { dry_run: false, .. } => saw_done = true,
            _ => {}
        }
    }
    assert!(saw_plan && saw_ont && saw_verified && saw_done);

    let (st, dst_default_nodes) =
        http_req(cp, "GET", "/v1/graphs/default/nodes?limit=1000", None).await;
    assert_eq!(st, 200);
    let dst_nodes = dst_default_nodes["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("nodes array"));

    let guard = dst_nodes
        .iter()
        .find(|n| {
            n["content"].as_str()
                == Some("Always take a database snapshot before schema migrations.")
        })
        .unwrap_or_else(|| panic!("guard memory missing on cloud"));
    assert_eq!(guard["type"], "principle");
    assert_eq!(guard["valid_at"], "2025-12-01T00:00:00.000Z");
    assert_eq!(guard["properties"]["pinned"], json!(true));
    assert_eq!(guard["properties"]["tags"], json!(["db", "safety"]));
    assert_eq!(guard["properties"]["custom_region"], json!("eu-central"));
    assert_eq!(guard["properties"]["custom_rank"], json!(9));
    assert_eq!(
        guard["properties"]["structuredAttributes"]["owner"],
        json!("alice")
    );
    assert_eq!(
        guard["properties"]["structuredAttributes"]["critical"],
        json!(true)
    );
    assert_eq!(
        guard["properties"]["observedAt"],
        json!("2025-12-01T01:00:00.000Z")
    );
    assert_eq!(
        guard["properties"]["recorded_at"],
        json!("2025-12-01T02:00:00.000Z")
    );
    assert_eq!(
        guard["properties"]["updated"],
        json!("2025-12-02T03:00:00.000Z")
    );

    let run_tests_steps: Vec<&Value> = dst_nodes
        .iter()
        .filter(|n| {
            n["type"].as_str() == Some("step")
                && n["properties"]["title"].as_str() == Some("Run tests")
        })
        .collect();
    assert_eq!(
        run_tests_steps.len(),
        2,
        "two playbooks with identical step titles must not collide: {run_tests_steps:?}"
    );
    assert_ne!(
        run_tests_steps[0]["properties"]["dedup_key"],
        run_tests_steps[1]["properties"]["dedup_key"]
    );

    let (st, dst_work_nodes) =
        http_req(cp, "GET", "/v1/graphs/work_notes/nodes?limit=1000", None).await;
    assert_eq!(st, 200, "{dst_work_nodes}");
    let work_nodes = dst_work_nodes["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("work nodes"));
    assert!(work_nodes.iter().any(|n| {
        n["type"].as_str() == Some("service_component")
            && n["properties"]["name"].as_str() == Some("Auth Gateway")
    }));

    assert!(
        dst_nodes.iter().any(|n| {
            n["content"].as_str() == Some("Project graph memory kept in the default cloud graph.")
        }),
        "project memory missing in default"
    );

    let second_dry = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--dry-run",
            "--include-candidates",
            "--include-history",
            "--json",
            "--local-url",
            &local_url,
            "--url",
            &cloud_url,
        ]),
        &sys,
    )
    .await;
    assert_eq!(second_dry.exit_code, 0, "{:?}", second_dry.err);
    let second_dry_json: Value =
        serde_json::from_str(&second_dry.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(second_dry_json["total_new_graphs"], json!(0));
    assert_eq!(second_dry_json["total_new_entities"], json!(0));
    assert_eq!(second_dry_json["total_new_memories"], json!(0));
    assert_eq!(second_dry_json["total_new_edges"], json!(0));
    let planned = second_dry_json["graphs"].as_array();
    assert!(
        planned.into_iter().flatten().all(|g| {
            g.get("unknown_node_types").is_none() && g.get("unknown_edge_types").is_none()
        }),
        "{second_dry_json}"
    );

    let second_run = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--include-candidates",
            "--include-history",
            "--json",
            "--local-url",
            &local_url,
            "--url",
            &cloud_url,
        ]),
        &sys,
    )
    .await;
    assert_eq!(second_run.exit_code, 0, "{:?}", second_run.err);
    let second_json: Value =
        serde_json::from_str(&second_run.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(second_json["report"]["entities_created"], json!(0));
    assert_eq!(second_json["report"]["memories_created"], json!(0));
    assert_eq!(second_json["report"]["edges_created"], json!(0));

    let (st, dst_nodes_after) =
        http_req(cp, "GET", "/v1/graphs/default/nodes?limit=1000", None).await;
    assert_eq!(st, 200);
    assert_eq!(
        dst_nodes_after["nodes"].as_array().map(Vec::len),
        Some(dst_nodes.len()),
        "second run must create zero duplicates"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_cloud_cancel_and_resume_completes_with_parity() {
    let (local, _local_dir) = start_engine("mig-resume-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-resume-dst-").await;
    let lp = local.port();
    let cp = cloud.port();
    let local_url = format!("http://127.0.0.1:{lp}");
    let cloud_url = format!("http://127.0.0.1:{cp}");

    let mut ops = Vec::new();
    for i in 1..=6 {
        ops.push(json!({
            "op": "write",
            "ref_id": format!("m{i}"),
            "content": format!("Resumable memory item number {i}."),
            "category": "fact",
            "workspace": "resume-test"
        }));
    }
    ops.push(json!({
        "op": "add_edge",
        "type": "elaborates",
        "from": "$m2",
        "to": "$m1"
    }));
    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({"operations": ops})),
    )
    .await;
    assert_eq!(st, 200, "seed resumable: {body}");

    let home_dir = temp_dir("mig-resume-home-");
    let cp_dir = default_checkpoint_dir(&home_dir.path().to_string_lossy());

    let mut opts = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(&cloud_url, None),
    );
    opts.batch_size = 2;
    opts.checkpoint_dir = Some(cp_dir.clone());

    let migration_plan = plan(&opts, |_| {})
        .await
        .unwrap_or_else(|e| panic!("plan failed: {e}"));
    let run_id = migration_plan.run_id.clone();

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = Arc::clone(&cancel);
    let cancelled_res = execute(&migration_plan, Some(&cancel), move |ev| {
        if matches!(ev, MigrateEvent::BatchProgress { .. }) {
            cancel_cb.store(true, Ordering::SeqCst);
        }
    })
    .await;
    match cancelled_res {
        Err(MigrateError::Cancelled {
            run_id: cid,
            checkpoint_path: Some(_),
        }) => assert_eq!(cid, run_id),
        other => panic!("expected Cancelled with checkpoint, got {other:?}"),
    }

    let saved_cp = load_checkpoint(&cp_dir, &run_id).unwrap_or_else(|e| panic!("{e}"));
    assert!(!saved_cp.completed);
    assert_eq!(saved_cp.graphs[0].memories_cursor, 2);
    assert_eq!(saved_cp.graphs[0].id_map.len(), 2);

    let sys = make_sys(home_dir.path());
    let resumed = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--resume",
            "--json",
            "--local-url",
            &local_url,
            "--url",
            &cloud_url,
        ]),
        &sys,
    )
    .await;
    assert_eq!(resumed.exit_code, 0, "resume failed: {:?}", resumed.err);

    let finished_cp = load_checkpoint(&cp_dir, &run_id).unwrap_or_else(|e| panic!("{e}"));
    assert!(finished_cp.completed);
    assert_eq!(finished_cp.graphs[0].id_map.len(), 6);

    let (st, dst_nodes) = http_req(cp, "GET", "/v1/graphs/default/nodes?limit=1000", None).await;
    assert_eq!(st, 200);
    assert_eq!(dst_nodes["nodes"].as_array().map(Vec::len), Some(6));

    let (st, dst_edges) = http_req(cp, "GET", "/v1/graphs/default/edges?limit=1000", None).await;
    assert_eq!(st, 200);
    assert_eq!(dst_edges["edges"].as_array().map(Vec::len), Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_cloud_handles_429_retry_402_413_scrub_pii_and_preflight_quotas() {
    let (local, _local_dir) = start_engine("mig-err-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-err-dst-").await;
    let lp = local.port();
    let cp = cloud.port();
    let local_url = format!("http://127.0.0.1:{lp}");

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "extra_g", "ontology": "default"})),
    )
    .await;
    assert_eq!(st, 201, "{body}");

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                { "op": "write", "content": "Quota check memory 1", "category": "fact" },
                { "op": "write", "content": "Quota check memory 2", "category": "fact" },
                { "op": "write", "content": "Quota check memory 3", "category": "fact" }
            ]
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");

    let fast_retry = RetryPolicy {
        max_retries: 4,
        base_backoff_ms: 5,
        max_backoff_ms: 50,
        timeout_secs: 15,
    };

    let proxy_402 = spawn_proxy(cp, |_| {
        Some((
            402,
            Vec::new(),
            json!({"error": {"code": "subscription_required", "message": "Upgrade required"}})
                .to_string(),
        ))
    })
    .await;
    let mut opts_402 = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(&proxy_402.url, None),
    );
    opts_402.retry_policy = fast_retry;
    assert!(matches!(
        plan(&opts_402, |_| {}).await,
        Err(MigrateError::SubscriptionRequired { .. })
    ));

    let mut opts_graph_limit = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(format!("http://127.0.0.1:{cp}"), None),
    );
    opts_graph_limit.max_graphs = Some(1);
    opts_graph_limit.retry_policy = fast_retry;
    assert!(matches!(
        plan(&opts_graph_limit, |_| {}).await,
        Err(MigrateError::GraphLimitExceeded {
            existing: 1,
            needed: 1,
            limit: 1
        })
    ));

    let mut opts_mem_quota = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(format!("http://127.0.0.1:{cp}"), None),
    );
    opts_mem_quota.max_memories = Some(2);
    opts_mem_quota.retry_policy = fast_retry;
    assert!(matches!(
        plan(&opts_mem_quota, |_| {}).await,
        Err(MigrateError::MemoryQuotaExceeded {
            existing: 0,
            needed: 3,
            limit: 2
        })
    ));

    let proxy_413 = spawn_proxy(cp, |req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            return Some((
                413,
                Vec::new(),
                json!({"error": "request exceeds 1MB"}).to_string(),
            ));
        }
        None
    })
    .await;
    let cp_dir_413 = temp_dir("mig-413-cp-");
    let mut opts_413 = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(&proxy_413.url, None),
    );
    opts_413.graphs = vec!["default".to_owned()];
    opts_413.checkpoint_dir = Some(cp_dir_413.path().to_path_buf());
    opts_413.retry_policy = fast_retry;
    let plan_413 = plan(&opts_413, |_| {})
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(matches!(
        execute(&plan_413, None, |_| {}).await,
        Err(MigrateError::PayloadTooLarge { .. })
    ));
    assert!(load_checkpoint(cp_dir_413.path(), &plan_413.run_id).is_ok());

    let apply_attempts = Arc::new(AtomicUsize::new(0));
    let saw_scrub_header = Arc::new(AtomicBool::new(false));
    let attempts_srv = Arc::clone(&apply_attempts);
    let scrub_srv = Arc::clone(&saw_scrub_header);
    let proxy_429 = spawn_proxy(cp, move |req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            if req
                .to_ascii_lowercase()
                .contains("x-superaligned-scrub-pii: 1")
            {
                scrub_srv.store(true, Ordering::SeqCst);
            }
            let n = attempts_srv.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                return Some((
                    429,
                    vec![("Retry-After".to_owned(), "0".to_owned())],
                    json!({"error": "rate limited"}).to_string(),
                ));
            }
        }
        None
    })
    .await;

    let mut opts_429 = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(&proxy_429.url, None),
    );
    opts_429.graphs = vec!["default".to_owned()];
    opts_429.scrub_pii = true;
    opts_429.retry_policy = fast_retry;
    let plan_429 = plan(&opts_429, |_| {})
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let report = execute(&plan_429, None, |_| {})
        .await
        .unwrap_or_else(|e| panic!("expected 429 retry to succeed: {e}"));
    assert_eq!(report.memories_created, 3);
    assert!(apply_attempts.load(Ordering::SeqCst) >= 3);
    assert!(saw_scrub_header.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn use_cloud_migrate_migrates_and_switches_mode() {
    let (local, _local_dir) = start_engine("use-mig-src-").await;
    let (cloud, _cloud_dir) = start_engine("use-mig-dst-").await;
    let lp = local.port();
    let cp = cloud.port();

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Migrated via superaligned use cloud --migrate",
                "category": "fact"
            }]
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");

    let cloud_proxy = spawn_proxy(cp, |req| {
        if req.starts_with("GET /api/cloud/v1/me ") {
            return Some((
                200,
                Vec::new(),
                json!({
                    "user": { "id": "u1", "email": "alice@example.com", "name": "Alice" }
                })
                .to_string(),
            ));
        }
        None
    })
    .await;

    let home_dir = temp_dir("use-mig-home-");
    let sa_dir = home_dir.path().join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("config.toml"),
        format!(
            "listen_port = {lp}\ndatabase_url = \"postgres://postgres@127.0.0.1:5432/superaligned\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let sys = make_sys(home_dir.path());
    let res = main_fn(
        &strs(&[
            "use",
            "cloud",
            "--migrate",
            "--url",
            &cloud_proxy.url,
            "--token",
            "sa_pat_use_migrate",
            "--json",
        ]),
        &sys,
    )
    .await;
    assert_eq!(
        res.exit_code, 0,
        "use cloud --migrate failed: {:?}",
        res.err
    );
    let parsed: Value = serde_json::from_str(&res.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed["mode"], json!("cloud"));
    assert_eq!(parsed["migration"]["memories_created"], json!(1));

    let (st, dst_nodes) = http_req(cp, "GET", "/v1/graphs/default/nodes?limit=1000", None).await;
    assert_eq!(st, 200);
    assert_eq!(dst_nodes["nodes"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        dst_nodes["nodes"][0]["content"],
        json!("Migrated via superaligned use cloud --migrate")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_mid_memories_and_mid_links_preserves_all_links_and_enforces_origin_and_scrub() {
    let (local, _local_dir) = start_engine("mig-lnk-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-lnk-dst-").await;
    let lp = local.port();
    let cp = cloud.port();
    let local_url = format!("http://127.0.0.1:{lp}");

    let scrub_hits = Arc::new(AtomicUsize::new(0));
    let scrub_hits_srv = Arc::clone(&scrub_hits);
    let cloud_proxy = spawn_proxy(cp, move |req| {
        if req.starts_with("POST /v1/graphs/default/apply ")
            && req
                .to_ascii_lowercase()
                .contains("x-superaligned-scrub-pii: 1")
        {
            scrub_hits_srv.fetch_add(1, Ordering::SeqCst);
        }
        None
    })
    .await;

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                { "op": "write", "ref_id": "m1", "content": "Link root fact one.", "category": "fact" },
                { "op": "write", "ref_id": "m2", "content": "Link child fact two.", "category": "fact", "links": [{"kind": "supports", "targetId": "$m1"}] },
                { "op": "write", "ref_id": "m3", "content": "Link child fact three.", "category": "fact", "links": [{"kind": "supports", "targetId": "$m1"}] },
                { "op": "write", "ref_id": "m4", "content": "Link child fact four.", "category": "fact", "links": [{"kind": "supports", "targetId": "$m2"}] }
            ]
        })),
    )
    .await;
    assert_eq!(st, 200, "seed linked memories: {body}");

    let home_dir = temp_dir("mig-lnk-home-");
    let cp_dir = default_checkpoint_dir(&home_dir.path().to_string_lossy());
    let mut opts = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(&cloud_proxy.url, None),
    );
    opts.batch_size = 1;
    opts.checkpoint_dir = Some(cp_dir.clone());

    let p = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
    let run_id = p.run_id.clone();

    let cancel_mem = Arc::new(AtomicBool::new(false));
    let cancel_mem_cb = Arc::clone(&cancel_mem);
    let r1 = execute(&p, Some(&cancel_mem), move |ev| {
        if matches!(
            ev,
            MigrateEvent::BatchProgress {
                phase: superaligned_migrate::MigratePhase::Memories,
                processed: 2,
                ..
            }
        ) {
            cancel_mem_cb.store(true, Ordering::SeqCst);
        }
    })
    .await;
    assert!(matches!(r1, Err(MigrateError::Cancelled { .. })));

    let cancel_links = Arc::new(AtomicBool::new(false));
    let cancel_links_cb = Arc::clone(&cancel_links);
    let r2 = superaligned_migrate::resume(
        &cp_dir,
        Some(&run_id),
        None,
        None,
        false,
        RetryPolicy::default(),
        Some(&cancel_links),
        move |ev| {
            if matches!(
                ev,
                MigrateEvent::BatchProgress {
                    phase: superaligned_migrate::MigratePhase::Links,
                    ..
                }
            ) {
                cancel_links_cb.store(true, Ordering::SeqCst);
            }
        },
    )
    .await;
    assert!(matches!(r2, Err(MigrateError::Cancelled { .. })));

    let sys = make_sys(home_dir.path());
    let wrong_target = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--resume",
            &run_id,
            "--url",
            "https://evil.example",
        ]),
        &sys,
    )
    .await;
    assert_eq!(wrong_target.exit_code, 1);
    assert!(
        wrong_target
            .err
            .join("\n")
            .contains("does not match checkpoint target"),
        "{:?}",
        wrong_target.err
    );

    let dry_ndjson = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--resume",
            &run_id,
            "--dry-run",
            "--ndjson",
        ]),
        &sys,
    )
    .await;
    assert_eq!(dry_ndjson.exit_code, 0, "{:?}", dry_ndjson.err);
    assert!(
        dry_ndjson
            .out
            .iter()
            .any(|l| l.contains("\"event\":\"done\""))
    );

    let finish = main_fn(
        &strs(&[
            "migrate",
            "cloud",
            "--resume",
            &run_id,
            "--scrub-pii",
            "--json",
        ]),
        &sys,
    )
    .await;
    assert_eq!(finish.exit_code, 0, "{:?}", finish.err);
    assert!(scrub_hits.load(Ordering::SeqCst) >= 1);

    let final_cp = load_checkpoint(&cp_dir, &run_id).unwrap_or_else(|e| panic!("{e}"));
    assert!(final_cp.completed);
    assert!(final_cp.scrub_pii);

    let (st, dst_nodes_val) =
        http_req(cp, "GET", "/v1/graphs/default/nodes?limit=1000", None).await;
    assert_eq!(st, 200);
    let dst_nodes = dst_nodes_val["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("nodes"));
    assert_eq!(dst_nodes.len(), 4);
    let linked_count = dst_nodes
        .iter()
        .filter(|n| {
            n["properties"]["links"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        })
        .count();
    assert_eq!(
        linked_count, 3,
        "all 3 linked memories must retain links: {dst_nodes:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_413_bisects_and_succeeds_and_use_cloud_migrate_failure_preserves_local_mode() {
    let (local, _local_dir) = start_engine("mig-bis-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-bis-dst-").await;
    let lp = local.port();
    let cp = cloud.port();
    let local_url = format!("http://127.0.0.1:{lp}");

    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                { "op": "write", "content": "Bisect memory alpha.", "category": "fact" },
                { "op": "write", "content": "Bisect memory beta.", "category": "fact" },
                { "op": "write", "content": "Bisect memory gamma.", "category": "fact" },
                { "op": "write", "content": "Bisect memory delta.", "category": "fact" }
            ]
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");

    let proxy_bisect = spawn_proxy(cp, |req| {
        if req.starts_with("POST /v1/graphs/default/apply ") {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            if let Ok(parsed) = serde_json::from_str::<Value>(body)
                && parsed["operations"]
                    .as_array()
                    .is_some_and(|ops| ops.len() > 2)
            {
                return Some((
                    413,
                    Vec::new(),
                    json!({"error": "payload too large for >2 ops"}).to_string(),
                ));
            }
        }
        None
    })
    .await;

    let opts = MigrateOptions::new(
        EndpointConfig::new(&local_url, None),
        EndpointConfig::new(&proxy_bisect.url, None),
    );
    let p = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
    let rep = execute(&p, None, |_| {})
        .await
        .unwrap_or_else(|e| panic!("expected 413 bisection to succeed: {e}"));
    assert_eq!(rep.memories_created, 4);

    let failing_cloud = spawn_proxy(cp, |req| {
        if req.starts_with("GET /api/cloud/v1/me ") {
            return Some((
                200,
                Vec::new(),
                json!({ "user": { "id": "u1", "email": "alice@example.com" } }).to_string(),
            ));
        }
        if req.starts_with("GET /v1/graphs ") {
            return Some((
                402,
                Vec::new(),
                json!({ "error": { "message": "subscription required" } }).to_string(),
            ));
        }
        None
    })
    .await;

    let home_dir = temp_dir("use-mig-fail-home-");
    let sa_dir = home_dir.path().join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        sa_dir.join("config.toml"),
        format!(
            "listen_port = {lp}\ndatabase_url = \"postgres://postgres@127.0.0.1:5432/superaligned\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let sys = make_sys(home_dir.path());
    let fail_res = main_fn(
        &strs(&[
            "use",
            "cloud",
            "--migrate",
            "--url",
            &failing_cloud.url,
            "--token",
            "sa_pat_fail",
        ]),
        &sys,
    )
    .await;
    assert_eq!(fail_res.exit_code, 1);
    assert!(
        superaligned_cli::cloud::active(&sys.home).is_none(),
        "failed use cloud --migrate must not leave cloud.json active=true"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_the_proxy_gives_up_on_is_sent_once_more_and_then_split() {
    let (local, _local_dir) = start_engine("mig-slow-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-slow-dst-").await;
    let (lp, cp) = (local.port(), cloud.port());
    let ops: Vec<Value> = (0..4)
        .map(|i| json!({ "op": "write", "content": format!("Slow memory {i}."), "category": "fact" }))
        .collect();
    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({ "operations": ops })),
    )
    .await;
    assert_eq!(st, 200, "{body}");

    let given_up = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&given_up);
    let proxy = spawn_proxy(cp, move |req| {
        if !req.starts_with("POST /v1/graphs/default/apply ") {
            return None;
        }
        let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
        let parsed: Value = serde_json::from_str(body).ok()?;
        if parsed["operations"].as_array()?.len() <= 2 {
            return None;
        }
        log.lock()
            .unwrap_or_else(|e| panic!("{e}"))
            .push(parsed["idempotency_key"].clone());
        Some((504, Vec::new(), "gateway timeout".to_owned()))
    })
    .await;

    let mut opts = MigrateOptions::new(
        EndpointConfig::new(format!("http://127.0.0.1:{lp}"), None),
        EndpointConfig::new(&proxy.url, None),
    );
    opts.retry_policy = RetryPolicy {
        max_retries: 6,
        base_backoff_ms: 1,
        max_backoff_ms: 1,
        timeout_secs: 30,
    };
    let planned = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
    let report = execute(&planned, None, |_| {})
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(report.memories_created, 4);
    let keys = given_up.lock().unwrap_or_else(|e| panic!("{e}")).clone();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert_eq!(keys[0], keys[1]);
}

#[tokio::test]
async fn a_refused_edge_is_skipped_and_the_other_edges_still_arrive() {
    let (local, _local_dir) = start_engine("mig-edge-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-edge-dst-").await;
    let (lp, cp) = (local.port(), cloud.port());
    let (st, body) = http_req(
        lp,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                { "op": "add_node", "ref_id": "pb", "type": "playbook", "properties": { "name": "Deploy", "workspace": "core" } },
                { "op": "add_node", "ref_id": "s1", "type": "step", "properties": { "title": "Build", "action": "make", "order": 1 } },
                { "op": "add_node", "ref_id": "s2", "type": "step", "properties": { "title": "Ship", "action": "make ship", "order": 2 } },
                { "op": "add_node", "ref_id": "t", "type": "topic", "properties": { "name": "releases" } },
                { "op": "add_edge", "type": "starts_at", "from": "pb", "to": "s1" },
                { "op": "add_edge", "type": "next", "from": "s1", "to": "s2" },
                { "op": "add_edge", "type": "relation", "from": "pb", "to": "t" }
            ]
        })),
    )
    .await;
    assert_eq!(st, 200, "{body}");

    let proxy = spawn_proxy(cp, |req| {
        (req.starts_with("POST /v1/graphs/default/apply ") && req.contains("\"relation\"")).then(
            || {
                (
                    400,
                    Vec::new(),
                    json!({ "error": "relation is not allowed here" }).to_string(),
                )
            },
        )
    })
    .await;
    let opts = MigrateOptions::new(
        EndpointConfig::new(format!("http://127.0.0.1:{lp}"), None),
        EndpointConfig::new(&proxy.url, None),
    );
    let p = plan(&opts, |_| {}).await.unwrap_or_else(|e| panic!("{e}"));
    let rep = execute(&p, None, |_| {})
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(rep.edges_created, 2);
    let default = rep
        .graphs
        .iter()
        .find(|g| g.local_graph == "default")
        .unwrap_or_else(|| panic!("no default graph in the report"));
    assert_eq!(default.stats.edges_skipped, 1);

    let (st, listed) = http_req(cp, "GET", "/v1/internal/graphs/default/playbooks", None).await;
    assert_eq!(st, 200, "{listed}");
    assert_eq!(
        listed["playbooks"][0]["steps"].as_array().map(Vec::len),
        Some(2),
        "{listed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn graphs_of_spaces_meet_in_the_default_cloud_graph() {
    let (local, _local_dir) = start_engine("mig-spaces-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-spaces-dst-").await;
    let (lp, cp) = (local.port(), cloud.port());
    let spaces = [
        "project_550e8400_e29b_41d4_a716_446655440000",
        "project_11111111_2222_3333_4444_555555555555",
    ];
    let old = "p_aaaaaaaaaaaaaaaa";
    let seeds = [
        (lp, "default", "Shared by both."),
        (lp, spaces[0], "Shared by both."),
        (lp, spaces[0], "Only in the first space."),
        (lp, spaces[1], "Only in the second space."),
        (cp, old, "Saved in the old cloud graph."),
        (cp, old, "Shared by both."),
    ];
    for (port, graph, content) in seeds {
        http_req(port, "POST", "/v1/graphs", Some(&json!({"name": graph}))).await;
        let (st, body) = http_req(
            port,
            "POST",
            &format!("/v1/graphs/{graph}/apply"),
            Some(&json!({"operations": [{"op": "write", "content": content, "category": "fact"}]})),
        )
        .await;
        assert_eq!(st, 200, "seed {graph}: {body}");
    }
    let at = |port: u16| EndpointConfig::new(format!("http://127.0.0.1:{port}"), None);
    let mut opts = MigrateOptions::new(at(lp), at(cp));
    opts.max_graphs = Some(2);
    opts.max_memories = Some(6);
    let moved = plan(&opts, |_| {}).await.expect("plan spaces");
    assert_eq!(moved.total_new_graphs(), 0);
    execute(&moved, None, |_| {}).await.expect("move spaces");

    let mut opts = MigrateOptions::new(at(cp), at(cp));
    opts.graphs = vec![old.to_owned()];
    for round in 0..2 {
        let merged = plan(&opts, |_| {}).await.expect("plan old graph");
        assert_eq!(merged.total_new_memories(), 1 - round);
        execute(&merged, None, |_| {}).await.expect("merge");
    }

    let contents = async |graph: &str| -> Vec<String> {
        let path = format!("/v1/graphs/{graph}/nodes?limit=100");
        let (_, body) = http_req(cp, "GET", &path, None).await;
        let mut all: Vec<String> = body["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["content"].as_str().map(str::to_owned))
            .collect();
        all.sort();
        all
    };
    assert_eq!(
        contents("default").await,
        [
            "Only in the first space.",
            "Only in the second space.",
            "Saved in the old cloud graph.",
            "Shared by both.",
        ]
    );
    assert_eq!(contents(old).await.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_move_to_an_old_space_graph_goes_on_in_default() {
    let (local, _local_dir) = start_engine("mig-old-src-").await;
    let (cloud, _cloud_dir) = start_engine("mig-old-dst-").await;
    let (lp, cp) = (local.port(), cloud.port());
    let space = "project_550e8400_e29b_41d4_a716_446655440000";
    http_req(lp, "POST", "/v1/graphs", Some(&json!({"name": space}))).await;
    let ops: Vec<Value> = (1..=3)
        .map(|i| json!({"op": "write", "content": format!("Memory {i}."), "category": "fact"}))
        .collect();
    let path = format!("/v1/graphs/{space}/apply");
    let (st, body) = http_req(lp, "POST", &path, Some(&json!({"operations": ops}))).await;
    assert_eq!(st, 200, "seed: {body}");

    let home = temp_dir("mig-old-home-");
    let at = |port: u16| EndpointConfig::new(format!("http://127.0.0.1:{port}"), None);
    let mut opts = MigrateOptions::new(at(lp), at(cp));
    opts.graphs = vec![space.to_owned()];
    opts.batch_size = 1;
    opts.checkpoint_dir = Some(home.path().to_path_buf());
    let planned = plan(&opts, |_| {}).await.expect("plan");
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    execute(&planned, Some(&cancel), move |ev| {
        if matches!(ev, MigrateEvent::BatchProgress { .. }) {
            stop.store(true, Ordering::SeqCst);
        }
    })
    .await
    .expect_err("stopped");
    let mut saved = load_checkpoint(home.path(), &planned.run_id).expect("checkpoint");
    saved.graphs[0].cloud_graph = "p_550e8400e29b41d4".to_owned();
    save_checkpoint(home.path(), &saved).expect("save");

    let run = Some(planned.run_id.as_str());
    let done = resume(
        home.path(),
        run,
        None,
        None,
        false,
        RetryPolicy::default(),
        None,
        |_| {},
    )
    .await
    .expect("resume");
    assert_eq!(done.graphs[0].cloud_graph, "default");
    let (_, body) = http_req(cp, "GET", "/v1/graphs/default/nodes?limit=100", None).await;
    assert_eq!(body["nodes"].as_array().map(Vec::len), Some(3), "{body}");
}
