#![recursion_limit = "256"]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use superaligned_engine::core::access::token_hash;
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_tests::http_bridge::{Parsed, exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("batch-import-");
    extra["database_url"] = Value::String(dir.database_url());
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
    (live, dir)
}

async fn req(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> (u16, Value, Parsed) {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    let mut spec = json!({"method": method, "target": target});
    if let Some(b) = body {
        headers.push(json!(["Content-Type", "application/json"]));
        spec["body"] = Value::String(b.to_string());
    }
    spec["headers"] = Value::Array(headers);
    let parsed = parse(&exchange(port, wire(&spec, &host)).await, &host);
    let val = serde_json::from_str(&parsed.body).unwrap_or(Value::Null);
    (parsed.status, val, parsed)
}

fn build_import_ops(nodes: &[Value], edges: &[Value]) -> Vec<Value> {
    let mut non_memory_nodes: Vec<&Value> = Vec::new();
    let mut memory_nodes: Vec<&Value> = Vec::new();
    let mut ref_by_old_id: BTreeMap<String, String> = BTreeMap::new();

    for (idx, node) in nodes.iter().enumerate() {
        let is_derived = node
            .get("provenance")
            .and_then(|p| p.get("derived"))
            .is_some();
        if is_derived {
            continue;
        }
        let id = node["id"]
            .as_str()
            .unwrap_or_else(|| panic!("node missing id: {node}"))
            .to_owned();
        let ref_id = format!("imp_{idx}");
        ref_by_old_id.insert(id, ref_id);
        if node.get("content").and_then(Value::as_str).is_some() {
            memory_nodes.push(node);
        } else {
            non_memory_nodes.push(node);
        }
    }

    memory_nodes.sort_by_key(|n| {
        let has_links = n
            .get("properties")
            .and_then(|p| p.get("links"))
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        (has_links, n["id"].as_str().unwrap_or_default().to_owned())
    });

    let mut ops: Vec<Value> = Vec::new();

    for node in &non_memory_nodes {
        let old_id = node["id"].as_str().unwrap_or_default();
        let ref_id = &ref_by_old_id[old_id];
        let mut op = Map::new();
        op.insert("op".to_owned(), json!("add_node"));
        op.insert("ref_id".to_owned(), json!(ref_id));
        op.insert("type".to_owned(), node["type"].clone());
        op.insert("condition".to_owned(), json!("if_absent_by_name"));
        op.insert("properties".to_owned(), node["properties"].clone());
        if let Some(v) = node.get("valid_at") {
            op.insert("valid_at".to_owned(), v.clone());
        }
        if let Some(v) = node.get("invalid_at") {
            op.insert("invalid_at".to_owned(), v.clone());
        }
        if let Some(prov) = node.get("provenance") {
            op.insert("provenance".to_owned(), prov.clone());
        }
        ops.push(Value::Object(op));
    }

    for node in &memory_nodes {
        let old_id = node["id"].as_str().unwrap_or_default();
        let ref_id = &ref_by_old_id[old_id];
        let props = node["properties"].as_object().cloned().unwrap_or_default();
        let prov = node["provenance"].as_object().cloned().unwrap_or_default();
        let mut op = Map::new();
        op.insert("op".to_owned(), json!("write"));
        op.insert("ref_id".to_owned(), json!(ref_id));
        op.insert("content".to_owned(), node["content"].clone());
        op.insert("type".to_owned(), node["type"].clone());
        op.insert("condition".to_owned(), json!("if_absent_by_hash"));
        if let Some(v) = node.get("valid_at") {
            op.insert("valid_at".to_owned(), v.clone());
        }
        if let Some(v) = node.get("invalid_at") {
            op.insert("invalid_at".to_owned(), v.clone());
        }
        if let Some(v) = props.get("subject") {
            op.insert("subject".to_owned(), v.clone());
        }
        if let Some(v) = props.get("threadId") {
            op.insert("session_key".to_owned(), v.clone());
        }
        if let Some(v) = props.get("entityRef") {
            op.insert("entity_ref".to_owned(), v.clone());
        }
        if let Some(v) = props.get("structuredAttributes") {
            op.insert("structured_attributes".to_owned(), v.clone());
        }
        if let Some(v) = props.get("tags") {
            op.insert("tags".to_owned(), v.clone());
        }
        if let Some(v) = props.get("observedAt") {
            op.insert("observed_at".to_owned(), v.clone());
        }
        if let Some(v) = props.get("recorded_at") {
            op.insert("recorded_at".to_owned(), v.clone());
        }
        if let Some(v) = props.get("created") {
            op.insert("created_at".to_owned(), v.clone());
        }
        if let Some(v) = props.get("updated") {
            op.insert("updated_at".to_owned(), v.clone());
        }
        if let Some(v) = props.get("confidence") {
            op.insert("confidence".to_owned(), v.clone());
        }
        if let Some(v) = props.get("pinned") {
            op.insert("pinned".to_owned(), v.clone());
        }
        if let Some(v) = props.get("workspace") {
            op.insert("workspace".to_owned(), v.clone());
        }
        if let Some(v) = props.get("scope") {
            op.insert("scope".to_owned(), v.clone());
        }
        if let Some(v) = props.get("origin") {
            op.insert("origin".to_owned(), v.clone());
        }
        if let Some(v) = props.get("status") {
            op.insert("status".to_owned(), v.clone());
        }
        if let Some(v) = props.get("corroborations") {
            op.insert("corroborations".to_owned(), v.clone());
        }
        if let Some(v) = props.get("agent") {
            op.insert("agent".to_owned(), v.clone());
        }
        if let Some(v) = props.get("links").and_then(Value::as_array) {
            let remapped: Vec<Value> = v
                .iter()
                .map(|link| {
                    let mut l = link.as_object().cloned().unwrap_or_default();
                    if let Some(tid) = l.get("targetId").and_then(Value::as_str)
                        && let Some(target_ref) = ref_by_old_id.get(tid)
                    {
                        l.insert("targetId".to_owned(), json!(format!("${target_ref}")));
                    }
                    Value::Object(l)
                })
                .collect();
            op.insert("links".to_owned(), Value::Array(remapped));
        }
        if let Some(v) = prov.get("sources") {
            op.insert("sources".to_owned(), v.clone());
        }
        op.insert("provenance".to_owned(), Value::Object(prov));
        op.insert("properties".to_owned(), Value::Object(props));
        ops.push(Value::Object(op));
    }

    for edge in edges {
        let prov = edge.get("provenance").and_then(Value::as_object);
        let is_derived = prov.is_some_and(|p| p.contains_key("derived"));
        let is_link_mirror =
            prov.is_some_and(|p| p.get("field").and_then(Value::as_str) == Some("links"));
        if is_derived || is_link_mirror {
            continue;
        }
        let Some(from_old) = edge.get("from").and_then(Value::as_str) else {
            continue;
        };
        let Some(to_old) = edge.get("to").and_then(Value::as_str) else {
            continue;
        };
        let (Some(from_ref), Some(to_ref)) =
            (ref_by_old_id.get(from_old), ref_by_old_id.get(to_old))
        else {
            continue;
        };
        let mut op = Map::new();
        op.insert("op".to_owned(), json!("add_edge"));
        op.insert("type".to_owned(), edge["type"].clone());
        op.insert("from".to_owned(), json!(format!("${from_ref}")));
        op.insert("to".to_owned(), json!(format!("${to_ref}")));
        op.insert("condition".to_owned(), json!("if_absent"));
        if let Some(v) = edge.get("properties") {
            op.insert("properties".to_owned(), v.clone());
        }
        if let Some(v) = edge.get("valid_at") {
            op.insert("valid_at".to_owned(), v.clone());
        }
        if let Some(v) = edge.get("invalid_at") {
            op.insert("invalid_at".to_owned(), v.clone());
        }
        if let Some(v) = edge.get("provenance") {
            op.insert("provenance".to_owned(), v.clone());
        }
        ops.push(Value::Object(op));
    }

    ops
}

fn find_memory<'a>(nodes: &'a [Value], content: &str) -> &'a Value {
    nodes
        .iter()
        .find(|n| n.get("content").and_then(Value::as_str) == Some(content))
        .unwrap_or_else(|| panic!("memory not found: {content}"))
}

fn find_node_by_type_and_prop<'a>(
    nodes: &'a [Value],
    kind: &str,
    prop_key: &str,
    prop_val: &str,
) -> &'a Value {
    nodes
        .iter()
        .find(|n| {
            n.get("type").and_then(Value::as_str) == Some(kind)
                && n.get("properties")
                    .and_then(|p| p.get(prop_key))
                    .and_then(Value::as_str)
                    == Some(prop_val)
        })
        .unwrap_or_else(|| panic!("node {kind} {prop_key}={prop_val} not found"))
}

#[tokio::test(flavor = "multi_thread")]
async fn lossless_graph_round_trip_import_preserves_all_fields_and_is_idempotent() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    for name in ["source_g", "target_g"] {
        let (st, body, _) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": name, "schema": "default"})),
            None,
        )
        .await;
        assert_eq!(st, 201, "create {name}: {body}");
    }

    let seed_ops = json!({
        "session_key": "seed-session-1",
        "agent": "claude-code",
        "operations": [
            {
                "op": "add_node",
                "ref_id": "ent_alice",
                "type": "person",
                "properties": {
                    "name": "Alice Chen",
                    "role": "staff engineer",
                    "team": "core"
                },
                "provenance": {
                    "agent": "cursor",
                    "created_at": "2025-11-01T08:00:00.000Z",
                    "updated_at": "2025-11-02T09:00:00.000Z"
                }
            },
            {
                "op": "add_node",
                "ref_id": "ent_atlas",
                "type": "project",
                "properties": {
                    "name": "Atlas",
                    "tier": "critical"
                },
                "provenance": {
                    "agent": "codex",
                    "created_at": "2025-11-03T10:00:00.000Z"
                }
            },
            {
                "op": "write",
                "ref_id": "mem_guard",
                "content": "Never run database migrations without taking a snapshot first.",
                "category": "principle",
                "entity_ref": "project:atlas",
                "workspace": "atlas",
                "scope": "workspace",
                "origin": "explicit",
                "status": "active",
                "confidence": 0.95,
                "pinned": true,
                "tags": ["db", "migrations"],
                "valid_at": "2025-12-01T00:00:00.000Z",
                "observed_at": "2025-12-01T01:00:00.000Z",
                "recorded_at": "2025-12-01T02:00:00.000Z",
                "updated_at": "2025-12-02T03:00:00.000Z",
                "structured_attributes": {
                    "owner": "alice",
                    "severity": "high"
                },
                "sources": [{
                    "kind": "pr",
                    "id": "PR-42",
                    "url": "https://example.test/pr/42",
                    "title": "Migration safety",
                    "author": "alice",
                    "channel": "#infra",
                    "observedAt": "2025-12-01T01:00:00.000Z",
                    "quote": "Always snapshot before migrating",
                    "turnId": "turn-7",
                    "sessionKey": "orig-sess-42",
                    "charStart": 5,
                    "charEnd": 37
                }],
                "provenance": {
                    "agent": "codex-cli",
                    "source": "observe"
                },
                "properties": {
                    "custom_flag": true,
                    "custom_rank": 7,
                    "custom_nested": {"region": "eu-central"}
                }
            },
            {
                "op": "write",
                "ref_id": "mem_linked",
                "content": "Atlas uses PostgreSQL 16 with pgvector for storage.",
                "type": "decision",
                "entity_ref": "project:atlas",
                "workspace": "atlas",
                "scope": "org",
                "origin": "explicit",
                "status": "active",
                "confidence": 0.9,
                "valid_at": "2025-12-05T00:00:00.000Z",
                "observed_at": "2025-12-05T00:30:00.000Z",
                "recorded_at": "2025-12-05T01:00:00.000Z",
                "links": [
                    {"kind": "supports", "targetId": "$mem_guard", "weight": 0.8}
                ],
                "provenance": {
                    "agent": "claude-code"
                },
                "extra_properties": {
                    "adr_number": "ADR-014"
                }
            },
            {
                "op": "write",
                "ref_id": "mem_historical",
                "content": "Atlas staging ran on fly-ord during Q4 2025.",
                "category": "fact",
                "workspace": "atlas",
                "valid_at": "2025-10-01T00:00:00.000Z",
                "invalid_at": "2025-12-31T23:59:59.000Z",
                "observed_at": "2025-10-02T00:00:00.000Z",
                "recorded_at": "2025-10-02T00:00:00.000Z"
            },
            {
                "op": "write",
                "ref_id": "mem_candidate",
                "content": "Alice prefers running cargo test with four threads.",
                "category": "preference",
                "entity_ref": "person:alice chen",
                "origin": "inferred",
                "status": "candidate",
                "corroborations": ["sess-cand-1"],
                "recorded_at": "2025-12-10T10:00:00.000Z"
            },
            {
                "op": "write",
                "ref_id": "mem_dormant",
                "content": "Legacy v1 deploy script lives in scripts/old-deploy.sh.",
                "category": "fact",
                "status": "dormant",
                "workspace": "atlas",
                "recorded_at": "2025-09-01T10:00:00.000Z"
            },
            {
                "op": "add_node",
                "ref_id": "pb_deploy",
                "type": "playbook",
                "properties": {
                    "name": "Deploy Atlas",
                    "intent": "Ship a verified release of Atlas to production",
                    "workspace": "atlas",
                    "lifecycle": "active",
                    "success_count": 4,
                    "failure_count": 1,
                    "last_verified_at": "2025-12-15T12:00:00.000Z",
                    "last_agent": "claude-code",
                    "custom_env": "prod"
                },
                "provenance": {
                    "agent": "claude-code",
                    "created_at": "2025-11-20T08:00:00.000Z",
                    "updated_at": "2025-12-15T12:00:00.000Z"
                }
            },
            {
                "op": "add_node",
                "ref_id": "step_1",
                "type": "step",
                "properties": {
                    "title": "Take DB snapshot",
                    "action": "pg_dump atlas > snapshot.sql",
                    "verify": "test -s snapshot.sql",
                    "on_failure": "Abort deploy and alert on-call",
                    "order": 1,
                    "timeout_sec": 120
                }
            },
            {
                "op": "add_node",
                "ref_id": "step_2",
                "type": "step",
                "properties": {
                    "title": "Apply migrations",
                    "action": "atlas migrate up",
                    "verify": "atlas migrate status",
                    "order": 2
                }
            },
            {
                "op": "add_edge",
                "type": "starts_at",
                "from": "$pb_deploy",
                "to": "$step_1"
            },
            {
                "op": "add_edge",
                "type": "next",
                "from": "$step_1",
                "to": "$step_2"
            },
            {
                "op": "add_edge",
                "type": "guarded_by",
                "from": "$step_2",
                "to": "$mem_guard"
            },
            {
                "op": "add_edge",
                "type": "depends_on",
                "from": "$pb_deploy",
                "to": "$ent_atlas",
                "properties": {"critical": true},
                "valid_at": "2025-11-20T08:00:00.000Z",
                "provenance": {
                    "agent": "claude-code",
                    "created_at": "2025-11-20T08:00:00.000Z"
                }
            },
            {
                "op": "add_edge",
                "type": "elaborates",
                "from": "$mem_linked",
                "to": "$mem_guard",
                "properties": {"note": "storage architecture context"},
                "provenance": {
                    "agent": "codex-cli",
                    "created_at": "2025-12-05T01:05:00.000Z"
                }
            },
            {
                "op": "add_edge",
                "type": "part_of",
                "from": "$ent_alice",
                "to": "$ent_atlas",
                "properties": {"capacity": "lead"},
                "valid_at": "2025-11-01T00:00:00.000Z",
                "invalid_at": "2027-01-01T00:00:00.000Z",
                "provenance": {
                    "agent": "cursor",
                    "created_at": "2025-11-01T08:30:00.000Z"
                }
            }
        ]
    });

    let (st, seeded, _) = req(
        port,
        "POST",
        "/v1/graphs/source_g/apply",
        Some(&seed_ops),
        None,
    )
    .await;
    assert_eq!(st, 200, "seed source_g: {seeded}");

    let (st, src_nodes_body, _) = req(
        port,
        "GET",
        "/v1/graphs/source_g/nodes?limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "list source nodes: {src_nodes_body}");
    let src_nodes = src_nodes_body["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("nodes array"))
        .clone();

    let (st, src_edges_body, _) = req(
        port,
        "GET",
        "/v1/graphs/source_g/edges?limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "list source edges: {src_edges_body}");
    let src_edges = src_edges_body["edges"]
        .as_array()
        .unwrap_or_else(|| panic!("edges array"))
        .clone();

    let import_ops = build_import_ops(&src_nodes, &src_edges);
    assert!(!import_ops.is_empty());

    let import_payload = json!({ "operations": import_ops });
    let (st, first_apply, _) = req(
        port,
        "POST",
        "/v1/graphs/target_g/apply",
        Some(&import_payload),
        None,
    )
    .await;
    assert_eq!(st, 200, "first import: {first_apply}");
    let first_results = first_apply["results"]
        .as_array()
        .unwrap_or_else(|| panic!("results array"));
    assert_eq!(first_results.len(), import_ops.len());
    for (idx, res) in first_results.iter().enumerate() {
        let kind = res["kind"].as_str().unwrap_or_default();
        assert!(
            matches!(kind, "written" | "node_added" | "edge_added"),
            "first import op[{idx}] should create new item, got {res}"
        );
    }

    let (st, dst_nodes_body, _) = req(
        port,
        "GET",
        "/v1/graphs/target_g/nodes?limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "list target nodes: {dst_nodes_body}");
    let dst_nodes = dst_nodes_body["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("target nodes array"))
        .clone();

    let (st, dst_edges_body, _) = req(
        port,
        "GET",
        "/v1/graphs/target_g/edges?limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "list target edges: {dst_edges_body}");
    let dst_edges = dst_edges_body["edges"]
        .as_array()
        .unwrap_or_else(|| panic!("target edges array"))
        .clone();

    assert_eq!(dst_nodes.len(), src_nodes.len(), "node count parity");
    assert_eq!(dst_edges.len(), src_edges.len(), "edge count parity");

    let src_guard = find_memory(
        &src_nodes,
        "Never run database migrations without taking a snapshot first.",
    );
    let dst_guard = find_memory(
        &dst_nodes,
        "Never run database migrations without taking a snapshot first.",
    );
    assert_eq!(dst_guard["type"], "principle");
    assert_eq!(dst_guard["valid_at"], "2025-12-01T00:00:00.000Z");
    assert_eq!(dst_guard["properties"]["pinned"], json!(true));
    assert_eq!(dst_guard["properties"]["tags"], json!(["db", "migrations"]));
    assert_eq!(dst_guard["properties"]["workspace"], json!("atlas"));
    assert_eq!(dst_guard["properties"]["scope"], json!("workspace"));
    assert_eq!(dst_guard["properties"]["origin"], json!("explicit"));
    assert_eq!(dst_guard["properties"]["status"], json!("active"));
    assert_eq!(dst_guard["properties"]["confidence"], json!(0.95));
    assert_eq!(
        dst_guard["properties"]["observedAt"],
        json!("2025-12-01T01:00:00.000Z")
    );
    assert_eq!(
        dst_guard["properties"]["recorded_at"],
        json!("2025-12-01T02:00:00.000Z")
    );
    assert_eq!(
        dst_guard["properties"]["created"],
        json!("2025-12-01T02:00:00.000Z")
    );
    assert_eq!(
        dst_guard["properties"]["updated"],
        json!("2025-12-02T03:00:00.000Z")
    );
    assert_eq!(dst_guard["properties"]["entityRef"], json!("project:atlas"));
    assert_eq!(
        dst_guard["properties"]["structuredAttributes"],
        json!({"owner": "alice", "severity": "high"})
    );
    assert_eq!(dst_guard["properties"]["custom_flag"], json!(true));
    assert_eq!(dst_guard["properties"]["custom_rank"], json!(7));
    assert_eq!(
        dst_guard["properties"]["custom_nested"],
        json!({"region": "eu-central"})
    );
    assert_eq!(dst_guard["properties"]["agent"], json!("codex-cli"));
    assert_eq!(dst_guard["properties"]["namespace"], json!("target_g"));
    assert_eq!(dst_guard["provenance"]["source"], json!("observe"));
    assert_eq!(
        dst_guard["provenance"]["sources"],
        src_guard["provenance"]["sources"]
    );

    let dst_linked = find_memory(
        &dst_nodes,
        "Atlas uses PostgreSQL 16 with pgvector for storage.",
    );
    assert_eq!(dst_linked["type"], "decision");
    assert_eq!(dst_linked["properties"]["adr_number"], json!("ADR-014"));
    assert_eq!(dst_linked["properties"]["agent"], json!("claude-code"));
    assert_eq!(
        dst_linked["properties"]["links"],
        json!([{"kind": "supports", "targetId": dst_guard["id"], "weight": 0.8}])
    );

    let dst_hist = find_memory(&dst_nodes, "Atlas staging ran on fly-ord during Q4 2025.");
    assert_eq!(dst_hist["valid_at"], json!("2025-10-01T00:00:00.000Z"));
    assert_eq!(dst_hist["invalid_at"], json!("2025-12-31T23:59:59.000Z"));
    assert_eq!(
        dst_hist["properties"]["recorded_at"],
        json!("2025-10-02T00:00:00.000Z")
    );

    let dst_cand = find_memory(
        &dst_nodes,
        "Alice prefers running cargo test with four threads.",
    );
    assert_eq!(dst_cand["properties"]["status"], json!("candidate"));
    assert_eq!(dst_cand["properties"]["origin"], json!("inferred"));
    assert_eq!(
        dst_cand["properties"]["corroborations"],
        json!(["sess-cand-1"])
    );

    let dst_dormant = find_memory(
        &dst_nodes,
        "Legacy v1 deploy script lives in scripts/old-deploy.sh.",
    );
    assert_eq!(dst_dormant["properties"]["status"], json!("dormant"));

    let dst_alice = find_node_by_type_and_prop(&dst_nodes, "person", "name", "Alice Chen");
    assert_eq!(dst_alice["properties"]["role"], json!("staff engineer"));
    assert_eq!(dst_alice["properties"]["team"], json!("core"));
    assert_eq!(dst_alice["provenance"]["agent"], json!("cursor"));
    assert_eq!(
        dst_alice["provenance"]["created_at"],
        json!("2025-11-01T08:00:00.000Z")
    );
    assert_eq!(
        dst_alice["provenance"]["updated_at"],
        json!("2025-11-02T09:00:00.000Z")
    );

    let dst_atlas = find_node_by_type_and_prop(&dst_nodes, "project", "name", "Atlas");
    assert_eq!(dst_atlas["properties"]["tier"], json!("critical"));
    assert_eq!(dst_atlas["provenance"]["agent"], json!("codex"));

    let dst_pb = find_node_by_type_and_prop(&dst_nodes, "playbook", "name", "Deploy Atlas");
    assert_eq!(dst_pb["properties"]["success_count"], json!(4));
    assert_eq!(dst_pb["properties"]["failure_count"], json!(1));
    assert_eq!(
        dst_pb["properties"]["last_verified_at"],
        json!("2025-12-15T12:00:00.000Z")
    );
    assert_eq!(dst_pb["properties"]["custom_env"], json!("prod"));
    assert_eq!(
        dst_pb["provenance"]["created_at"],
        json!("2025-11-20T08:00:00.000Z")
    );
    assert_eq!(
        dst_pb["provenance"]["updated_at"],
        json!("2025-12-15T12:00:00.000Z")
    );

    let dst_s1 = find_node_by_type_and_prop(&dst_nodes, "step", "title", "Take DB snapshot");
    assert_eq!(dst_s1["properties"]["timeout_sec"], json!(120));
    let dst_s2 = find_node_by_type_and_prop(&dst_nodes, "step", "title", "Apply migrations");

    let has_edge = |kind: &str, from: &Value, to: &Value| {
        dst_edges
            .iter()
            .find(|e| e["type"] == kind && e["from"] == *from && e["to"] == *to)
    };
    assert!(has_edge("starts_at", &dst_pb["id"], &dst_s1["id"]).is_some());
    assert!(has_edge("next", &dst_s1["id"], &dst_s2["id"]).is_some());
    assert!(has_edge("guarded_by", &dst_s2["id"], &dst_guard["id"]).is_some());

    let dep_edge = has_edge("depends_on", &dst_pb["id"], &dst_atlas["id"])
        .unwrap_or_else(|| panic!("missing depends_on edge"));
    assert_eq!(dep_edge["properties"], json!({"critical": true}));
    assert_eq!(dep_edge["valid_at"], json!("2025-11-20T08:00:00.000Z"));
    assert_eq!(dep_edge["provenance"]["agent"], json!("claude-code"));

    let elab_edge = has_edge("elaborates", &dst_linked["id"], &dst_guard["id"])
        .unwrap_or_else(|| panic!("missing elaborates edge"));
    assert_eq!(
        elab_edge["properties"],
        json!({"note": "storage architecture context"})
    );
    assert_eq!(elab_edge["provenance"]["agent"], json!("codex-cli"));

    let part_edge = has_edge("part_of", &dst_alice["id"], &dst_atlas["id"])
        .unwrap_or_else(|| panic!("missing part_of edge"));
    assert_eq!(part_edge["properties"], json!({"capacity": "lead"}));
    assert_eq!(part_edge["valid_at"], json!("2025-11-01T00:00:00.000Z"));
    assert_eq!(part_edge["invalid_at"], json!("2027-01-01T00:00:00.000Z"));
    assert_eq!(part_edge["provenance"]["agent"], json!("cursor"));

    let (st, pb_resp, _) = req(
        port,
        "GET",
        "/v1/internal/graphs/target_g/playbooks",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "list playbooks: {pb_resp}");
    let pbs = pb_resp["playbooks"]
        .as_array()
        .unwrap_or_else(|| panic!("playbooks array"));
    assert_eq!(pbs.len(), 1);
    assert_eq!(pbs[0]["name"], json!("Deploy Atlas"));
    assert_eq!(pbs[0]["steps"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        pbs[0]["steps"][1]["guards"].as_array().map(Vec::len),
        Some(1)
    );

    let (st, second_apply, _) = req(
        port,
        "POST",
        "/v1/graphs/target_g/apply",
        Some(&import_payload),
        None,
    )
    .await;
    assert_eq!(st, 200, "second import: {second_apply}");
    let second_results = second_apply["results"]
        .as_array()
        .unwrap_or_else(|| panic!("second results array"));
    assert_eq!(second_results.len(), first_results.len());
    for (idx, (first, second)) in first_results.iter().zip(second_results.iter()).enumerate() {
        let first_id = first["id"]
            .as_str()
            .unwrap_or_else(|| panic!("first[{idx}] missing id: {first}"));
        assert_eq!(
            second["kind"],
            json!("deduplicated"),
            "second import op[{idx}] must deduplicate, got {second}"
        );
        assert_eq!(
            second["kept_id"],
            json!(first_id),
            "second import op[{idx}] kept_id must match first id"
        );
    }

    let (st, dst_nodes_after, _) = req(
        port,
        "GET",
        "/v1/graphs/target_g/nodes?limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    let (st, dst_edges_after, _) = req(
        port,
        "GET",
        "/v1/graphs/target_g/edges?limit=1000",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);

    let node_ids_before: BTreeSet<String> = dst_nodes
        .iter()
        .filter_map(|n| n["id"].as_str().map(str::to_owned))
        .collect();
    let node_ids_after: BTreeSet<String> = dst_nodes_after["nodes"]
        .as_array()
        .unwrap_or_else(|| panic!("nodes after"))
        .iter()
        .filter_map(|n| n["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(node_ids_after, node_ids_before, "0 new nodes on re-import");

    let edge_ids_before: BTreeSet<String> = dst_edges
        .iter()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    let edge_ids_after: BTreeSet<String> = dst_edges_after["edges"]
        .as_array()
        .unwrap_or_else(|| panic!("edges after"))
        .iter()
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(edge_ids_after, edge_ids_before, "0 new edges on re-import");
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_import_enforces_actor_integrity_validates_inputs_and_dedups_by_fields() {
    let secret = "tok-secret-tenant-a-00000000000000000000000";
    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "tenant-a", "kind": "user", "name": "Tenant A"}
        ],
        "tokens": [{
            "id": "tok-tenant-a",
            "user": "tenant-a",
            "hash": token_hash(secret),
            "catalog": ["admin"],
            "grants": {"*": ["read", "write", "lifecycle", "erase", "schema-admin"]}
        }]
    }))
    .await;
    let port = live.port();

    let (st, body, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "write",
                    "ref_id": "m1",
                    "content": "Security invariant memory.",
                    "category": "fact",
                    "pinned": true,
                    "recorded_at": "2026-01-01T00:00:00.000Z",
                    "provenance": {
                        "agent": "claude-code",
                        "actor": {"principal": "spoofed-root", "token": "forged"}
                    },
                    "properties": {
                        "namespace": "victim-graph",
                        "id": "mem-forged",
                        "actor": {"principal": "spoofed-prop"},
                        "custom_tag": "ok"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "p1",
                    "type": "person",
                    "condition": "if_absent_by_name",
                    "properties": {"name": "Bob"},
                    "provenance": {
                        "agent": "cursor",
                        "actor": {"principal": "spoofed-node-actor"}
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "step",
                    "condition": {"if_absent_by_fields": ["title", "action", "order"]},
                    "properties": {"title": "Check lint", "action": "cargo clippy", "order": 1}
                },
                {
                    "op": "add_edge",
                    "type": "guarded_by",
                    "from": "$s1",
                    "to": "$m1",
                    "condition": "if_absent",
                    "provenance": {
                        "agent": "cursor",
                        "actor": {"principal": "spoofed-edge-actor"}
                    }
                }
            ]
        })),
        Some(secret),
    )
    .await;
    assert_eq!(st, 200, "apply with token: {body}");

    let mem_id = body["results"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let person_id = body["results"][1]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let step_id = body["results"][2]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let edge_id = body["results"][3]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    assert_ne!(mem_id, "mem-forged");

    let (st, mem_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{mem_id}"),
        None,
        Some(secret),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(mem_node["properties"]["namespace"], json!("default"));
    assert_eq!(mem_node["properties"]["custom_tag"], json!("ok"));
    assert_eq!(mem_node["properties"]["pinned"], json!(true));
    assert_eq!(mem_node["properties"]["agent"], json!("claude-code"));
    assert_eq!(
        mem_node["provenance"]["actor"]["principal"],
        json!("tenant-a")
    );
    assert_eq!(
        mem_node["provenance"]["actor"]["token"],
        json!("tok-tenant-a")
    );

    let (st, person_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{person_id}"),
        None,
        Some(secret),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        person_node["provenance"]["actor"]["principal"],
        json!("tenant-a")
    );
    assert_eq!(person_node["provenance"]["agent"], json!("cursor"));

    let (st, edge_rec, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/edges/{edge_id}"),
        None,
        Some(secret),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        edge_rec["provenance"]["actor"]["principal"],
        json!("tenant-a")
    );
    assert_eq!(edge_rec["provenance"]["agent"], json!("cursor"));

    let (st, dedup_body, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "s1_again",
                    "type": "step",
                    "condition": {"kind": "if_absent_by_fields", "fields": ["title", "action", "order"]},
                    "properties": {"title": "  check   lint ", "action": "CARGO CLIPPY", "order": 1}
                },
                {
                    "op": "add_edge",
                    "type": "guarded_by",
                    "from": "$s1_again",
                    "to": mem_id,
                    "condition": "if_absent"
                }
            ]
        })),
        Some(secret),
    )
    .await;
    assert_eq!(st, 200, "dedup by fields: {dedup_body}");
    assert_eq!(dedup_body["results"][0]["kind"], json!("deduplicated"));
    assert_eq!(dedup_body["results"][0]["kept_id"], json!(step_id));
    assert_eq!(dedup_body["results"][1]["kind"], json!("deduplicated"));
    assert_eq!(dedup_body["results"][1]["kept_id"], json!(edge_id));

    for bad_op in [
        json!({"op": "write", "content": "x", "category": "fact", "recorded_at": "not-a-timestamp"}),
        json!({"op": "write", "content": "x", "category": "fact", "recorded_at": "0000-01-01T00:00:00Z"}),
        json!({"op": "write", "content": "x", "category": "fact", "created_at": "2026-99-99"}),
        json!({"op": "write", "content": "x", "category": "fact", "created_at": "0000-01-01T00:00:00Z"}),
        json!({"op": "write", "content": "x", "category": "fact", "updated_at": "invalid"}),
        json!({"op": "write", "content": "x", "category": "fact", "invalid_at": "bad-date"}),
        json!({"op": "write", "content": "x", "category": "fact", "pinned": "yes"}),
        json!({"op": "write", "content": "x", "category": "fact", "confidence": 1.5}),
        json!({"op": "write", "content": "x", "category": "fact", "provenance": {"created_at": "bad"}}),
        json!({"op": "write", "content": "x", "category": "fact", "provenance": {"created_at": "0000-01-01T00:00:00Z"}}),
        json!({"op": "add_node", "type": "person", "properties": {"name": "X"}, "condition": "bogus"}),
        json!({"op": "add_node", "type": "person", "properties": {"name": "X"}, "condition": {"if_absent_by_fields": []}}),
        json!({"op": "add_node", "type": "step", "properties": {"title": "   ", "action": "run"}, "condition": {"if_absent_by_fields": ["title"]}}),
        json!({"op": "add_node", "type": "person", "properties": {"name": "X"}, "valid_at": "2026-06-01T00:00:00Z", "invalid_at": "2026-01-01T00:00:00Z"}),
        json!({"op": "add_node", "type": "person", "properties": {"name": "X"}, "provenance": {"created_at": "nope"}}),
        json!({"op": "add_node", "type": "person", "properties": {"name": "X"}, "provenance": {"created_at": "0000-01-01T00:00:00Z"}}),
        json!({"op": "add_edge", "type": "depends_on", "from": person_id, "to": person_id, "condition": "bogus"}),
        json!({"op": "add_edge", "type": "depends_on", "from": person_id, "to": person_id, "valid_at": "2026-06-01T00:00:00Z", "invalid_at": "2026-06-01T00:00:00Z"}),
        json!({"op": "add_edge", "type": "depends_on", "from": person_id, "to": person_id, "provenance": {"updated_at": 123}}),
    ] {
        let (st, err_body, _) = req(
            port,
            "POST",
            "/v1/graphs/default/apply",
            Some(&json!({"operations": [bad_op]})),
            Some(secret),
        )
        .await;
        assert_eq!(st, 400, "expected 400 for {bad_op}, got {st}: {err_body}");
    }

    let too_many_fields: Vec<Value> = (0..17).map(|i| json!(format!("f{i}"))).collect();
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "add_node",
                "type": "person",
                "properties": {"name": "X", "f0": "1"},
                "condition": {"if_absent_by_fields": too_many_fields}
            }]
        })),
        Some(secret),
    )
    .await;
    assert_eq!(st, 400);

    let too_many_ops: Vec<Value> = (0..2001)
        .map(|i| json!({"op": "add_node", "type": "person", "properties": {"name": format!("P{i}")}}))
        .collect();
    let (st, _, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({"operations": too_many_ops})),
        Some(secret),
    )
    .await;
    assert_eq!(st, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn batch_hardening_prevents_overwrite_strips_internal_fields_skips_derived_and_handles_windows()
 {
    let admin_secret = "tok-admin-harden-0000000000000000000000000";
    let writer_secret = "tok-writer-harden-000000000000000000000000";
    let (live, _dir) = start(json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "writer", "kind": "service", "name": "Writer"}
        ],
        "tokens": [
            {
                "id": "tok-admin",
                "user": "admin",
                "hash": token_hash(admin_secret),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "erase", "schema-admin"]}
            },
            {
                "id": "tok-writer",
                "user": "writer",
                "hash": token_hash(writer_secret),
                "catalog": [],
                "grants": {"*": ["read", "write"]}
            }
        ]
    }))
    .await;
    let port = live.port();

    let (st, created_none, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "schemaless_g", "schema": "none"})),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 201, "{created_none}");

    let (st, orig_res, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Archived secret claim.",
                "category": "fact",
                "created_at": "2026-01-01T02:00:00+02:00",
                "structured_attributes": {"owner": "core", "anchorsKept": true},
                "properties": {
                    "archived": true,
                    "accessCount": 999,
                    "recurrence": {"count": 50},
                    "usage": {"delivered": 100},
                    "deleted": true,
                    "derived": "assembly",
                    "provenance": {"forged": true},
                    "safe_custom": "kept"
                }
            }]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{orig_res}");
    let orig_id = orig_res["results"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    let (st, orig_node, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{orig_id}"),
        None,
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        orig_node["properties"]["created"],
        json!("2026-01-01T00:00:00.000Z")
    );
    assert_eq!(orig_node["properties"]["safe_custom"], json!("kept"));
    assert_eq!(
        orig_node["properties"]["structuredAttributes"],
        json!({"owner": "core", "anchorsKept": true})
    );
    for forbidden in [
        "archived",
        "accessCount",
        "recurrence",
        "usage",
        "deleted",
        "derived",
        "provenance",
    ] {
        assert!(
            orig_node["properties"].get(forbidden).is_none(),
            "reserved property {forbidden} must be stripped: {orig_node}"
        );
    }

    let (st, archived_res, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "update_lifecycle",
                "target_id": orig_id,
                "status": "archived"
            }]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{archived_res}");

    let (st, replay_res, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Archived secret claim.",
                "category": "fact",
                "created_at": "2026-01-01T00:00:00.000Z"
            }]
        })),
        Some(writer_secret),
    )
    .await;
    assert_eq!(st, 200, "{replay_res}");
    let new_id = replay_res["results"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_ne!(
        new_id, orig_id,
        "write with archived memory's (content, created_at) must never overwrite/resurrect archived row"
    );

    let (st, still_archived, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{orig_id}"),
        None,
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(still_archived["properties"]["status"], json!("archived"));

    let (st, strip_res, _) = req(
        port,
        "POST",
        "/v1/graphs/schemaless_g/apply",
        Some(&json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "n1",
                    "type": "item",
                    "properties": {"name": "Alpha"},
                    "provenance": {
                        "derived": "assembly",
                        "field": "links",
                        "ontology_graph": "spoofed_onto",
                        "ontology_revision": 99,
                        "created_at": "2026-02-01T05:00:00+05:00",
                        "agent": "claude-code"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "n2",
                    "type": "item",
                    "properties": {"name": "Beta"}
                },
                {
                    "op": "add_edge",
                    "type": "rel",
                    "from": "$n1",
                    "to": "$n2",
                    "provenance": {
                        "derived": "assembly",
                        "field": "links",
                        "ontology_graph": "spoofed_onto",
                        "ontology_revision": 99
                    }
                }
            ]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{strip_res}");
    let n1_id = strip_res["results"][0]["id"].as_str().unwrap_or_default();
    let e1_id = strip_res["results"][2]["id"].as_str().unwrap_or_default();

    let (st, n1_got, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/schemaless_g/nodes/{n1_id}"),
        None,
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200);
    assert!(n1_got["provenance"].get("derived").is_none());
    assert!(n1_got["provenance"].get("field").is_none());
    assert!(n1_got["provenance"].get("ontology_graph").is_none());
    assert!(n1_got["provenance"].get("ontology_revision").is_none());
    assert_eq!(
        n1_got["provenance"]["created_at"],
        json!("2026-02-01T00:00:00.000Z")
    );
    assert_eq!(n1_got["provenance"]["agent"], json!("claude-code"));

    let (st, e1_got, _) = req(
        port,
        "GET",
        &format!("/v1/graphs/schemaless_g/edges/{e1_id}"),
        None,
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200);
    assert!(e1_got["provenance"].get("derived").is_none());
    assert!(e1_got["provenance"].get("field").is_none());
    assert!(e1_got["provenance"].get("ontology_graph").is_none());
    assert!(e1_got["provenance"].get("ontology_revision").is_none());

    let (st, derive_seed, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Diana owns the storage subsystem.",
                "category": "fact",
                "entity_ref": "person:diana"
            }]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{derive_seed}");

    let (st, explicit_diana, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "add_node",
                "type": "person",
                "condition": "if_absent_by_name",
                "properties": {"name": "Diana", "role": "architect"}
            }]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{explicit_diana}");
    assert_eq!(
        explicit_diana["results"][0]["kind"],
        json!("node_added"),
        "explicit add_node must not dedup onto ephemeral derived stub"
    );
    let diana_id = explicit_diana["results"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();

    let (st, diana_again, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "add_node",
                "type": "person",
                "condition": "if_absent_by_name",
                "properties": {"name": "  person:  diana  ", "role": "architect"}
            }]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{diana_again}");
    assert_eq!(diana_again["results"][0]["kind"], json!("deduplicated"));
    assert_eq!(diana_again["results"][0]["kept_id"], json!(diana_id));

    let window_batch = json!({
        "operations": [
            {
                "op": "write",
                "content": "Shared multi-window fact.",
                "category": "fact",
                "condition": "if_absent_by_hash",
                "valid_at": "2024-01-01T00:00:00.000Z",
                "invalid_at": "2024-06-01T00:00:00.000Z"
            },
            {
                "op": "write",
                "content": "Shared multi-window fact.",
                "category": "fact",
                "condition": "if_absent_by_hash",
                "valid_at": "2025-01-01T00:00:00.000Z"
            },
            {
                "op": "write",
                "content": "Future launch plan v2.",
                "category": "decision",
                "condition": "if_absent_by_hash",
                "valid_at": "2099-01-01T00:00:00.000Z"
            }
        ]
    });
    let (st, w1, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&window_batch),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{w1}");
    assert_eq!(w1["results"][0]["kind"], json!("written"));
    assert_eq!(w1["results"][1]["kind"], json!("written"));
    assert_eq!(w1["results"][2]["kind"], json!("written"));
    let hist_id = w1["results"][0]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let cur_id = w1["results"][1]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let fut_id = w1["results"][2]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert_ne!(hist_id, cur_id);

    let (st, w2, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&window_batch),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{w2}");
    assert_eq!(
        w2["results"][0],
        json!({"kind": "deduplicated", "kept_id": hist_id})
    );
    assert_eq!(
        w2["results"][1],
        json!({"kind": "deduplicated", "kept_id": cur_id})
    );
    assert_eq!(
        w2["results"][2],
        json!({"kind": "deduplicated", "kept_id": fut_id})
    );

    let (st, hist_after_cur, _) = req(
        port,
        "POST",
        "/v1/graphs/default/apply",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Shared multi-window fact.",
                "category": "fact",
                "condition": "if_absent_by_hash",
                "valid_at": "2023-01-01T00:00:00.000Z",
                "invalid_at": "2023-06-01T00:00:00.000Z"
            }]
        })),
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{hist_after_cur}");
    assert_eq!(
        hist_after_cur["results"][0]["kind"],
        json!("written"),
        "historical memory with distinct window must coexist with current memory of same content"
    );
}

#[tokio::test]
async fn update_lifecycle_pins_and_unpins_a_memory_in_place() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let apply = async |op: Value| {
        let body = json!({"operations": [op]});
        let (st, v, _) = req(port, "POST", "/v1/graphs/default/apply", Some(&body), None).await;
        (st, v)
    };
    let write = async |content: &str| {
        let (st, v) = apply(json!({"op": "write", "content": content, "category": "fact"})).await;
        assert_eq!(st, 200, "{v}");
        let id = v["results"][0]["id"].as_str().unwrap_or_default();
        id.to_owned()
    };
    let replaced = write("Deploys go out on Monday.").await;
    let current = write("Deploys go out on Tuesday.").await;
    let (st, v) = apply(json!({
        "op": "update_lifecycle",
        "target_id": replaced,
        "status": "superseded",
        "superseded_by": current,
        "cause": "correction"
    }))
    .await;
    assert_eq!(st, 200, "{v}");
    let pin = |id: &str, pinned: Value| json!({"op": "update_lifecycle", "target_id": id, "pinned": pinned});

    for (id, status) in [(&current, "active"), (&replaced, "superseded")] {
        let target = format!("/v1/graphs/default/nodes/{id}");
        let kept = async || {
            let (st, mut node, _) = req(port, "GET", &target, None, None).await;
            assert_eq!(st, 200, "{node}");
            let props = node["properties"].as_object_mut();
            let props = props.unwrap_or_else(|| panic!("{id} has no properties"));
            props.remove("updated");
            let pinned = props.remove("pinned") == Some(json!(true));
            (pinned, node)
        };
        let (_, before) = kept().await;
        let props = &before["properties"];
        assert_eq!(props["status"], json!(status), "{before}");
        if *id == replaced {
            assert_eq!(props["supersessionCause"], json!("correction"), "{before}");
            assert!(props["supersededAt"].is_string(), "{before}");
            assert!(before["invalid_at"].is_string(), "{before}");
        }
        for (pinned, changed) in [
            (false, false),
            (true, true),
            (true, false),
            (false, true),
            (false, false),
        ] {
            let (st, v) = apply(pin(id, json!(pinned))).await;
            assert_eq!(st, 200, "{v}");
            let res = &v["results"][0];
            assert_eq!(res["kind"], json!("lifecycle_updated"), "{v}");
            assert_eq!(res["id"], json!(id), "{v}");
            assert_eq!(res["changed"], json!(changed), "{pinned}: {v}");
            assert_eq!(kept().await, (pinned, before.clone()));
        }
    }

    for refused in [json!("yes"), Value::Null] {
        let (st, v) = apply(pin(&current, refused)).await;
        assert_eq!(st, 400, "{v}");
        assert!(v.to_string().contains("pinned"), "{v}");
    }
    live.stop().await;
}
