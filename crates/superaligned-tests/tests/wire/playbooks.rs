#![recursion_limit = "256"]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};
use superaligned_engine::core::access::{Access, GraphName, Lifecycle, Write, token_hash};
use superaligned_engine::core::compat::Env;
use superaligned_engine::core::temporal::{iso_instant, parse_instant};
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::service::config::parse_config;
use superaligned_engine::service::service::{
    ApplyRequest, BatchAddNodeOp, BatchOp, Clock, ConsolidateOptions, MemoryService, ServiceDeps,
};
use superaligned_engine::store::port::{RecallEventRecord, StorageLike};
use superaligned_engine::store::postgres::{PostgresOptions, open_postgres_storage};
use superaligned_engine::store::schema::{
    BASELINE_STATEMENTS, CREATE_SCHEMA_VERSION_TABLE, CURRENT_VERSION,
};
use superaligned_tests::http_bridge::{Parsed, exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

const ADMIN_TOK: &str = "adm-pb-111111111111111111111111111111111";
const ALPHA_RW_TOK: &str = "arw-pb-222222222222222222222222222222222";
const ALPHA_READ_TOK: &str = "ard-pb-333333333333333333333333333333333";
const DEFAULT_READ_TOK: &str = "drd-pb-444444444444444444444444444444444";

fn auth_extra() -> Value {
    json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "ada", "kind": "user", "name": "Ada"},
            {"id": "bob", "kind": "user", "name": "Bob"}
        ],
        "tokens": [
            {
                "id": "ada-admin",
                "user": "ada",
                "hash": token_hash(ADMIN_TOK),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "schema-admin", "erase"]},
                "revoked": false
            },
            {
                "id": "bob-alpha-rw",
                "user": "bob",
                "hash": token_hash(ALPHA_RW_TOK),
                "catalog": [],
                "grants": {"alpha": ["read", "write", "schema-admin"]},
                "revoked": false
            },
            {
                "id": "bob-alpha-read",
                "user": "bob",
                "hash": token_hash(ALPHA_READ_TOK),
                "catalog": [],
                "grants": {"alpha": ["read"]},
                "revoked": false
            },
            {
                "id": "bob-default-read",
                "user": "bob",
                "hash": token_hash(DEFAULT_READ_TOK),
                "catalog": [],
                "grants": {"default": ["read"]},
                "revoked": false
            }
        ]
    })
}

async fn start(extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("wire-playbooks-");
    let live = start_on(&dir, extra).await;
    (live, dir)
}

async fn start_on(dir: &TempDir, extra: Value) -> Booted {
    let mut raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        raw[k] = v.clone();
    }
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

async fn req(
    port: u16,
    token: Option<&str>,
    method: &str,
    target: &str,
    body: Option<Value>,
) -> Parsed {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    let body_str = match body {
        Some(v) => {
            headers.push(json!(["Content-Type", "application/json"]));
            v.to_string()
        }
        None => String::new(),
    };
    let spec = json!({
        "method": method,
        "target": target,
        "headers": headers,
        "body": body_str,
    });
    parse(&exchange(port, wire(&spec, &host)).await, &host)
}

async fn json_ok(
    port: u16,
    token: Option<&str>,
    method: &str,
    target: &str,
    body: Option<Value>,
) -> Value {
    let res = req(port, token, method, target, body).await;
    assert!(
        (200..300).contains(&res.status),
        "{method} {target} -> {}: {}",
        res.status,
        res.body
    );
    serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}: {}", res.body))
}

async fn mcp_call(port: u16, token: Option<&str>, name: &str, args: Value) -> Value {
    let rpc = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": name, "arguments": args }
    });
    let res = json_ok(port, token, "POST", "/mcp", Some(rpc)).await;
    assert!(res.get("error").is_none(), "mcp {name} failed: {res}");
    let text = res["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("missing mcp text: {res}"));
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

#[tokio::test]
async fn playbook_crud_cohesive_recall_staleness_report_mcp_and_delete() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "dep_mem",
                    "category": "fact",
                    "content": "Production database uses PostgreSQL 18 on port 5432.",
                    "workspace": "billing"
                },
                {
                    "op": "write",
                    "ref_id": "guard_mem",
                    "category": "principle",
                    "content": "Always run migrations inside a maintenance window to avoid table locks.",
                    "workspace": "billing"
                },
                {
                    "op": "add_node",
                    "ref_id": "pb1",
                    "type": "playbook",
                    "properties": {
                        "name": "Deploy Production Migration",
                        "intent": "Safely roll out PostgreSQL schema migrations in billing production",
                        "workspace": "billing",
                        "lifecycle": "active",
                        "success_count": 2
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "step",
                    "properties": {
                        "title": "Backup Database",
                        "action": "pg_dump --format=custom billing_prod > backup.dump",
                        "verify": "ls -lh backup.dump",
                        "on_failure": "Abort deploy and check disk space",
                        "order": 1
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s2",
                    "type": "step",
                    "properties": {
                        "title": "Apply Schema Migration",
                        "action": "sqlx migrate run --database-url $PROD_DB_URL",
                        "verify": "sqlx migrate info",
                        "order": 2
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb1", "to": "s1" },
                { "op": "add_edge", "type": "next", "from": "s1", "to": "s2" },
                { "op": "add_edge", "type": "guarded_by", "from": "s2", "to": "guard_mem" },
                { "op": "add_edge", "type": "depends_on", "from": "pb1", "to": "dep_mem" }
            ]
        })),
    )
    .await;

    let dep_id = applied["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("dep_id"))
        .to_owned();
    let pb_id = applied["results"][2]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id"))
        .to_owned();
    let step1_id = applied["results"][3]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("step1_id"))
        .to_owned();
    let step2_id = applied["results"][4]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("step2_id"))
        .to_owned();

    let listed = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?workspace=billing",
        None,
    )
    .await;
    assert_eq!(listed["enabled"], json!(true));
    assert_eq!(listed["summary"]["total"], json!(1));
    assert_eq!(listed["summary"]["active"], json!(1));
    assert_eq!(listed["summary"]["stale"], json!(0));
    assert_eq!(listed["summary"]["totalRuns"], json!(2));
    let pb = &listed["playbooks"][0];
    assert_eq!(pb["id"], json!(pb_id));
    assert_eq!(pb["nodeType"], json!("playbook"));
    assert_eq!(pb["name"], json!("Deploy Production Migration"));
    assert_eq!(pb["steps"].as_array().map(Vec::len), Some(2));
    assert_eq!(pb["steps"][0]["id"], json!(step1_id));
    assert_eq!(pb["steps"][1]["id"], json!(step2_id));
    assert_eq!(pb["steps"][1]["guards"].as_array().map(Vec::len), Some(1));
    assert_eq!(pb["dependencies"][0]["id"], json!(dep_id));
    assert_eq!(pb["dependencies"][0]["closed"], json!(false));

    let recalled = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I deploy a production migration in billing",
            "workspace": "billing",
            "agent": "cursor"
        })),
    )
    .await;
    let ctx = recalled["context"].as_str().unwrap_or_default();
    assert!(
        ctx.contains("[PLAYBOOK: Deploy Production Migration | VERIFIED 2× | workspace: billing]"),
        "{ctx}"
    );
    assert!(ctx.contains("1. Backup Database: pg_dump"), "{ctx}");
    assert!(
        ctx.contains("2. Apply Schema Migration: sqlx migrate run"),
        "{ctx}"
    );
    assert!(
        ctx.contains("guard: Always run migrations inside a maintenance window"),
        "{ctx}"
    );
    assert!(
        ctx.contains("on_failure: Abort deploy and check disk space"),
        "{ctx}"
    );
    assert_eq!(recalled["playbookIds"], json!([pb_id]));

    let unrelated = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "favorite sourdough starter hydration ratio",
            "workspace": "billing"
        })),
    )
    .await;
    assert!(unrelated.get("playbookIds").is_none(), "{unrelated}");
    assert!(
        !unrelated["context"]
            .as_str()
            .unwrap_or_default()
            .contains("[PLAYBOOK:"),
        "{unrelated}"
    );

    let toggled_off = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I deploy a production migration in billing",
            "workspace": "billing",
            "includePlaybooks": false
        })),
    )
    .await;
    assert!(toggled_off.get("playbookIds").is_none(), "{toggled_off}");
    assert!(
        !toggled_off["context"]
            .as_str()
            .unwrap_or_default()
            .contains("[PLAYBOOK:"),
        "{toggled_off}"
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [
                {
                    "op": "retract",
                    "target_id": dep_id,
                    "cause": "direct",
                    "reason": "migrated to PG 19"
                }
            ]
        })),
    )
    .await;

    let stale_list = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?workspace=billing",
        None,
    )
    .await;
    assert_eq!(stale_list["summary"]["stale"], json!(1));
    assert_eq!(stale_list["playbooks"][0]["lifecycle"], json!("stale"));
    assert!(
        stale_list["playbooks"][0]["staleReason"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Dependency changed:"),
        "{}",
        stale_list["playbooks"][0]
    );
    assert_eq!(
        stale_list["playbooks"][0]["dependencies"][0]["closed"],
        json!(true)
    );
    assert!(
        stale_list["playbooks"][0]["agents"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "cursor")),
        "{}",
        stale_list["playbooks"][0]["agents"]
    );

    let stale_recall = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "deploy production migration",
            "workspace": "billing"
        })),
    )
    .await;
    let stale_ctx = stale_recall["context"].as_str().unwrap_or_default();
    assert!(stale_ctx.contains("| STALE |"), "{stale_ctx}");
    assert!(stale_ctx.contains("⚠ Dependency changed:"), "{stale_ctx}");

    let fail_report = json_ok(
        port,
        None,
        "POST",
        &format!("/v1/internal/graphs/default/playbooks/{pb_id}/report"),
        Some(json!({
            "outcome": "failed",
            "agent": "codex",
            "sessionKey": "s-codex-7",
            "failedStepId": step2_id,
            "note": "Lock timeout during alter table",
            "guard": {
                "content": "Set lock_timeout = '5s' before running DDL migrations.",
                "recovery": "Run sqlx migrate revert and retry with lock_timeout"
            }
        })),
    )
    .await;
    assert_eq!(fail_report["ok"], json!(true));
    assert_eq!(fail_report["playbook"]["failureCount"], json!(1));
    assert_eq!(fail_report["playbook"]["lifecycle"], json!("stale"));
    assert_eq!(
        fail_report["playbook"]["staleReason"],
        json!("Lock timeout during alter table")
    );
    assert_eq!(
        fail_report["playbook"]["steps"][1]["guards"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        fail_report["playbook"]["steps"][1]["onFailure"],
        json!("Run sqlx migrate revert and retry with lock_timeout")
    );

    let mcp_ok = mcp_call(
        port,
        None,
        "playbook_report",
        json!({
            "id": pb_id,
            "outcome": "succeeded",
            "agent": "claude-code",
            "session_key": "s-claude-9"
        }),
    )
    .await;
    assert_eq!(mcp_ok["ok"], json!(true));
    let report_events = json_ok(
        port,
        None,
        "GET",
        &format!(
            "/v1/graphs/default/events?kind=playbook.failed,playbook.succeeded&target={pb_id}"
        ),
        None,
    )
    .await;
    let report_sessions: Vec<(String, String)> = report_events["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            (
                e["kind"].as_str().unwrap_or_default().to_owned(),
                e["sessionKey"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        report_sessions,
        vec![
            ("playbook.failed".to_owned(), "s-codex-7".to_owned()),
            ("playbook.succeeded".to_owned(), "s-claude-9".to_owned()),
        ],
        "{report_events}"
    );
    assert_eq!(mcp_ok["playbook"]["lifecycle"], json!("active"));
    assert_eq!(mcp_ok["playbook"]["successCount"], json!(3));
    assert!(mcp_ok["playbook"]["staleReason"].is_null());
    assert!(mcp_ok["playbook"]["lastVerifiedAt"].is_string());
    assert_eq!(mcp_ok["playbook"]["lastAgent"], json!("claude-code"));

    let pb2 = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "pb2",
                    "type": "playbook",
                    "properties": { "name": "Shared Step Playbook", "workspace": "billing" }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb2", "to": step2_id }
            ]
        })),
    )
    .await;
    let pb2_id = pb2["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb2_id"))
        .to_owned();

    let del = json_ok(
        port,
        None,
        "DELETE",
        &format!("/v1/internal/graphs/default/playbooks/{pb_id}"),
        None,
    )
    .await;
    assert_eq!(del, json!({ "ok": true, "id": pb_id }));

    let step1_gone = req(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{step1_id}"),
        None,
    )
    .await;
    assert_eq!(step1_gone.status, 404);

    let step2_kept = req(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{step2_id}"),
        None,
    )
    .await;
    assert_eq!(step2_kept.status, 200);

    let after_del = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?workspace=billing",
        None,
    )
    .await;
    assert_eq!(after_del["playbooks"].as_array().map(Vec::len), Some(1));
    assert_eq!(after_del["playbooks"][0]["id"], json!(pb2_id));

    live.stop().await;
}

#[tokio::test]
async fn recall_events_cross_harness_reuse_ledger() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let wrote = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "write",
                    "category": "decision",
                    "content": "Always compile engine workspace with locked cargo dependencies.",
                    "workspace": "superaligned"
                }
            ]
        })),
    )
    .await;
    let mem_id = wrote["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("mem_id"))
        .to_owned();

    let r1 = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how should we compile engine workspace with cargo dependencies",
            "workspace": "superaligned",
            "agent": "cursor"
        })),
    )
    .await;
    assert!(
        r1["includedMemories"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|m| m["id"] == mem_id)),
        "{r1}"
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how should we compile engine workspace with cargo dependencies",
            "workspace": "superaligned",
            "agent": "claude-code"
        })),
    )
    .await;

    let reuse = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&workspace=superaligned&limit=10",
        None,
    )
    .await;
    assert_eq!(reuse["graph"], json!("default"));
    assert_eq!(reuse["windowDays"], json!(7));
    assert_eq!(reuse["totals"]["recalls"], json!(2));
    assert!(
        reuse["totals"]["memoriesDelivered"].as_u64().unwrap_or(0) >= 2,
        "{reuse}"
    );
    assert!(
        reuse["totals"]["uniqueMemoriesRecalled"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "{reuse}"
    );
    assert_eq!(reuse["totals"]["crossHarnessReuses"], json!(1));
    assert_eq!(
        reuse["crossHarnessFlows"],
        json!([
            { "fromAgent": "claude-code", "toAgent": "cursor", "count": 1 }
        ])
    );
    assert_eq!(reuse["recentTransfers"].as_array().map(Vec::len), Some(1));
    assert_eq!(reuse["recentTransfers"][0]["memoryId"], json!(mem_id));
    assert_eq!(
        reuse["recentTransfers"][0]["fromAgent"],
        json!("claude-code")
    );
    assert_eq!(reuse["recentTransfers"][0]["toAgent"], json!("cursor"));
    assert_eq!(reuse["recentTransfers"][0]["nodeType"], json!("decision"));
    assert!(
        reuse["daily"]
            .as_array()
            .is_some_and(|d| d.len() == 1 && d[0]["crossHarnessReuses"] == 1),
        "{reuse}"
    );

    let path =
        "/v1/internal/graphs/default/reuse?days=7&workspace=superaligned&limit=10&quality=false";
    let plain = json_ok(port, None, "GET", path, None).await;
    let brief = json_ok(port, None, "GET", &format!("{path}&flows=false"), None).await;
    for total in [
        "recalls",
        "memoriesDelivered",
        "playbookRecalls",
        "activePlaybooks",
        "stalePlaybooks",
    ] {
        assert_eq!(brief["totals"][total], reuse["totals"][total], "{brief}");
    }
    assert_eq!(brief["byAgent"], reuse["byAgent"], "{brief}");
    assert_eq!(brief["daily"][0]["recalls"], json!(2), "{brief}");
    for skipped in ["crossHarnessFlows", "recentTransfers"] {
        assert_eq!(brief[skipped], json!([]), "{brief}");
        assert_eq!(plain[skipped], reuse[skipped], "{plain}");
    }
    assert_eq!(plain["daily"], reuse["daily"], "{plain}");

    live.stop().await;
}

#[tokio::test]
async fn internal_playbook_and_reuse_routes_enforce_graph_scopes() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();

    let _ = json_ok(
        port,
        Some(ADMIN_TOK),
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "alpha", "schema": "default" })),
    )
    .await;

    let created = json_ok(
        port,
        Some(ALPHA_RW_TOK),
        "POST",
        "/v1/graphs/alpha/apply",
        Some(json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "alpha",
                    "type": "playbook",
                    "properties": { "name": "Alpha Runbook" }
                },
                {
                    "op": "add_node",
                    "ref_id": "alpha_step",
                    "type": "step",
                    "properties": { "title": "Check", "action": "make check", "order": 1 }
                },
                { "op": "add_edge", "type": "starts_at", "from": "alpha", "to": "alpha_step" }
            ]
        })),
    )
    .await;
    let pb_id = created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id"))
        .to_owned();

    let ok_list = req(
        port,
        Some(ALPHA_READ_TOK),
        "GET",
        "/v1/internal/graphs/alpha/playbooks",
        None,
    )
    .await;
    assert_eq!(ok_list.status, 200);

    let ok_reuse = req(
        port,
        Some(ALPHA_READ_TOK),
        "GET",
        "/v1/internal/graphs/alpha/reuse",
        None,
    )
    .await;
    assert_eq!(ok_reuse.status, 200);

    let ro_report = req(
        port,
        Some(ALPHA_READ_TOK),
        "POST",
        &format!("/v1/internal/graphs/alpha/playbooks/{pb_id}/report"),
        Some(json!({ "outcome": "succeeded" })),
    )
    .await;
    assert_eq!(ro_report.status, 403);

    let ro_delete = req(
        port,
        Some(ALPHA_READ_TOK),
        "DELETE",
        &format!("/v1/internal/graphs/alpha/playbooks/{pb_id}"),
        None,
    )
    .await;
    assert_eq!(ro_delete.status, 403);

    let wrong_list = req(
        port,
        Some(DEFAULT_READ_TOK),
        "GET",
        "/v1/internal/graphs/alpha/playbooks",
        None,
    )
    .await;
    assert_eq!(wrong_list.status, 403);

    let wrong_reuse = req(
        port,
        Some(DEFAULT_READ_TOK),
        "GET",
        "/v1/internal/graphs/alpha/reuse",
        None,
    )
    .await;
    assert_eq!(wrong_reuse.status, 403);

    let rw_report = req(
        port,
        Some(ALPHA_RW_TOK),
        "POST",
        &format!("/v1/internal/graphs/alpha/playbooks/{pb_id}/report"),
        Some(json!({ "outcome": "succeeded" })),
    )
    .await;
    assert_eq!(rw_report.status, 200);

    let rw_delete = req(
        port,
        Some(ALPHA_RW_TOK),
        "DELETE",
        &format!("/v1/internal/graphs/alpha/playbooks/{pb_id}"),
        None,
    )
    .await;
    assert_eq!(rw_delete.status, 200);

    live.stop().await;
}

#[tokio::test]
async fn custom_agent_ontology_and_toggle_off() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "onto_ops", "schema": "metamodel" })),
    )
    .await;

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_ops/schema/import",
        Some(json!({
            "name": "ops_custom",
            "node_types": [
                { "name": "fact", "kind": "category", "fallback": true },
                {
                    "name": "service",
                    "kind": "entity",
                    "properties": [
                        { "name": "name", "value_type": "string", "required": true }
                    ]
                },
                {
                    "name": "runbook",
                    "role": "composite",
                    "extract": true,
                    "properties": [
                        { "name": "name", "value_type": "string", "required": true },
                        { "name": "intent", "value_type": "string" },
                        { "name": "severity", "value_type": "string" }
                    ]
                },
                {
                    "name": "stage",
                    "role": "composite_item",
                    "extract": true,
                    "properties": [
                        { "name": "title", "value_type": "string", "required": true },
                        { "name": "action", "value_type": "string", "required": true },
                        { "name": "timeout_sec", "value_type": "integer" }
                    ]
                }
            ],
            "edge_types": [
                { "name": "first_stage", "role": "entry", "domain": ["runbook"], "range": ["stage"] },
                { "name": "then", "role": "sequence", "domain": ["stage"], "range": ["stage"] },
                { "name": "requires", "role": "dependency" },
                { "name": "blocked_by", "role": "guard" }
            ]
        })),
    )
    .await;

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "ops", "schema": "onto_ops" })),
    )
    .await;

    let ont = json_ok(port, None, "GET", "/v1/graphs/ops/schema", None).await;
    let runbook_def = ont["node_types"]
        .as_array()
        .and_then(|arr| arr.iter().find(|n| n["name"] == "runbook"))
        .unwrap_or_else(|| panic!("runbook missing from ontology: {ont}"));
    assert_eq!(runbook_def["role"], json!("composite"));

    let created = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops/apply",
        Some(json!({
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "svc",
                    "type": "service",
                    "properties": { "name": "Redis Primary" }
                },
                {
                    "op": "add_node",
                    "ref_id": "rb",
                    "type": "runbook",
                    "properties": {
                        "name": "Failover Redis Cluster",
                        "intent": "Promote replica during Redis Primary outage",
                        "severity": "sev1"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "st1",
                    "type": "stage",
                    "properties": {
                        "title": "Check Replication Lag",
                        "action": "redis-cli info replication",
                        "timeout_sec": 30
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "st2",
                    "type": "stage",
                    "properties": {
                        "title": "Promote Replica",
                        "action": "redis-cli replicaof no one",
                        "timeout_sec": 60
                    }
                },
                { "op": "add_edge", "type": "first_stage", "from": "rb", "to": "st1" },
                { "op": "add_edge", "type": "then", "from": "st1", "to": "st2" },
                { "op": "add_edge", "type": "requires", "from": "rb", "to": "svc" }
            ]
        })),
    )
    .await;
    let svc_id = created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("svc_id"))
        .to_owned();
    let rb_id = created["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("rb_id"))
        .to_owned();

    let list = json_ok(port, None, "GET", "/v1/internal/graphs/ops/playbooks", None).await;
    assert_eq!(list["enabled"], json!(true));
    assert_eq!(list["schema"]["rootTypes"], json!(["runbook"]));
    assert_eq!(list["schema"]["itemTypes"], json!(["stage"]));
    assert_eq!(list["playbooks"][0]["nodeType"], json!("runbook"));
    assert_eq!(
        list["playbooks"][0]["customProperties"]["severity"],
        json!("sev1")
    );
    assert_eq!(list["playbooks"][0]["steps"][0]["nodeType"], json!("stage"));
    assert_eq!(
        list["playbooks"][0]["steps"][0]["customProperties"]["timeout_sec"],
        json!(30)
    );

    let recalled = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops/recalls",
        Some(json!({ "prompt": "failover redis cluster primary outage" })),
    )
    .await;
    let ctx = recalled["context"].as_str().unwrap_or_default();
    assert!(ctx.contains("[RUNBOOK: Failover Redis Cluster"), "{ctx}");
    assert!(
        ctx.contains("1. Check Replication Lag: redis-cli info replication"),
        "{ctx}"
    );
    assert!(
        ctx.contains("2. Promote Replica: redis-cli replicaof no one"),
        "{ctx}"
    );
    assert_eq!(recalled["playbookIds"], json!([rb_id]));

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops/apply",
        Some(json!({
            "operations": [
                { "op": "close_node", "id": svc_id }
            ]
        })),
    )
    .await;

    let stale_list = json_ok(port, None, "GET", "/v1/internal/graphs/ops/playbooks", None).await;
    assert_eq!(stale_list["playbooks"][0]["lifecycle"], json!("stale"));
    assert!(
        stale_list["playbooks"][0]["staleReason"]
            .as_str()
            .unwrap_or_default()
            .contains("Redis Primary"),
        "{}",
        stale_list["playbooks"][0]
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "onto_plain", "schema": "metamodel" })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_plain/schema/import",
        Some(json!({
            "name": "plain_only",
            "node_types": [
                { "name": "fact", "kind": "category", "fallback": true }
            ],
            "edge_types": []
        })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "plain", "schema": "onto_plain" })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "free", "schema": "none" })),
    )
    .await;

    for g in ["plain", "free"] {
        let disabled = json_ok(
            port,
            None,
            "GET",
            &format!("/v1/internal/graphs/{g}/playbooks"),
            None,
        )
        .await;
        assert_eq!(disabled["enabled"], json!(false), "{g}: {disabled}");
        assert!(disabled["schema"].is_null(), "{g}: {disabled}");
        assert_eq!(disabled["playbooks"], json!([]), "{g}: {disabled}");
    }

    live.stop().await;
}

#[tokio::test]
async fn v14_to_v16_migration_and_consolidate_dormancy_and_pruning() {
    let dir = temp_dir("pg-v14-migrate-");
    let raw_url = std::env::var("SUPERALIGNED_TEST_DATABASE_URL")
        .unwrap_or_else(|_| panic!("SUPERALIGNED_TEST_DATABASE_URL must be set"));
    let schema = dir.schema();

    let (client, conn) = tokio_postgres::connect(&raw_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(&format!(
            "drop schema if exists \"{schema}\" cascade; create schema \"{schema}\"; set search_path to \"{schema}\";"
        ))
        .await
        .unwrap_or_else(|e| panic!("create schema: {e}"));
    client
        .batch_execute(CREATE_SCHEMA_VERSION_TABLE)
        .await
        .unwrap_or_else(|e| panic!("schema_version: {e}"));
    for stmt in &BASELINE_STATEMENTS[..27] {
        client
            .batch_execute(stmt)
            .await
            .unwrap_or_else(|e| panic!("v14 stmt: {e}"));
    }
    let ident = "00000000-0000-4000-8000-000000000014";
    client
        .execute(
            "insert into schema_version(singleton, version, identity) values (true, 14, $1::text::uuid)",
            &[&ident],
        )
        .await
        .unwrap_or_else(|e| panic!("seed v14: {e}"));

    let store = open_postgres_storage(PostgresOptions {
        url: dir.database_url(),
        schema: None,
        pool_max: Some(4),
    })
    .await
    .unwrap_or_else(|e| panic!("migrate 14->15: {e}"));

    assert_eq!(
        store.storage().schema_version().await.ok(),
        Some(Some((
            i64::from(CURRENT_VERSION),
            i64::from(CURRENT_VERSION),
        )))
    );

    let t0_ms = parse_instant("2026-01-01T00:00:00.000Z").unwrap_or(0.0);
    let clock_ms = Arc::new(AtomicU64::new(t0_ms as u64));
    let c1 = Arc::clone(&clock_ms);
    let c2 = Arc::clone(&clock_ms);
    let clock = Clock {
        now: Arc::new(move || {
            let ms = c1.load(Ordering::SeqCst) as f64;
            iso_instant(ms).unwrap_or_else(|| "2026-01-01T00:00:00.000Z".to_owned())
        }),
        wall_ms: Arc::new(move || c2.load(Ordering::SeqCst) as f64),
        mono_ms: Arc::new(|| 0.0),
    };

    let storage = Arc::new(store.storage());
    let cfg = parse_config(&json!({ "database_url": dir.database_url() }), &Env::new())
        .unwrap_or_else(|e| panic!("{e:?}"));
    let mut deps = ServiceDeps::new(cfg, Arc::clone(&storage));
    deps.clock = clock;
    let svc = MemoryService::open(deps).unwrap_or_else(|e| panic!("{e}"));

    let access = Access::full("tester");
    let graph = GraphName::default();
    let write_p = access
        .permit::<Write>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));
    let lc_p = access
        .permit::<Lifecycle>(&graph)
        .unwrap_or_else(|e| panic!("{e}"));

    let mut pb_props = Map::new();
    pb_props.insert("name".to_owned(), json!("Dormant Candidate"));
    pb_props.insert("lifecycle".to_owned(), json!("active"));
    pb_props.insert("success_count".to_owned(), json!(1));

    let applied = svc
        .apply_batch(
            Some(write_p),
            Some(lc_p),
            &ApplyRequest {
                idempotency_key: None,
                session_key: None,
                agent: Some("claude-code".to_owned()),
                operations: vec![BatchOp::AddNode(BatchAddNodeOp {
                    ref_id: None,
                    kind: "playbook".to_owned(),
                    properties: pb_props,
                    valid_at: None,
                    invalid_at: None,
                    provenance: Map::new(),
                    ..BatchAddNodeOp::default()
                })],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let pb_id = match &applied.results[0] {
        superaligned_engine::service::service::BatchOpResult::NodeAdded { id, .. } => id.clone(),
        other => panic!("unexpected result: {other:?}"),
    };

    storage
        .record_recall_event(&RecallEventRecord {
            at_iso: "2026-01-01T00:00:00.000Z".to_owned(),
            actor: "tester".to_owned(),
            agent: Some("cursor".to_owned()),
            session_key: None,
            workspace: Some("billing".to_owned()),
            memory_ids: vec!["m-old".to_owned()],
            playbook_ids: vec![pb_id.clone()],
            telemetry: Some(json!({"tokensInjected": 42, "vectorUsed": false})),
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let persisted = client
        .query_one(
            "select (telemetry->>'tokensInjected')::bigint from recall_events where 'm-old' = any(memory_ids)",
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("telemetry column: {e}"));
    assert_eq!(persisted.get::<_, i64>(0), 42);

    let t1_ms = parse_instant("2026-04-10T00:00:00.000Z").unwrap_or(0.0);
    clock_ms.store(t1_ms as u64, Ordering::SeqCst);

    let report = svc
        .consolidate(
            access
                .permit::<Write>(&graph)
                .unwrap_or_else(|e| panic!("{e}")),
            Some(
                access
                    .permit::<Lifecycle>(&graph)
                    .unwrap_or_else(|e| panic!("{e}")),
            ),
            ConsolidateOptions::default(),
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(report.dormant_marked >= 1, "{report:?}");

    let updated = storage
        .node_by_id(&pb_id, None)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("playbook missing"));
    assert_eq!(updated.properties["lifecycle"], json!("dormant"));

    let remaining_events = storage
        .recall_events_since("2025-01-01T00:00:00.000Z", None)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(remaining_events.is_empty(), "{remaining_events:?}");

    let _ = store.close().await;
}

#[tokio::test]
async fn budget_starvation_reserves_playbook_budget_and_renders_stale_warning_first() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let mut ops: Vec<Value> = (0..35)
        .map(|i| {
            json!({
                "op": "write",
                "category": "procedure",
                "origin": "explicit",
                "content": format!("Legacy dev environment bootstrap step variant {i}: configure local env vars, export legacy dev flags, verify bootstrap scripts, and inspect docker socket permissions for legacy dev setup."),
                "workspace": "superaligned"
            })
        })
        .collect();
    ops.push(json!({
        "op": "add_node",
        "ref_id": "pb_legacy",
        "type": "playbook",
        "properties": {
            "name": "Legacy Dev Setup",
            "intent": "Bootstrap the legacy dev environment cleanly",
            "workspace": "superaligned",
            "lifecycle": "stale",
            "stale_reason": "Docker compose moved to infra/compose.yml"
        }
    }));
    ops.push(json!({
        "op": "add_node",
        "ref_id": "ls1",
        "type": "step",
        "properties": {
            "title": "Start Legacy Compose",
            "action": "docker compose -f infra/compose.yml up -d",
            "verify": "docker compose ps",
            "order": 1
        }
    }));
    ops.push(json!({
        "op": "add_node",
        "ref_id": "ls2",
        "type": "step",
        "properties": {
            "title": "Seed Legacy Fixtures",
            "action": "cargo run --bin seed-legacy-dev",
            "order": 2
        }
    }));
    ops.push(json!({ "op": "add_edge", "type": "starts_at", "from": "pb_legacy", "to": "ls1" }));
    ops.push(json!({ "op": "add_edge", "type": "next", "from": "ls1", "to": "ls2" }));

    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({ "agent": "claude-code", "operations": ops })),
    )
    .await;
    let pb_id = applied["results"][35]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id"))
        .to_owned();

    let recalled = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I bootstrap the legacy dev environment",
            "workspace": "superaligned",
            "budgetTokens": 800,
            "withMemories": true
        })),
    )
    .await;
    assert_eq!(recalled["playbookIds"], json!([pb_id]), "{recalled}");
    let ctx = recalled["context"].as_str().unwrap_or_default();
    assert!(
        ctx.starts_with("[PLAYBOOK: Legacy Dev Setup | STALE | workspace: superaligned]"),
        "expected playbook first at byte 0, got:\n{ctx}"
    );
    assert!(
        ctx.contains("⚠ Docker compose moved to infra/compose.yml — verify before running"),
        "{ctx}"
    );
    let pb_pos = ctx.find("[PLAYBOOK:").unwrap_or(usize::MAX);
    let mem_pos = ctx.find("## Relevant memories").unwrap_or(usize::MAX);
    assert!(pb_pos < mem_pos, "playbook must precede memories:\n{ctx}");
    assert!(
        recalled["includedMemories"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "{recalled}"
    );
    assert!(
        recalled["telemetry"]["tokensInjected"]
            .as_u64()
            .unwrap_or(u64::MAX)
            <= 800,
        "{recalled}"
    );
    let inline_pbs = recalled["playbooks"]
        .as_array()
        .unwrap_or_else(|| panic!("expected inline playbooks: {recalled}"));
    assert_eq!(inline_pbs.len(), 1);
    assert_eq!(inline_pbs[0]["id"], json!(pb_id));
    assert_eq!(inline_pbs[0]["nodeType"], json!("playbook"));
    assert_eq!(inline_pbs[0]["name"], json!("Legacy Dev Setup"));
    assert_eq!(inline_pbs[0]["lifecycle"], json!("stale"));
    assert_eq!(
        inline_pbs[0]["staleReason"],
        json!("Docker compose moved to infra/compose.yml")
    );
    assert!(
        inline_pbs[0]["context"]
            .as_str()
            .unwrap_or_default()
            .contains("⚠ Docker compose moved to infra/compose.yml"),
        "{}",
        inline_pbs[0]
    );

    let no_ctx = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I bootstrap the legacy dev environment",
            "workspace": "superaligned",
            "budgetTokens": 800,
            "includeContext": false,
            "withMemories": true
        })),
    )
    .await;
    assert_eq!(no_ctx["context"], json!(""));
    assert_eq!(no_ctx["playbookIds"], json!([pb_id]));
    assert_eq!(no_ctx["playbooks"][0]["id"], json!(pb_id));

    let tiny = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I bootstrap the legacy dev environment",
            "workspace": "superaligned",
            "budgetTokens": 80
        })),
    )
    .await;
    assert!(tiny.get("playbookIds").is_none(), "{tiny}");
    assert!(
        !tiny["context"]
            .as_str()
            .unwrap_or_default()
            .contains("[PLAYBOOK:"),
        "{tiny}"
    );
    assert_eq!(tiny["truncated"], json!(true));

    live.stop().await;
}

#[tokio::test]
async fn precision_gate_blocks_false_positives_single_words_step_only_and_second_slot_pollution() {
    let (live, dir) = start(json!({})).await;
    let port = live.port();

    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "pb_mig",
                    "type": "playbook",
                    "properties": {
                        "name": "Deploy Production Migration",
                        "intent": "Roll out PostgreSQL schema migrations in superaligned production",
                        "workspace": "superaligned",
                        "lifecycle": "active",
                        "success_count": 4
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "m1",
                    "type": "step",
                    "properties": {
                        "title": "Run Migration Container",
                        "action": "docker run --rm migrate-image sqlx migrate run",
                        "order": 1
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_mig", "to": "m1" },
                {
                    "op": "add_node",
                    "ref_id": "pb_int",
                    "type": "playbook",
                    "properties": {
                        "name": "Integration Harness Suite",
                        "intent": "Verify superaligned end to end workflows against staging",
                        "workspace": "superaligned",
                        "lifecycle": "active",
                        "success_count": 2
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "i1",
                    "type": "step",
                    "properties": {
                        "title": "Start Ephemeral Container",
                        "action": "docker container run -d postgres:18-alpine",
                        "order": 1
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_int", "to": "i1" },
                {
                    "op": "add_node",
                    "ref_id": "pb_pg",
                    "type": "playbook",
                    "properties": {
                        "name": "Reset Local Postgres",
                        "intent": "Recreate disposable postgres container for superaligned benchmarks",
                        "workspace": "superaligned",
                        "lifecycle": "active",
                        "success_count": 1
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "p1",
                    "type": "step",
                    "properties": {
                        "title": "Drop And Recreate",
                        "action": "docker rm -f bench-pg && docker run -d postgres:18-alpine",
                        "order": 1
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_pg", "to": "p1" },
                {
                    "op": "add_node",
                    "ref_id": "pb_deploy_other",
                    "type": "playbook",
                    "properties": {
                        "name": "Deploy Marketing Static Site",
                        "intent": "Build and upload superaligned docs bundle to CDN",
                        "workspace": "superaligned",
                        "lifecycle": "active",
                        "success_count": 1
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "d1",
                    "type": "step",
                    "properties": {
                        "title": "Upload Assets",
                        "action": "aws s3 sync dist s3://marketing",
                        "order": 1
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_deploy_other", "to": "d1" }
            ]
        })),
    )
    .await;
    let pb_mig_id = applied["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_mig_id"))
        .to_owned();

    for fp_prompt in [
        "add unit test for pagination helper",
        "why is postgres query slow on user table",
        "debug docker container network timeout",
        "test",
        "setup",
        "postgres",
        "deploy",
        "refactor superaligned error handling",
    ] {
        let res = json_ok(
            port,
            None,
            "POST",
            "/v1/recalls",
            Some(json!({
                "prompt": fp_prompt,
                "workspace": "superaligned"
            })),
        )
        .await;
        assert!(
            res.get("playbookIds").is_none(),
            "expected 0 playbooks for {fp_prompt:?}, got: {res}"
        );
    }

    let focused = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "deploy production schema migration",
            "workspace": "superaligned"
        })),
    )
    .await;
    assert_eq!(focused["playbookIds"], json!([pb_mig_id]), "{focused}");
    let second = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "deploy production migration docker run migrate container then reset local postgres container",
            "workspace": "superaligned",
            "sessionKey": "s-gate"
        })),
    )
    .await;
    assert_eq!(second["playbookIds"], json!([pb_mig_id]), "{second}");
    let _ = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7",
        None,
    )
    .await;
    let raw_url = std::env::var("SUPERALIGNED_TEST_DATABASE_URL")
        .unwrap_or_else(|_| panic!("SUPERALIGNED_TEST_DATABASE_URL must be set"));
    let (client, conn) = tokio_postgres::connect(&raw_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let gated = client
        .query_one(
            &format!(
                "select (telemetry->>'filteredByRatioGate')::bigint from \"{}\".recall_events where session_key = 's-gate'",
                dir.schema()
            ),
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("ratio gate telemetry: {e}"));
    assert_eq!(gated.get::<_, i64>(0), 1);

    live.stop().await;
}

#[tokio::test]
async fn guard_dedup_deep_chain_delete_and_batch_staleness() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let guard_setup = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [
                {
                    "op": "write",
                    "ref_id": "g_shared",
                    "category": "principle",
                    "content": "Never run cluster failover during snapshot compaction.",
                    "workspace": "infra"
                },
                {
                    "op": "write",
                    "ref_id": "g_step_only",
                    "category": "principle",
                    "content": "Confirm quorum health before draining primary shard.",
                    "workspace": "infra"
                },
                {
                    "op": "add_node",
                    "ref_id": "pb_g",
                    "type": "playbook",
                    "properties": {
                        "name": "Cluster Failover Protocol",
                        "intent": "Execute cluster failover across infra shards",
                        "workspace": "infra",
                        "lifecycle": "active"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "gs1",
                    "type": "step",
                    "properties": {
                        "title": "Drain Primary Shard",
                        "action": "clusterctl drain --primary",
                        "order": 1
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_g", "to": "gs1" },
                { "op": "add_edge", "type": "guarded_by", "from": "pb_g", "to": "g_shared" },
                { "op": "add_edge", "type": "guarded_by", "from": "gs1", "to": "g_shared" },
                { "op": "add_edge", "type": "guarded_by", "from": "gs1", "to": "g_step_only" }
            ]
        })),
    )
    .await;
    assert!(guard_setup["results"][2]["id"].is_string());

    let recalled = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "execute cluster failover protocol",
            "workspace": "infra"
        })),
    )
    .await;
    let ctx = recalled["context"].as_str().unwrap_or_default();
    let pb_block = ctx.split("\n\n---\n\n").next().unwrap_or(ctx);
    assert_eq!(
        pb_block
            .matches("Never run cluster failover during snapshot compaction.")
            .count(),
        1,
        "root guard should not repeat on child step:\n{pb_block}"
    );
    assert_eq!(
        pb_block
            .matches("Confirm quorum health before draining primary shard.")
            .count(),
        1,
        "step-specific guard should appear once:\n{pb_block}"
    );

    let mut deep_ops: Vec<Value> = vec![json!({
        "op": "add_node",
        "ref_id": "pb_deep",
        "type": "playbook",
        "properties": {
            "name": "Twenty Step Deep Chain",
            "workspace": "deepws"
        }
    })];
    for i in 1..=20 {
        deep_ops.push(json!({
            "op": "add_node",
            "ref_id": format!("ds{i}"),
            "type": "step",
            "properties": {
                "title": format!("Step {i}"),
                "action": format!("echo step-{i}"),
                "order": i
            }
        }));
    }
    deep_ops.push(json!({ "op": "add_edge", "type": "starts_at", "from": "pb_deep", "to": "ds1" }));
    for i in 1..20 {
        deep_ops.push(json!({
            "op": "add_edge",
            "type": "next",
            "from": format!("ds{i}"),
            "to": format!("ds{}", i + 1)
        }));
    }
    let deep_res = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({ "operations": deep_ops })),
    )
    .await;
    let deep_pb_id = deep_res["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("deep_pb_id"))
        .to_owned();
    let deep_step_ids: Vec<String> = (1..=20)
        .map(|i| {
            deep_res["results"][i]["id"]
                .as_str()
                .unwrap_or_else(|| panic!("step {i}"))
                .to_owned()
        })
        .collect();

    let del = json_ok(
        port,
        None,
        "DELETE",
        &format!("/v1/internal/graphs/default/playbooks/{deep_pb_id}"),
        None,
    )
    .await;
    assert_eq!(del, json!({ "ok": true, "id": deep_pb_id }));

    for (idx, sid) in deep_step_ids.iter().enumerate() {
        let step_resp = req(
            port,
            None,
            "GET",
            &format!("/v1/graphs/default/nodes/{sid}"),
            None,
        )
        .await;
        assert_eq!(
            step_resp.status,
            404,
            "step {} ({sid}) leaked as orphan",
            idx + 1
        );
    }

    let mut batch_stale_ops: Vec<Value> = vec![json!({
        "op": "write",
        "ref_id": "shared_dep",
        "category": "fact",
        "content": "Shared auth service listens on port 9090.",
        "workspace": "batchws"
    })];
    for i in 0..5 {
        batch_stale_ops.push(json!({
            "op": "add_node",
            "ref_id": format!("pb_s{i}"),
            "type": "playbook",
            "properties": {
                "name": format!("Auth Dependent Playbook {i}"),
                "workspace": "batchws",
                "lifecycle": "active"
            }
        }));
        batch_stale_ops.push(json!({
            "op": "add_edge",
            "type": "depends_on",
            "from": format!("pb_s{i}"),
            "to": "shared_dep"
        }));
        batch_stale_ops.push(json!({
            "op": "add_node",
            "ref_id": format!("pb_s{i}_step"),
            "type": "step",
            "properties": { "title": "Call auth", "action": format!("curl auth/{i}"), "order": 1 }
        }));
        batch_stale_ops.push(json!({
            "op": "add_edge",
            "type": "starts_at",
            "from": format!("pb_s{i}"),
            "to": format!("pb_s{i}_step")
        }));
    }
    let batch_res = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({ "operations": batch_stale_ops })),
    )
    .await;
    let dep_id = batch_res["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("shared_dep"))
        .to_owned();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [
                {
                    "op": "retract",
                    "target_id": dep_id,
                    "cause": "direct",
                    "reason": "auth port moved to 9091"
                }
            ]
        })),
    )
    .await;

    let stale_list = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?workspace=batchws",
        None,
    )
    .await;
    assert_eq!(stale_list["summary"]["total"], json!(5));
    assert_eq!(stale_list["summary"]["stale"], json!(5));
    assert_eq!(stale_list["summary"]["active"], json!(0));

    live.stop().await;
}

#[tokio::test]
async fn default_hook_budget_600_fits_four_step_playbook_small_budgets_compact_tiny_budgets_drop() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "guard_sign",
                    "category": "principle",
                    "content": "Never skip ad-hoc codesign on macOS Apple Silicon after overwriting local binaries or launchd sends SIGKILL.",
                    "workspace": "superaligned"
                },
                {
                    "op": "write",
                    "ref_id": "dep_port",
                    "category": "fact",
                    "content": "Local superaligned engine listens on port 7433 and superaligned-worker listens on port 7434 on macOS.",
                    "workspace": "superaligned"
                },
                {
                    "op": "write",
                    "ref_id": "flat_tip",
                    "category": "procedure",
                    "origin": "explicit",
                    "content": "Verify local superaligned reinstall health endpoints before restarting editor hooks on macOS.",
                    "workspace": "superaligned"
                },
                {
                    "op": "add_node",
                    "ref_id": "pb_reinstall",
                    "type": "playbook",
                    "properties": {
                        "name": "Reinstall Local Superaligned Binaries on macOS",
                        "intent": "Rebuild, codesign, and restart local superaligned binaries cleanly on macOS Apple Silicon",
                        "workspace": "superaligned",
                        "lifecycle": "active",
                        "success_count": 3
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "rs1",
                    "type": "step",
                    "properties": {
                        "title": "Build Release Workspace And Worker",
                        "action": "cargo build --release --locked --bin superaligned --bin superaligned-engine && cargo build --release --manifest-path workers/default/Cargo.toml",
                        "verify": "ls -lh target/release/superaligned* workers/default/target/release/superaligned-worker",
                        "on_failure": "Run cargo check --workspace --locked to fix compile errors first",
                        "order": 1
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "rs2",
                    "type": "step",
                    "properties": {
                        "title": "Stop Launchd Services",
                        "action": "launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/ai.superaligned.*.plist",
                        "verify": "pgrep -fl superaligned || true",
                        "on_failure": "Wait 2s and verify ports 7433 and 7434 are closed via lsof",
                        "order": 2
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "rs3",
                    "type": "step",
                    "properties": {
                        "title": "Install And Codesign Binaries",
                        "action": "install -m 755 target/release/superaligned target/release/superaligned-engine workers/default/target/release/superaligned-worker ~/.local/bin/ && codesign --force --sign - ~/.local/bin/superaligned*",
                        "verify": "codesign --verify ~/.local/bin/superaligned-worker && superaligned --version",
                        "on_failure": "Remove stale ~/.local/bin/superaligned* files first then re-copy and re-sign",
                        "order": 3
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "rs4",
                    "type": "step",
                    "properties": {
                        "title": "Bootstrap Services And Verify Health",
                        "action": "launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/ai.superaligned.engine.plist ~/Library/LaunchAgents/ai.superaligned.worker.plist",
                        "verify": "curl -sf http://127.0.0.1:7433/v1/health && curl -sf http://127.0.0.1:7434/healthz",
                        "on_failure": "Inspect ~/Library/Logs/superaligned-worker.err.log for startup errors",
                        "order": 4
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_reinstall", "to": "rs1" },
                { "op": "add_edge", "type": "next", "from": "rs1", "to": "rs2" },
                { "op": "add_edge", "type": "next", "from": "rs2", "to": "rs3" },
                { "op": "add_edge", "type": "next", "from": "rs3", "to": "rs4" },
                { "op": "add_edge", "type": "guarded_by", "from": "rs3", "to": "guard_sign" },
                { "op": "add_edge", "type": "depends_on", "from": "pb_reinstall", "to": "dep_port" }
            ]
        })),
    )
    .await;
    let pb_id = applied["results"][3]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id"))
        .to_owned();

    let recalled_600 = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I reinstall local superaligned binaries on macos",
            "workspace": "superaligned",
            "budgetTokens": 600,
            "withMemories": true
        })),
    )
    .await;
    assert_eq!(
        recalled_600["playbookIds"],
        json!([pb_id]),
        "4-step playbook must fit in 600-token hook budget: {recalled_600}"
    );
    let pb_ctx = recalled_600["playbooks"][0]["context"]
        .as_str()
        .unwrap_or_default();
    assert!(
        pb_ctx.chars().count() >= 1_400 && pb_ctx.chars().count() <= 1_920,
        "expected realistic 1,400..=1,920 char 4-step playbook, got {} chars:\n{pb_ctx}",
        pb_ctx.chars().count()
    );
    assert!(pb_ctx.contains("1. Build Release Workspace"), "{pb_ctx}");
    assert!(
        pb_ctx.contains("4. Bootstrap Services And Verify Health"),
        "{pb_ctx}"
    );
    assert!(
        pb_ctx.contains("guard: Never skip ad-hoc codesign"),
        "{pb_ctx}"
    );
    assert!(
        recalled_600["includedMemories"]
            .as_array()
            .is_some_and(|arr| !arr.is_empty()),
        "top flat memory should still fit alongside playbook at budgetTokens=600: {recalled_600}"
    );
    let full_ctx = recalled_600["context"].as_str().unwrap_or_default();
    assert!(
        full_ctx.starts_with("[PLAYBOOK: Reinstall Local Superaligned Binaries on macOS"),
        "{full_ctx}"
    );
    assert!(full_ctx.contains("## Relevant memories"), "{full_ctx}");
    assert!(
        recalled_600["telemetry"]["tokensInjected"]
            .as_u64()
            .unwrap_or(u64::MAX)
            <= 600,
        "{recalled_600}"
    );

    let small = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I reinstall local superaligned binaries on macos",
            "workspace": "superaligned",
            "budgetTokens": 250,
            "withMemories": true
        })),
    )
    .await;
    assert_eq!(small["playbookIds"], json!([pb_id]), "{small}");
    assert_eq!(small["truncated"], json!(true), "{small}");
    let compact = small["playbooks"][0]["context"]
        .as_str()
        .unwrap_or_default();
    for title in [
        "[PLAYBOOK: Reinstall Local Superaligned Binaries on macOS",
        "Intent: Rebuild, codesign",
        "1. Build Release Workspace And Worker",
        "4. Bootstrap Services And Verify Health",
    ] {
        assert!(compact.contains(title), "missing {title}:\n{compact}");
    }
    assert!(
        compact.contains(&format!("superaligned playbooks show {pb_id}")),
        "{compact}"
    );
    assert!(
        !compact.contains("cargo build") && !compact.contains("verify:"),
        "{compact}"
    );

    let small_no_context = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how do I reinstall local superaligned binaries on macos",
            "workspace": "superaligned",
            "budgetTokens": 250,
            "withMemories": true,
            "includeContext": false
        })),
    )
    .await;
    assert_eq!(
        small_no_context["playbookIds"],
        json!([pb_id]),
        "{small_no_context}"
    );
    let full_no_ctx = small_no_context["playbooks"][0]["context"]
        .as_str()
        .unwrap_or_default();
    assert!(
        full_no_ctx.contains("cargo build") && full_no_ctx.contains("verify:"),
        "{full_no_ctx}"
    );
    assert!(!full_no_ctx.contains("Steps abbreviated:"), "{full_no_ctx}");

    for tiny_budget in [60, 100] {
        let tiny = json_ok(
            port,
            None,
            "POST",
            "/v1/recalls",
            Some(json!({
                "prompt": "how do I reinstall local superaligned binaries on macos",
                "workspace": "superaligned",
                "budgetTokens": tiny_budget,
                "withMemories": true
            })),
        )
        .await;
        assert!(
            tiny.get("playbookIds").is_none(),
            "expected atomic drop at budgetTokens={tiny_budget}: {tiny}"
        );
        let tiny_ctx = tiny["context"].as_str().unwrap_or_default();
        assert!(
            !tiny_ctx.contains("[PLAYBOOK:") && !tiny_ctx.contains("1. Build Release Workspace"),
            "no partial playbook steps allowed at budgetTokens={tiny_budget}: {tiny_ctx}"
        );
        assert_eq!(tiny["truncated"], json!(true), "budgetTokens={tiny_budget}");
    }

    live.stop().await;
}

fn migration_playbook_ops(prefix: &str, workspace: &str, name: &str) -> Vec<Value> {
    let titles = [
        "Snapshot Postgres Database",
        "Dry Run Schema Migration",
        "Apply Schema Migration",
        "Verify Schema Version",
        "Announce Migration Completion",
    ];
    let mut ops = vec![
        json!({
            "op": "write",
            "ref_id": format!("{prefix}_guard"),
            "category": "principle",
            "content": "Never run destructive schema migrations without a fresh verified postgres backup.",
            "workspace": workspace
        }),
        json!({
            "op": "add_node",
            "ref_id": format!("{prefix}_pb"),
            "type": "playbook",
            "properties": {
                "name": name,
                "intent": "Roll a postgres schema migration to production without downtime",
                "workspace": workspace,
                "lifecycle": "active",
                "success_count": 2
            }
        }),
    ];
    for (idx, title) in titles.iter().enumerate() {
        let n = idx + 1;
        ops.push(json!({
            "op": "add_node",
            "ref_id": format!("{prefix}_s{n}"),
            "type": "step",
            "properties": {
                "title": title,
                "action": format!("./scripts/migrate.sh step-{n} --env production --confirm"),
                "verify": format!("./scripts/check-migration.sh step-{n}"),
                "on_failure": format!("./scripts/rollback.sh step-{n}"),
                "order": n
            }
        }));
    }
    ops.push(json!({ "op": "add_edge", "type": "starts_at", "from": format!("{prefix}_pb"), "to": format!("{prefix}_s1") }));
    for n in 1..5 {
        ops.push(json!({ "op": "add_edge", "type": "next", "from": format!("{prefix}_s{n}"), "to": format!("{prefix}_s{}", n + 1) }));
    }
    ops.push(json!({ "op": "add_edge", "type": "guarded_by", "from": format!("{prefix}_s3"), "to": format!("{prefix}_guard") }));
    ops
}

#[tokio::test]
async fn playbook_match_enforces_strict_workspace_and_admits_globals() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let mut ops = migration_playbook_ops(
        "pf",
        "superaligned-platform",
        "Production Postgres Schema Migration",
    );
    ops.extend(migration_playbook_ops(
        "grp",
        "openclaw:group:chat:team",
        "Group Postgres Schema Migration",
    ));
    ops.push(json!({
        "op": "add_node",
        "ref_id": "glb_pb",
        "type": "playbook",
        "properties": {
            "name": "Global Release Checklist",
            "intent": "Verify changelog and release tag before publishing",
            "lifecycle": "active"
        }
    }));
    ops.push(json!({
        "op": "add_node",
        "ref_id": "glb_s1",
        "type": "step",
        "properties": {
            "title": "Check Changelog",
            "action": "git log -n 10 --oneline",
            "order": 1
        }
    }));
    ops.push(json!({ "op": "add_edge", "type": "starts_at", "from": "glb_pb", "to": "glb_s1" }));
    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({ "agent": "claude-code", "operations": ops })),
    )
    .await;
    let pb_id = applied["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb id: {applied}"))
        .to_owned();
    let glb_id = applied["results"]
        .as_array()
        .and_then(|arr| arr.iter().find(|r| r["ref_id"] == "glb_pb"))
        .and_then(|r| r["id"].as_str())
        .unwrap_or_else(|| panic!("glb_pb id: {applied}"))
        .to_owned();

    let recall = |workspace: &'static str, prompt: &'static str, strict: bool| async move {
        json_ok(
            port,
            None,
            "POST",
            "/v1/recalls",
            Some(json!({
                "prompt": prompt,
                "workspace": workspace,
                "strictWorkspace": strict,
                "budgetTokens": 1200,
                "withMemories": true
            })),
        )
        .await
    };

    let same_ws = recall(
        "superaligned-platform",
        "roll the production postgres schema migration",
        true,
    )
    .await;
    assert_eq!(same_ws["playbookIds"], json!([pb_id]), "{same_ws}");
    let ctx = same_ws["playbooks"][0]["context"]
        .as_str()
        .unwrap_or_default();
    assert!(ctx.contains("5. Announce Migration Completion"), "{ctx}");
    assert!(
        ctx.contains("guard: Never run destructive schema migrations"),
        "{ctx}"
    );

    let other_ws = recall(
        "rhighs",
        "roll the production postgres schema migration",
        true,
    )
    .await;
    assert!(other_ws.get("playbookIds").is_none(), "{other_ws}");

    let global_ws = recall("rhighs", "global release checklist changelog tag", true).await;
    assert_eq!(global_ws["playbookIds"], json!([glb_id]), "{global_ws}");

    let relaxed = recall(
        "rhighs",
        "roll the production postgres schema migration",
        false,
    )
    .await;
    assert!(
        relaxed["playbookIds"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|id| id == &json!(pb_id))),
        "{relaxed}"
    );

    let unrelated = recall(
        "rhighs",
        "rename the button label on the settings page",
        true,
    )
    .await;
    assert!(unrelated.get("playbookIds").is_none(), "{unrelated}");

    let group = recall(
        "openclaw:group:chat:other",
        "roll the production postgres schema migration",
        true,
    )
    .await;
    assert!(group.get("playbookIds").is_none(), "{group}");

    live.stop().await;
}

#[tokio::test]
async fn reuse_ledger_attributes_playbook_and_custom_runbook_cross_harness_transfers() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let created_pb = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "pb_mac",
                    "type": "playbook",
                    "properties": {
                        "name": "Reinstall Local Superaligned Binaries on macOS",
                        "intent": "Rebuild and reinstall local superaligned binaries cleanly on macOS",
                        "workspace": "mac-local",
                        "lifecycle": "active"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "ms1",
                    "type": "step",
                    "properties": {
                        "title": "Build Binaries",
                        "action": "cargo build --release --locked",
                        "order": 1
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "ms2",
                    "type": "step",
                    "properties": {
                        "title": "Codesign And Restart",
                        "action": "codesign --force --sign - ~/.local/bin/superaligned*",
                        "order": 2
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_mac", "to": "ms1" },
                { "op": "add_edge", "type": "next", "from": "ms1", "to": "ms2" }
            ]
        })),
    )
    .await;
    let pb_id = created_pb["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id"))
        .to_owned();

    for agent in ["codex", "antigravity", "claude-code"] {
        let rec = json_ok(
            port,
            None,
            "POST",
            "/v1/recalls",
            Some(json!({
                "prompt": "reinstall local superaligned binaries on macos",
                "workspace": "mac-local",
                "agent": agent
            })),
        )
        .await;
        assert_eq!(rec["playbookIds"], json!([pb_id]), "agent={agent}: {rec}");
        assert_eq!(
            rec["includedMemories"].as_array().map(Vec::len),
            Some(0),
            "expected zero flat memories in mac-local: {rec}"
        );
    }

    let _ = json_ok(
        port,
        None,
        "POST",
        &format!("/v1/internal/graphs/default/playbooks/{pb_id}/report"),
        Some(json!({
            "outcome": "succeeded",
            "agent": "codex"
        })),
    )
    .await;
    let fallback = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/events?kind=playbook.succeeded&target={pb_id}"),
        None,
    )
    .await;
    assert_eq!(
        fallback["events"][0]["sessionKey"],
        json!(format!("playbook:{pb_id}")),
        "{fallback}"
    );

    let reuse = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&workspace=mac-local&limit=10",
        None,
    )
    .await;
    assert_eq!(reuse["totals"]["recalls"], json!(3), "{reuse}");
    assert_eq!(reuse["totals"]["memoriesDelivered"], json!(0), "{reuse}");
    assert_eq!(
        reuse["totals"]["uniqueMemoriesRecalled"],
        json!(0),
        "{reuse}"
    );
    assert_eq!(reuse["totals"]["playbookRecalls"], json!(3), "{reuse}");
    assert_eq!(reuse["totals"]["crossHarnessReuses"], json!(2), "{reuse}");
    assert_eq!(
        reuse["crossHarnessFlows"],
        json!([
            { "fromAgent": "claude-code", "toAgent": "antigravity", "count": 1 },
            { "fromAgent": "claude-code", "toAgent": "codex", "count": 1 }
        ]),
        "{reuse}"
    );
    let transfers = reuse["recentTransfers"]
        .as_array()
        .unwrap_or_else(|| panic!("missing recentTransfers: {reuse}"));
    assert_eq!(transfers.len(), 2, "{reuse}");
    for tr in transfers {
        assert_eq!(tr["memoryId"], json!(pb_id), "{tr}");
        assert_eq!(tr["nodeType"], json!("playbook"), "{tr}");
        assert_eq!(
            tr["label"],
            json!("Reinstall Local Superaligned Binaries on macOS"),
            "{tr}"
        );
        assert_eq!(tr["fromAgent"], json!("claude-code"), "{tr}");
        assert_eq!(tr["workspace"], json!("mac-local"), "{tr}");
    }
    let to_agents: Vec<&str> = transfers
        .iter()
        .filter_map(|t| t["toAgent"].as_str())
        .collect();
    assert_eq!(to_agents, vec!["antigravity", "codex"], "{reuse}");
    assert!(
        reuse["daily"].as_array().is_some_and(|d| d.len() == 1
            && d[0]["crossHarnessReuses"] == 2
            && d[0]["playbookRecalls"] == 3),
        "{reuse}"
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "onto_ops_reuse", "schema": "metamodel" })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_ops_reuse/schema/import",
        Some(json!({
            "name": "ops_reuse_custom",
            "node_types": [
                { "name": "fact", "kind": "category", "fallback": true },
                {
                    "name": "runbook",
                    "role": "composite",
                    "extract": true,
                    "properties": [
                        { "name": "name", "value_type": "string", "required": true },
                        { "name": "intent", "value_type": "string" }
                    ]
                },
                {
                    "name": "stage",
                    "role": "composite_item",
                    "extract": true,
                    "properties": [
                        { "name": "title", "value_type": "string", "required": true },
                        { "name": "action", "value_type": "string", "required": true }
                    ]
                }
            ],
            "edge_types": [
                { "name": "first_stage", "role": "entry", "domain": ["runbook"], "range": ["stage"] },
                { "name": "then", "role": "sequence", "domain": ["stage"], "range": ["stage"] }
            ]
        })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "ops_reuse", "schema": "onto_ops_reuse" })),
    )
    .await;

    let created_rb = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops_reuse/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "rb1",
                    "type": "runbook",
                    "properties": {
                        "name": "Failover Redis Primary Cluster",
                        "intent": "Promote standby replica during Redis primary outage"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "st1",
                    "type": "stage",
                    "properties": {
                        "title": "Promote Replica",
                        "action": "redis-cli replicaof no one"
                    }
                },
                { "op": "add_edge", "type": "first_stage", "from": "rb1", "to": "st1" }
            ]
        })),
    )
    .await;
    let rb_id = created_rb["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("rb_id"))
        .to_owned();

    let rb_recall = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/ops_reuse/recalls",
        Some(json!({
            "prompt": "failover redis primary cluster outage",
            "agent": "codex"
        })),
    )
    .await;
    assert_eq!(rb_recall["playbookIds"], json!([rb_id]), "{rb_recall}");

    let ops_reuse = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/ops_reuse/reuse?days=7&limit=10",
        None,
    )
    .await;
    assert_eq!(
        ops_reuse["totals"]["playbookRecalls"],
        json!(1),
        "{ops_reuse}"
    );
    assert_eq!(
        ops_reuse["totals"]["memoriesDelivered"],
        json!(0),
        "{ops_reuse}"
    );
    assert_eq!(
        ops_reuse["totals"]["uniqueMemoriesRecalled"],
        json!(0),
        "{ops_reuse}"
    );
    assert_eq!(
        ops_reuse["totals"]["crossHarnessReuses"],
        json!(1),
        "{ops_reuse}"
    );
    assert_eq!(
        ops_reuse["crossHarnessFlows"],
        json!([{ "fromAgent": "claude-code", "toAgent": "codex", "count": 1 }]),
        "{ops_reuse}"
    );
    assert_eq!(
        ops_reuse["recentTransfers"].as_array().map(Vec::len),
        Some(1),
        "{ops_reuse}"
    );
    assert_eq!(ops_reuse["recentTransfers"][0]["memoryId"], json!(rb_id));
    assert_eq!(
        ops_reuse["recentTransfers"][0]["nodeType"],
        json!("runbook")
    );
    assert_eq!(
        ops_reuse["recentTransfers"][0]["label"],
        json!("Failover Redis Primary Cluster")
    );
    assert_eq!(
        ops_reuse["recentTransfers"][0]["fromAgent"],
        json!("claude-code")
    );
    assert_eq!(ops_reuse["recentTransfers"][0]["toAgent"], json!("codex"));

    live.stop().await;
}

#[tokio::test]
async fn reextracted_playbook_upserts_by_name_and_workspace_and_replaces_steps() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let first = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "guard_mem",
                    "category": "principle",
                    "content": "Never publish the desktop release before notarization finishes.",
                    "workspace": "rhighs"
                },
                {
                    "op": "add_node",
                    "ref_id": "pb",
                    "type": "playbook",
                    "properties": {
                        "name": "Desktop release",
                        "intent": "Ship the desktop app",
                        "workspace": "rhighs",
                        "success_count": 3
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "step",
                    "properties": {"title": "Tag RC", "action": "git tag v1.0.0-rc.1", "order": 1}
                },
                {
                    "op": "add_node",
                    "ref_id": "s2",
                    "type": "step",
                    "properties": {"title": "Promote", "action": "gh release edit --latest", "order": 2}
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb", "to": "s1" },
                { "op": "add_edge", "type": "next", "from": "s1", "to": "s2" },
                { "op": "add_edge", "type": "guarded_by", "from": "pb", "to": "guard_mem" }
            ]
        })),
    )
    .await;
    let pb_id = first["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id"))
        .to_owned();
    let old_steps: Vec<String> = [2, 3]
        .iter()
        .map(|i| {
            first["results"][*i]["id"]
                .as_str()
                .unwrap_or_else(|| panic!("step id"))
                .to_owned()
        })
        .collect();

    let second = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "codex",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "$pb",
                    "type": "playbook",
                    "properties": {
                        "name": "  desktop   RELEASE ",
                        "intent": "Ship the desktop app from RC to production",
                        "workspace": "rhighs",
                        "success_count": 0
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "t1",
                    "type": "step",
                    "properties": {"title": "Build and notarize", "action": "pnpm run release:mac", "order": 1}
                },
                { "op": "add_edge", "type": "starts_at", "from": "$pb", "to": "t1" }
            ]
        })),
    )
    .await;
    assert_eq!(second["results"][0]["kind"], json!("node_added"));
    assert_eq!(second["results"][0]["id"], json!(pb_id));
    let new_step = second["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("new step"))
        .to_owned();

    let listed = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?workspace=rhighs",
        None,
    )
    .await;
    assert_eq!(listed["summary"]["total"], json!(1), "{listed}");
    let pb = &listed["playbooks"][0];
    assert_eq!(pb["id"], json!(pb_id));
    assert_eq!(
        pb["intent"],
        json!("Ship the desktop app from RC to production")
    );
    assert_eq!(pb["successCount"], json!(3));
    assert_eq!(pb["lastAgent"], json!("codex"));
    assert_eq!(pb["guards"].as_array().map(Vec::len), Some(1));
    let steps: Vec<&str> = pb["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(steps, vec![new_step.as_str()]);
    for sid in &old_steps {
        let res = req(
            port,
            None,
            "GET",
            &format!("/v1/graphs/default/nodes/{sid}"),
            None,
        )
        .await;
        assert_eq!(res.status, 404, "old step {sid} stayed open");
    }

    let third = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [
                {
                    "op": "add_node",
                    "type": "playbook",
                    "properties": {"name": "Desktop Release", "workspace": "rhighs"}
                },
                {
                    "op": "add_node",
                    "ref_id": "platform",
                    "type": "playbook",
                    "properties": {"name": "Desktop release", "workspace": "superaligned-platform"}
                },
                {
                    "op": "add_node",
                    "ref_id": "platform_step",
                    "type": "step",
                    "properties": {"title": "Tag", "action": "git tag v1", "order": 1}
                },
                { "op": "add_edge", "type": "starts_at", "from": "platform", "to": "platform_step" }
            ]
        })),
    )
    .await;
    assert_eq!(third["results"][0]["id"], json!(pb_id));
    assert_ne!(third["results"][1]["id"], json!(pb_id));

    let after = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?lifecycle=all",
        None,
    )
    .await;
    assert_eq!(after["summary"]["total"], json!(2), "{after}");
    let kept = after["playbooks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["id"] == json!(pb_id))
        .unwrap_or_else(|| panic!("kept playbook"));
    assert_eq!(kept["steps"].as_array().map(Vec::len), Some(1));

    live.stop().await;
}

async fn playbook_ids(port: u16, graph: &str) -> Vec<String> {
    let listed = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/internal/graphs/{graph}/playbooks?lifecycle=all"),
        None,
    )
    .await;
    let ids: Vec<String> = listed["playbooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(listed["summary"]["total"], json!(ids.len()), "{listed}");
    ids
}

#[tokio::test]
async fn a_playbook_without_steps_stays_hidden_until_its_steps_arrive() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let props = json!({
        "name": "Restore Billing Backup",
        "intent": "Restore the billing database from the nightly backup",
        "workspace": "billing"
    });
    let created = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [
                { "op": "add_node", "type": "playbook", "properties": props },
                {
                    "op": "add_node",
                    "type": "playbook",
                    "properties": {
                        "name": "Restore the Billing Backup",
                        "intent": "Restore the billing database from the nightly backup",
                        "workspace": "ops"
                    }
                },
                {
                    "op": "add_node",
                    "type": "step",
                    "properties": { "title": "Fetch", "action": "aws s3 cp latest.dump .", "order": 1 }
                }
            ]
        })),
    )
    .await;
    let id = |i: usize| {
        created["results"][i]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"))
            .to_owned()
    };
    let (pb, bare, step) = (id(0), id(1), id(2));
    let recall = json!({
        "prompt": "how do I restore the billing database from the nightly backup",
        "workspace": "billing"
    });

    assert_eq!(playbook_ids(port, "default").await, Vec::<String>::new());
    let dups = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks/duplicates",
        None,
    )
    .await;
    assert_eq!(dups["groups"], json!([]));
    let hidden = json_ok(port, None, "POST", "/v1/recalls", Some(recall.clone())).await;
    assert!(hidden.get("playbookIds").is_none(), "{hidden}");
    for (action, body) in [
        ("report", json!({ "outcome": "succeeded" })),
        ("merge", json!({ "duplicateId": bare })),
    ] {
        let res = req(
            port,
            None,
            "POST",
            &format!("/v1/internal/graphs/default/playbooks/{pb}/{action}"),
            Some(body),
        )
        .await;
        assert_eq!(res.status, 404, "{action}: {}", res.body);
        assert!(res.body.contains(&pb), "{action}: {}", res.body);
    }
    let node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{pb}"),
        None,
    )
    .await;
    assert!(
        !node.to_string().contains("\"success_count\":1"),
        "a refused report changed the node: {node}"
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [{ "op": "add_edge", "type": "starts_at", "from": pb, "to": step }]
        })),
    )
    .await;
    assert_eq!(playbook_ids(port, "default").await, vec![pb.clone()]);
    let shown = json_ok(port, None, "POST", "/v1/recalls", Some(recall)).await;
    assert_eq!(shown["playbookIds"], json!([pb]), "{shown}");

    let del = json_ok(
        port,
        None,
        "DELETE",
        &format!("/v1/internal/graphs/default/playbooks/{bare}"),
        None,
    )
    .await;
    assert_eq!(del["ok"], json!(true));
    let gone = req(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{bare}"),
        None,
    )
    .await;
    assert_eq!(gone.status, 404);

    live.stop().await;
}

#[tokio::test]
async fn a_schema_without_entry_edges_keeps_its_composites() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    for (path, body) in [
        (
            "/v1/graphs",
            json!({ "name": "onto_notes", "schema": "metamodel" }),
        ),
        (
            "/v1/graphs/onto_notes/schema/import",
            json!({
                "name": "notes",
                "node_types": [
                    { "name": "fact", "kind": "category", "fallback": true },
                    {
                        "name": "checklist",
                        "role": "composite",
                        "properties": [{ "name": "name", "value_type": "string", "required": true }]
                    }
                ],
                "edge_types": [{ "name": "needs", "role": "dependency" }]
            }),
        ),
        (
            "/v1/graphs",
            json!({ "name": "notes", "schema": "onto_notes" }),
        ),
    ] {
        let _ = json_ok(port, None, "POST", path, Some(body)).await;
    }

    let made = mcp_call(
        port,
        None,
        "batch",
        json!({
            "graph": "notes",
            "operations": [
                { "op": "add_node", "type": "checklist", "properties": { "name": "Travel" } }
            ]
        }),
    )
    .await;
    let id = made["results"][0]["id"].as_str().unwrap_or_default();
    assert_eq!(playbook_ids(port, "notes").await, vec![id.to_owned()]);

    live.stop().await;
}

#[tokio::test]
async fn an_agent_cannot_save_a_playbook_without_steps() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let batch = |ops: Value| {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "batch", "arguments": { "operations": ops, "agent": "codex" } }
        })
    };
    let playbook = |intent: &str| {
        json!({
            "op": "add_node",
            "ref_id": "pb",
            "type": "playbook",
            "properties": { "name": "Ship Docs", "workspace": "docs", "intent": intent }
        })
    };
    let step = json!({
        "op": "add_node",
        "ref_id": "s1",
        "type": "step",
        "properties": { "title": "Build", "action": "pnpm build", "order": 1 }
    });
    let entry = json!({ "op": "add_edge", "type": "starts_at", "from": "$pb", "to": "$s1" });

    for ops in [
        json!([playbook("Publish the docs")]),
        json!([playbook("Publish the docs"), step]),
    ] {
        let refused = json_ok(port, None, "POST", "/mcp", Some(batch(ops))).await;
        let text = refused.to_string();
        assert!(text.contains("a new playbook needs its steps"), "{text}");
        assert!(text.contains("starts_at"), "{text}");
    }
    let nodes = json_ok(
        port,
        None,
        "GET",
        "/v1/graphs/default/nodes?type=playbook",
        None,
    )
    .await;
    assert_eq!(nodes["nodes"], json!([]), "a refused batch left a node");

    let made = mcp_call(
        port,
        None,
        "batch",
        json!({ "operations": [playbook("Publish the docs"), step, entry] }),
    )
    .await;
    let id = made["results"][0]["id"].as_str().unwrap_or_default();
    assert_eq!(playbook_ids(port, "default").await, vec![id.to_owned()]);

    let updated = mcp_call(
        port,
        None,
        "batch",
        json!({ "operations": [playbook("Publish the docs to production")] }),
    )
    .await;
    assert_eq!(updated["results"][0]["id"], json!(id));
    let view = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks",
        None,
    )
    .await;
    let text = view.to_string();
    assert!(text.contains("Publish the docs to production"), "{text}");
    assert!(text.contains("pnpm build"), "{text}");

    live.stop().await;
}

#[tokio::test]
async fn duplicates_report_groups_near_duplicates_and_merge_folds_them() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "guard_mem",
                    "category": "principle",
                    "content": "Wait for notarization before promoting a desktop release.",
                    "workspace": "rhighs"
                },
                {
                    "op": "add_node",
                    "ref_id": "keep",
                    "type": "playbook",
                    "properties": {
                        "name": "Superaligned Desktop release (RC to production)",
                        "intent": "Promote a desktop release candidate to production",
                        "workspace": "superaligned-platform",
                        "success_count": 2,
                        "failure_count": 1,
                        "last_verified_at": "2026-12-01T10:00:00Z"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "ka",
                    "type": "step",
                    "properties": {"title": "Tag RC", "action": "git tag v1.0.0-rc.1", "order": 1}
                },
                { "op": "add_edge", "type": "starts_at", "from": "keep", "to": "ka" },
                {
                    "op": "add_node",
                    "ref_id": "dup",
                    "type": "playbook",
                    "properties": {
                        "name": "Desktop release",
                        "intent": "Promote the desktop release to production",
                        "workspace": "rhighs",
                        "success_count": 1,
                        "last_verified_at": "2026-12-10T10:00:00Z",
                        "last_agent": "codex"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "da",
                    "type": "step",
                    "properties": {"title": "Promote", "action": "gh release edit --latest", "order": 1}
                },
                { "op": "add_edge", "type": "starts_at", "from": "dup", "to": "da" },
                { "op": "add_edge", "type": "guarded_by", "from": "dup", "to": "guard_mem" },
                {
                    "op": "add_node",
                    "ref_id": "other",
                    "type": "playbook",
                    "properties": {
                        "name": "Rotate database credentials",
                        "intent": "Rotate Postgres passwords in vault",
                        "workspace": "rhighs"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "oa",
                    "type": "step",
                    "properties": {"title": "Rotate", "action": "vault write database/rotate-root", "order": 1}
                },
                { "op": "add_edge", "type": "starts_at", "from": "other", "to": "oa" }
            ]
        })),
    )
    .await;
    let id_at = |i: usize| {
        applied["results"][i]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("id {i}"))
            .to_owned()
    };
    let (guard_id, keep_id, dup_id, dup_step, other_id) =
        (id_at(0), id_at(1), id_at(4), id_at(5), id_at(8));

    let dups = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks/duplicates",
        None,
    )
    .await;
    assert_eq!(dups["enabled"], json!(true));
    let groups = dups["groups"].as_array().cloned().unwrap_or_default();
    assert_eq!(groups.len(), 1, "{dups}");
    assert_eq!(groups[0]["keepId"], json!(keep_id));
    let members: Vec<&str> = groups[0]["playbooks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(members, vec![keep_id.as_str(), dup_id.as_str()]);
    assert!(!members.contains(&other_id.as_str()));
    assert!(groups[0]["score"].as_f64().unwrap_or(0.0) >= 0.5, "{dups}");

    let strict = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks/duplicates?threshold=0.95",
        None,
    )
    .await;
    assert_eq!(strict["groups"], json!([]));
    let bad = req(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks/duplicates?threshold=2",
        None,
    )
    .await;
    assert_eq!(bad.status, 400, "{}", bad.body);

    let self_merge = req(
        port,
        None,
        "POST",
        &format!("/v1/internal/graphs/default/playbooks/{keep_id}/merge"),
        Some(json!({"duplicateId": keep_id})),
    )
    .await;
    assert_eq!(self_merge.status, 400, "{}", self_merge.body);
    let missing = req(
        port,
        None,
        "POST",
        &format!("/v1/internal/graphs/default/playbooks/{keep_id}/merge"),
        Some(json!({"duplicateId": "pb_missing"})),
    )
    .await;
    assert_eq!(missing.status, 404, "{}", missing.body);

    let merged = json_ok(
        port,
        None,
        "POST",
        &format!("/v1/internal/graphs/default/playbooks/{keep_id}/merge"),
        Some(json!({"duplicateId": dup_id})),
    )
    .await;
    assert_eq!(merged["merged"], json!(dup_id));
    let pb = &merged["playbook"];
    assert_eq!(pb["id"], json!(keep_id));
    assert_eq!(pb["successCount"], json!(3));
    assert_eq!(pb["failureCount"], json!(1));
    assert_eq!(pb["lastVerifiedAt"], json!("2026-12-10T10:00:00Z"));
    let agents: Vec<&str> = pb["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert!(agents.contains(&"codex"), "{pb}");
    assert!(agents.contains(&"claude-code"), "{pb}");
    assert_eq!(pb["guards"][0]["id"], json!(guard_id), "{pb}");
    assert_eq!(pb["steps"].as_array().map(Vec::len), Some(1));
    assert!(pb["customProperties"].get("agents").is_none(), "{pb}");

    for gone in [&dup_id, &dup_step] {
        let res = req(
            port,
            None,
            "GET",
            &format!("/v1/graphs/default/nodes/{gone}"),
            None,
        )
        .await;
        assert_eq!(res.status, 404, "{gone} stayed open");
    }

    let after = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks/duplicates",
        None,
    )
    .await;
    assert_eq!(after["groups"], json!([]));
    let listed = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks",
        None,
    )
    .await;
    assert_eq!(listed["summary"]["total"], json!(2));

    live.stop().await;
}

static ADDED: AtomicU64 = AtomicU64::new(0);

async fn add_release_playbook(
    port: u16,
    name: &str,
    agent: &str,
    runs: [i64; 2],
    actions: &[&str],
    branch: Option<&str>,
) -> Vec<String> {
    let mut props = json!({
        "name": format!("draft {}", ADDED.fetch_add(1, Ordering::SeqCst)),
        "intent": "Ship the desktop app",
        "workspace": "rhighs",
        "success_count": runs[0],
        "failure_count": runs[1],
        "last_agent": agent
    });
    let mut ops =
        vec![json!({"op": "add_node", "ref_id": "pb", "type": "playbook", "properties": props})];
    for (i, action) in actions.iter().chain(&branch).enumerate() {
        ops.push(json!({
            "op": "add_node",
            "ref_id": format!("s{i}"),
            "type": "step",
            "properties": {"title": format!("Step {i}"), "action": action, "order": i}
        }));
    }
    ops.push(json!({"op": "add_edge", "type": "starts_at", "from": "pb", "to": "s0"}));
    for i in 1..actions.len() {
        ops.push(json!({
            "op": "add_edge", "type": "next", "from": format!("s{}", i - 1), "to": format!("s{i}")
        }));
    }
    if branch.is_some() {
        let to = format!("s{}", actions.len());
        ops.push(json!({"op": "add_edge", "type": "next", "from": "s0", "to": to}));
    }
    let apply = "/v1/graphs/default/apply";
    let added = json_ok(
        port,
        None,
        "POST",
        apply,
        Some(json!({"agent": agent, "operations": ops})),
    )
    .await;
    let ids: Vec<String> = added["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == json!("node_added"))
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        ids.len(),
        1 + actions.iter().chain(&branch).count(),
        "{added}"
    );
    props["name"] = json!(name);
    let renamed = json!({"op": "set_node", "id": ids[0], "type": "playbook", "properties": props});
    json_ok(
        port,
        None,
        "POST",
        apply,
        Some(json!({"agent": agent, "operations": [renamed]})),
    )
    .await;
    ids
}

async fn joined_by_consolidation(port: u16, body: Value) -> [u64; 2] {
    let report = json_ok(
        port,
        None,
        "POST",
        "/v1/internal/graphs/default/consolidate",
        Some(body),
    )
    .await;
    ["playbooksMerged", "opsApplied"].map(|key| {
        report[key]
            .as_u64()
            .unwrap_or_else(|| panic!("{key} is missing: {report}"))
    })
}

async fn add_links(port: u16, links: &[Value]) {
    let ops: Vec<Value> = links
        .iter()
        .map(|l| {
            json!({
                "op": "add_edge", "type": l[0], "from": l[1], "to": l[2], "properties": l[3],
                "valid_at": l[4][0], "invalid_at": l[4][1]
            })
        })
        .collect();
    let body = json!({"operations": ops});
    json_ok(port, None, "POST", "/v1/graphs/default/apply", Some(body)).await;
}

async fn links_besides_steps(port: u16) -> Vec<Value> {
    let edges = json_ok(port, None, "GET", "/v1/graphs/default/edges", None).await;
    let mut links: Vec<Value> = edges["edges"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] != json!("starts_at") && e["type"] != json!("next"))
        .map(|e| {
            json!([
                e["type"],
                e["from"],
                e["to"],
                e["properties"],
                [e["valid_at"], e["invalid_at"]]
            ])
        })
        .collect();
    links.sort_by_key(Value::to_string);
    links
}

#[tokio::test]
async fn consolidation_keeps_a_step_that_another_playbook_uses_with_its_links() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let steps = ["git tag v1.0.0-rc.1", "gh release edit --latest"];
    let dup = add_release_playbook(port, "Desktop release", "codex", [0, 0], &steps, None).await;
    let keep = add_release_playbook(port, "Desktop release", "codex", [1, 0], &steps, None).await;
    let user = add_release_playbook(port, "Website", "codex", [0, 0], &["pnpm build"], None).await;
    let link = json!(["relation", user[0], dup[2], {"label": "ends with"}, [null, null]]);
    add_links(
        port,
        &[
            json!(["next", user[1], dup[2], {}, [null, null]]),
            link.clone(),
        ],
    )
    .await;

    assert_eq!(joined_by_consolidation(port, json!({})).await, [1, 1]);
    assert_eq!(links_besides_steps(port).await, [link]);
    for (id, status) in [
        (&dup[0], 404),
        (&dup[1], 404),
        (&dup[2], 200),
        (&keep[2], 200),
    ] {
        let path = format!("/v1/graphs/default/nodes/{id}");
        let res = req(port, None, "GET", &path, None).await;
        assert_eq!(res.status, status, "{id}: {}", res.body);
    }
    live.stop().await;
}

#[tokio::test]
async fn pinning_a_replaced_memory_leaves_the_playbooks_that_need_it_alone() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let apply = async |op: Value| {
        let body = json!({"operations": [op]});
        json_ok(port, None, "POST", "/v1/graphs/default/apply", Some(body)).await
    };
    let write = async |content: &str| {
        let added = apply(json!({"op": "write", "category": "fact", "content": content})).await;
        added["results"][0]["id"].clone()
    };
    let lifecycle = async || {
        let target = "/v1/internal/graphs/default/playbooks";
        let books = json_ok(port, None, "GET", target, None).await;
        books["playbooks"][0]["lifecycle"].clone()
    };
    let old = write("Releases go out on Monday.").await;
    let new = write("Releases go out on Tuesday.").await;
    let book =
        add_release_playbook(port, "Desktop release", "codex", [1, 0], &["make"], None).await;
    apply(json!({"op": "add_edge", "type": "depends_on", "from": book[0], "to": old})).await;

    apply(json!({
        "op": "update_lifecycle", "target_id": old, "status": "superseded", "superseded_by": new
    }))
    .await;
    assert_eq!(lifecycle().await, json!("stale"));
    let report = format!("/v1/internal/graphs/default/playbooks/{}/report", book[0]);
    let done = json!({"outcome": "succeeded", "agent": "codex"});
    json_ok(port, None, "POST", &report, Some(done)).await;
    assert_eq!(lifecycle().await, json!("active"));

    let pinned = apply(json!({"op": "update_lifecycle", "target_id": old, "pinned": true})).await;
    assert_eq!(pinned["results"][0]["changed"], json!(true), "{pinned}");
    assert_eq!(lifecycle().await, json!("active"));
    live.stop().await;
}

#[tokio::test]
async fn consolidation_joins_playbooks_that_are_the_same_and_no_others() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let steps = ["git tag v1.0.0-rc.1", "gh release edit --latest"];
    let long: Vec<String> = (0..16).map(|i| format!("make part-{i}")).collect();
    let long: Vec<&str> = long.iter().map(String::as_str).collect();

    let dup = add_release_playbook(port, "Desktop release", "codex", [1, 2], &steps, None).await;
    let keep = add_release_playbook(
        port,
        "desktop   RELEASE",
        "claude-code",
        [3, 0],
        &steps,
        None,
    )
    .await;
    let mut others = Vec::new();
    for (name, actions, branch) in [
        (
            "Desktop release",
            &["git tag v1.0.0-rc.1", "gh release list"][..],
            None,
        ),
        ("Desktop release", &steps, Some("gh release delete")),
        ("Desktop app release", &steps, None),
        ("Desktop build", &long, None),
        ("Desktop build", &long, None),
    ] {
        others.push(add_release_playbook(port, name, "codex", [9, 0], actions, branch).await);
    }
    let over = add_release_playbook(port, "Desktop release", "codex", [9, 0], &steps, None).await;
    json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({"operations": [{
            "op": "set_node", "id": over[0], "type": "playbook", "invalid_at": "2026-12-01T10:00:00.000Z",
            "properties": {
                "name": "Desktop release",
                "intent": "Ship the desktop app",
                "workspace": "rhighs",
                "last_agent": "codex"
            }
        }]})),
    )
    .await;
    others.push(over);
    let open = json!([null, null]);
    let ended = json!([null, "2026-12-01T10:00:00.000Z"]);
    let planned = json!(["2099-01-01T00:00:00.000Z", null]);
    let ends = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({"operations": [
            {"op": "add_node", "type": "project", "properties": {"name": "Desktop"}},
            {"op": "write", "category": "fact", "content": "Releases go out on Tuesday."}
        ]})),
    )
    .await;
    let [project, memory] = [0, 1].map(|i| &ends["results"][i]["id"]);
    let links = [
        json!(["depends_on", others[0][0], dup[0], {}, open]),
        json!(["depends_on", others[1][0], dup[0], {}, open]),
        json!(["depends_on", others[1][0], keep[0], {}, open]),
        json!(["depends_on", others[2][0], dup[0], {}, ended]),
        json!(["depends_on", keep[0], dup[0], {}, open]),
        json!(["depends_on", dup[0], others[2][0], {}, open]),
        json!(["about", memory, dup[0], {}, open]),
        json!(["part_of", keep[0], project, {}, planned]),
        json!(["part_of", dup[0], project, {}, open]),
        json!(["relation", project, keep[0], {"label": "ships with"}, open]),
        json!(["relation", project, dup[0], {"label": "ships with"}, open]),
        json!(["relation", project, dup[0], {"label": "is tested by"}, open]),
        json!(["on_failure", others[0][1], dup[1], {}, open]),
        json!(["depends_on", others[0][1], dup[2], {}, open]),
        json!(["relation", dup[2], project, {"label": "publishes"}, open]),
    ];
    add_links(port, &links).await;
    let sorted = |books: &[&Vec<String>]| {
        let mut ids: Vec<String> = books.iter().map(|ids| ids[0].clone()).collect();
        ids.sort();
        ids
    };
    let mut all: Vec<&Vec<String>> = others.iter().chain([&keep, &dup]).collect();
    let listed = async || {
        let mut ids = playbook_ids(port, "default").await;
        ids.sort();
        ids
    };

    assert_eq!(
        joined_by_consolidation(port, json!({"dryRun": true})).await,
        [1, 0]
    );
    assert_eq!(listed().await, sorted(&all));

    assert_eq!(joined_by_consolidation(port, json!({})).await, [1, 1]);
    all.pop();
    assert_eq!(listed().await, sorted(&all));
    let node = async |id: &str| {
        req(
            port,
            None,
            "GET",
            &format!("/v1/graphs/default/nodes/{id}"),
            None,
        )
        .await
        .status
    };
    for id in &dup {
        assert_eq!(node(id).await, 404, "{id} stayed open");
    }
    for id in all.iter().copied().flatten() {
        assert_eq!(node(id).await, 200, "{id} was closed");
    }
    let mut expected = vec![
        json!(["depends_on", others[0][0], keep[0], {}, open]),
        json!(["depends_on", others[1][0], keep[0], {}, open]),
        json!(["depends_on", others[2][0], keep[0], {}, ended]),
        json!(["depends_on", keep[0], others[2][0], {}, open]),
        json!(["about", memory, keep[0], {}, open]),
        json!(["part_of", keep[0], project, {}, planned]),
        json!(["part_of", keep[0], project, {}, open]),
        json!(["relation", project, keep[0], {"label": "ships with"}, open]),
        json!(["relation", project, keep[0], {"label": "is tested by"}, open]),
        json!(["on_failure", others[0][1], keep[1], {}, open]),
        json!(["depends_on", others[0][1], keep[2], {}, open]),
        json!(["relation", keep[2], project, {"label": "publishes"}, open]),
    ];
    expected.sort_by_key(Value::to_string);
    assert_eq!(links_besides_steps(port).await, expected);
    let books = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks",
        None,
    )
    .await;
    let book = |id: &str| {
        books["playbooks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["id"] == json!(id))
            .unwrap_or_else(|| panic!("{books}"))
    };
    let linked = &book(&others[0][0])["steps"][0];
    assert_eq!(
        linked["onFailure"],
        json!("Step 0: git tag v1.0.0-rc.1"),
        "{linked}"
    );
    assert_eq!(linked["dependencies"][0]["id"], json!(keep[2]), "{linked}");
    let kept = book(&keep[0]);
    assert_eq!(kept["successCount"], json!(4), "{kept}");
    assert_eq!(kept["failureCount"], json!(2), "{kept}");
    assert_eq!(kept["agents"], json!(["claude-code", "codex"]), "{kept}");

    assert_eq!(joined_by_consolidation(port, json!({})).await, [0, 0]);

    for _ in 0..2 {
        add_release_playbook(port, "Desktop release", "codex", [0, 0], &steps, None).await;
    }
    for expected in [[1, 1], [1, 1], [0, 0]] {
        assert_eq!(
            joined_by_consolidation(port, json!({"limit": 1})).await,
            expected
        );
    }
    assert_eq!(listed().await, sorted(&all));

    live.stop().await;
}

#[tokio::test]
async fn injection_events_feed_reuse_and_recall_telemetry_persists() {
    let (live, dir) = start(json!({})).await;
    let port = live.port();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [{
                "op": "write",
                "category": "decision",
                "content": "Always compile engine workspace with locked cargo dependencies.",
                "workspace": "superaligned"
            }]
        })),
    )
    .await;
    let recalled = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "how should we compile engine workspace with cargo dependencies",
            "workspace": "superaligned",
            "agent": "claude-code",
            "sessionKey": "s-tel"
        })),
    )
    .await;
    let tokens = recalled["telemetry"]["tokensInjected"]
        .as_i64()
        .unwrap_or(0);
    assert!(tokens > 0, "{recalled}");

    let injections = [
        (
            "s-a",
            json!([
                {"id": "m1", "kind": "memory", "tokens": 100},
                {"id": "pb1", "kind": "playbook", "tokens": 300}
            ]),
            400,
            420,
        ),
        (
            "s-a",
            json!([
                {"id": "m1", "kind": "memory", "tokens": 100},
                {"id": "m2", "kind": "memory", "tokens": 50}
            ]),
            150,
            80,
        ),
        (
            "s-b",
            json!([
                {"id": "m1", "kind": "memory", "tokens": 100},
                {"id": "curated:m3", "kind": "curator", "tokens": 20}
            ]),
            120,
            120,
        ),
    ];
    for (session, items, total, recall_ms) in injections {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.injected",
                "sessionKey": session,
                "agent": "claude-code",
                "workspace": "superaligned",
                "targets": ["m1"],
                "payload": {
                    "hookEvent": "UserPromptSubmit",
                    "tokensInjected": total,
                    "recallMs": recall_ms,
                    "items": items,
                    "dropped": [{"kind": "memory", "reason": "budget", "count": 1, "ids": ["m9"]}]
                }
            })),
        )
        .await;
    }
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "memory.injected",
            "sessionKey": "s-other",
            "workspace": "elsewhere",
            "payload": {"tokensInjected": "bogus", "recallMs": "bogus", "items": "bogus"}
        })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "memory.injected",
            "sessionKey": "s-held",
            "agent": "claude-code",
            "workspace": "superaligned",
            "targets": ["m1"],
            "payload": {
                "hookEvent": "UserPromptSubmit",
                "holdout": true,
                "tokensInjected": 900,
                "recallMs": 9999,
                "items": [{"id": "m1", "kind": "memory", "tokens": 900}],
                "dropped": []
            }
        })),
    )
    .await;

    let reuse = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&workspace=superaligned",
        None,
    )
    .await;
    let t = &reuse["totals"];
    assert_eq!(t["recalls"], json!(1), "{reuse}");
    assert_eq!(t["injections"], json!(3), "{reuse}");
    assert_eq!(t["memoriesInjected"], json!(4), "{reuse}");
    assert_eq!(t["playbooksInjected"], json!(1), "{reuse}");
    assert_eq!(t["curatedInjected"], json!(1), "{reuse}");
    assert_eq!(t["tokensInjectedP50"], json!(150), "{reuse}");
    assert_eq!(t["tokensInjectedP95"], json!(400), "{reuse}");
    assert_eq!(t["recallMsP50"], json!(120.0), "{reuse}");
    assert_eq!(t["recallMsP95"], json!(420.0), "{reuse}");
    let q = &reuse["injectionQuality"];
    assert_eq!(q["totals"]["recallMsP50"], json!(120.0), "{reuse}");
    assert_eq!(q["totals"]["recallMsP95"], json!(420.0), "{reuse}");
    assert_eq!(q["byHarness"][0]["recallMsP50"], json!(120.0), "{reuse}");
    assert_eq!(q["byHarness"][0]["recallMsP95"], json!(420.0), "{reuse}");
    let sa = q["bySession"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["sessionKey"] == "s-a"))
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(sa["recallMsP50"], json!(80.0), "{sa}");
    assert_eq!(sa["recallMsP95"], json!(420.0), "{sa}");
    let sb = q["bySession"]
        .as_array()
        .and_then(|a| a.iter().find(|r| r["sessionKey"] == "s-b"))
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(sb["recallMsP50"], json!(120.0), "{sb}");
    assert_eq!(sb["recallMsP95"], json!(120.0), "{sb}");
    let rate = t["inSessionRepeatRate"].as_f64().unwrap_or(-1.0);
    assert!((rate - 1.0 / 6.0).abs() < 1e-9, "{reuse}");
    assert!(t["memoriesDelivered"].is_u64(), "{reuse}");
    let sessions: Vec<&Value> = reuse["injectionQuality"]["bySession"]
        .as_array()
        .map(|a| a.iter().map(|r| &r["sessionKey"]).collect())
        .unwrap_or_default();
    assert!(!sessions.contains(&&json!("s-held")), "{reuse}");

    let all = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7",
        None,
    )
    .await;
    assert_eq!(all["totals"]["injections"], json!(4), "{all}");
    assert_eq!(all["totals"]["memoriesInjected"], json!(4), "{all}");

    let raw_url = std::env::var("SUPERALIGNED_TEST_DATABASE_URL")
        .unwrap_or_else(|_| panic!("SUPERALIGNED_TEST_DATABASE_URL must be set"));
    let (client, conn) = tokio_postgres::connect(&raw_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let row = client
        .query_one(
            &format!(
                "select telemetry::text from \"{}\".recall_events where session_key = 's-tel'",
                dir.schema()
            ),
            &[],
        )
        .await
        .unwrap_or_else(|e| panic!("recall telemetry: {e}"));
    let stored: Value = serde_json::from_str(&row.get::<_, String>(0))
        .unwrap_or_else(|e| panic!("telemetry json: {e}"));
    assert_eq!(stored["tokensInjected"], json!(tokens), "{stored}");
    assert!(stored["vectorUsed"].is_boolean(), "{stored}");
    assert!(stored["filteredByBudget"].is_u64(), "{stored}");
    assert_eq!(stored["filteredByRatioGate"], json!(0), "{stored}");

    live.stop().await;
}

#[tokio::test]
async fn injection_quality_reports_echo_age_kind_and_late_per_session_and_harness() {
    let (live, dir) = start(json!({})).await;
    let port = live.port();

    let wrote = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {"op": "write", "category": "fact", "content": "The worker posts memory.injected events after every hook.", "workspace": "superaligned"},
                {"op": "write", "category": "principle", "content": "Never run cargo clean on a shared target directory.", "workspace": "superaligned"},
                {"op": "write", "category": "moment", "content": "Release 0.6.12 shipped after the hook rewrite.", "workspace": "superaligned"}
            ]
        })),
    )
    .await;
    let id = |i: usize| {
        wrote["results"][i]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{wrote}"))
            .to_owned()
    };
    let (fact, rule, moment) = (id(0), id(1), id(2));

    let raw_url = std::env::var("SUPERALIGNED_TEST_DATABASE_URL")
        .unwrap_or_else(|_| panic!("SUPERALIGNED_TEST_DATABASE_URL must be set"));
    let (client, conn) = tokio_postgres::connect(&raw_url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect: {e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let stamp = format!(
        "update \"{}\".nodes set properties = properties || jsonb_build_object('threadId', $2::text, \
        'created', to_char((now() - $3::text::interval) at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')) \
        where id = $1 and revision_to is null",
        dir.schema()
    );
    for (node, thread, ago) in [
        (&fact, "s-a", "10 minutes"),
        (&rule, "s-old", "3 days"),
        (&moment, "s-old", "40 days"),
    ] {
        let n = client
            .execute(&stamp, &[node, &thread, &ago])
            .await
            .unwrap_or_else(|e| panic!("stamp: {e}"));
        assert_eq!(n, 1, "{node}");
    }

    let injections = [
        (
            "s-a",
            "claude-code",
            "superaligned",
            "UserPromptSubmit",
            json!([
                {"id": fact, "kind": "memory", "tokens": 20},
                {"id": moment, "kind": "memory", "tokens": 20},
                {"id": "pb-missing", "kind": "playbook", "tokens": 80}
            ]),
        ),
        (
            "s-a",
            "claude-code",
            "superaligned",
            "PostToolUse",
            json!([{"id": format!("curated:{rule},{fact}"), "kind": "curator", "tokens": 30}]),
        ),
        (
            "s-b",
            "codex",
            "superaligned",
            "UserPromptSubmit",
            json!([
                {"id": fact, "kind": "memory", "tokens": 20},
                {"id": rule, "kind": "memory", "tokens": 20}
            ]),
        ),
        (
            "s-c",
            "codex",
            "elsewhere",
            "PostToolUse",
            json!([{"id": rule, "kind": "memory", "tokens": 20}]),
        ),
    ];
    for (session, agent, ws, hook, items) in injections {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.injected",
                "sessionKey": session,
                "agent": agent,
                "workspace": ws,
                "payload": {"hookEvent": hook, "tokensInjected": 0, "items": items, "dropped": []}
            })),
        )
        .await;
    }

    let reuse = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&workspace=superaligned",
        None,
    )
    .await;
    let q = &reuse["injectionQuality"];
    assert_eq!(
        q["totals"],
        json!({
            "sessions": 2, "items": 6, "echo": 2, "late": 1,
            "used": 0, "judged": 0, "misleading": 0, "utilization": 0.0,
            "age": {"under1h": 3, "under1d": 0, "under7d": 1, "under30d": 0, "older": 1, "unknown": 1},
            "kinds": {"curated": 1, "fact": 2, "moment": 1, "playbook": 1, "principle": 1}
        }),
        "{reuse}"
    );
    assert_eq!(
        q["bySession"][0],
        json!({
            "sessionKey": "s-a", "agent": "claude-code", "sessions": 1, "items": 4, "echo": 2, "late": 1,
            "used": 0, "judged": 0, "misleading": 0, "utilization": 0.0,
            "age": {"under1h": 2, "under1d": 0, "under7d": 0, "under30d": 0, "older": 1, "unknown": 1},
            "kinds": {"curated": 1, "fact": 1, "moment": 1, "playbook": 1}
        }),
        "{reuse}"
    );
    assert_eq!(q["bySession"][1]["sessionKey"], json!("s-b"), "{reuse}");
    assert_eq!(q["bySession"][1]["echo"], json!(0), "{reuse}");
    assert_eq!(q["bySession"][1]["late"], json!(0), "{reuse}");
    assert_eq!(q["byHarness"][0]["agent"], json!("claude-code"), "{reuse}");
    assert_eq!(q["byHarness"][1]["agent"], json!("codex"), "{reuse}");
    assert_eq!(q["byHarness"][1]["items"], json!(2), "{reuse}");

    let all = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&limit=1",
        None,
    )
    .await;
    let q = &all["injectionQuality"];
    assert_eq!(q["totals"]["sessions"], json!(3), "{all}");
    assert_eq!(q["totals"]["late"], json!(2), "{all}");
    assert_eq!(q["bySession"].as_array().map(Vec::len), Some(1), "{all}");
    assert_eq!(q["byHarness"][1]["sessions"], json!(2), "{all}");

    live.stop().await;
}

#[tokio::test]
async fn injection_quality_reports_usefulness_utilization_and_misleading() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let injections = [
        (
            "s-claude-1",
            "claude-code",
            "billing",
            false,
            json!([
                {"id": "m1", "kind": "memory", "tokens": 20},
                {"id": "m2", "kind": "memory", "tokens": 20},
                {"id": "m3", "kind": "memory", "tokens": 20}
            ]),
        ),
        (
            "s-claude-2",
            "claude-code",
            "billing",
            false,
            json!([
                {"id": "m4", "kind": "memory", "tokens": 20}
            ]),
        ),
        (
            "s-codex-1",
            "codex",
            "billing",
            false,
            json!([
                {"id": "m5", "kind": "memory", "tokens": 20},
                {"id": "m6", "kind": "memory", "tokens": 20}
            ]),
        ),
        (
            "s-holdout",
            "codex",
            "billing",
            true,
            json!([
                {"id": "m7", "kind": "memory", "tokens": 20}
            ]),
        ),
        (
            "s-other-ws",
            "codex",
            "elsewhere",
            false,
            json!([
                {"id": "m8", "kind": "memory", "tokens": 20}
            ]),
        ),
    ];
    for (session, agent, ws, holdout, items) in injections {
        let mut payload = json!({
            "hookEvent": "UserPromptSubmit",
            "tokensInjected": 60,
            "items": items,
            "dropped": []
        });
        if holdout {
            payload["holdout"] = json!(true);
        }
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.injected",
                "sessionKey": session,
                "agent": agent,
                "workspace": ws,
                "payload": payload
            })),
        )
        .await;
    }

    let verdicts = [
        (
            "s-claude-1",
            "claude-code",
            "billing",
            json!(["m1", "m2", "m3"]),
            json!({
                "items": [
                    {"id": "m1", "kind": "memory", "verdict": "used", "signal": "tool_path"},
                    {"id": "m2", "kind": "memory", "verdict": "used", "signal": "quote"},
                    {"id": "m3", "kind": "memory", "verdict": "unused", "signal": null}
                ],
                "used": 2,
                "unused": 1,
                "misleading": 0
            }),
        ),
        (
            "s-codex-1",
            "codex",
            "billing",
            json!(["m5", "m6"]),
            json!({
                "items": [
                    {"id": "m5", "kind": "memory", "verdict": "used", "signal": "tool_path"},
                    {"id": "m6", "kind": "memory", "verdict": "misleading", "signal": "correct"}
                ],
                "used": 1,
                "unused": 0,
                "misleading": 1
            }),
        ),
        (
            "s-other-ws",
            "codex",
            "elsewhere",
            json!(["m8"]),
            json!({
                "items": [
                    {"id": "m8", "kind": "memory", "verdict": "misleading", "signal": "correct"}
                ],
                "used": 0,
                "unused": 0,
                "misleading": 1
            }),
        ),
    ];
    for (session, agent, ws, targets, payload) in verdicts {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.usefulness",
                "sessionKey": session,
                "agent": agent,
                "workspace": ws,
                "targets": targets,
                "payload": payload
            })),
        )
        .await;
    }

    let reuse = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&workspace=billing",
        None,
    )
    .await;
    let q = &reuse["injectionQuality"];
    assert_eq!(q["totals"]["sessions"], json!(3), "{reuse}");
    assert_eq!(q["totals"]["items"], json!(6), "{reuse}");
    assert_eq!(q["totals"]["used"], json!(3), "{reuse}");
    assert_eq!(q["totals"]["judged"], json!(5), "{reuse}");
    assert_eq!(q["totals"]["misleading"], json!(1), "{reuse}");
    let total_util = q["totals"]["utilization"].as_f64().unwrap_or(-1.0);
    assert!((total_util - 0.6).abs() < 1e-9, "{reuse}");

    let by_harness = q["byHarness"]
        .as_array()
        .unwrap_or_else(|| panic!("{reuse}"));
    let claude = by_harness
        .iter()
        .find(|h| h["agent"] == "claude-code")
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(claude["used"], json!(2), "{claude}");
    assert_eq!(claude["judged"], json!(3), "{claude}");
    assert_eq!(claude["misleading"], json!(0), "{claude}");
    assert!(
        (claude["utilization"].as_f64().unwrap_or(-1.0) - (2.0 / 3.0)).abs() < 1e-9,
        "{claude}"
    );

    let codex = by_harness
        .iter()
        .find(|h| h["agent"] == "codex")
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(codex["used"], json!(1), "{codex}");
    assert_eq!(codex["judged"], json!(2), "{codex}");
    assert_eq!(codex["misleading"], json!(1), "{codex}");
    assert!(
        (codex["utilization"].as_f64().unwrap_or(-1.0) - 0.5).abs() < 1e-9,
        "{codex}"
    );

    let by_session = q["bySession"]
        .as_array()
        .unwrap_or_else(|| panic!("{reuse}"));
    let s1 = by_session
        .iter()
        .find(|s| s["sessionKey"] == "s-claude-1")
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(s1["used"], json!(2), "{s1}");
    assert_eq!(s1["judged"], json!(3), "{s1}");
    assert_eq!(s1["misleading"], json!(0), "{s1}");

    let s2 = by_session
        .iter()
        .find(|s| s["sessionKey"] == "s-claude-2")
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(s2["used"], json!(0), "{s2}");
    assert_eq!(s2["judged"], json!(0), "{s2}");
    assert_eq!(s2["misleading"], json!(0), "{s2}");
    assert_eq!(s2["utilization"], json!(0.0), "{s2}");

    let s3 = by_session
        .iter()
        .find(|s| s["sessionKey"] == "s-codex-1")
        .unwrap_or_else(|| panic!("{reuse}"));
    assert_eq!(s3["used"], json!(1), "{s3}");
    assert_eq!(s3["judged"], json!(2), "{s3}");
    assert_eq!(s3["misleading"], json!(1), "{s3}");
    assert_eq!(s3["utilization"], json!(0.5), "{s3}");

    assert!(
        !by_session.iter().any(|s| s["sessionKey"] == "s-holdout"),
        "{reuse}"
    );

    let all = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7",
        None,
    )
    .await;
    assert_eq!(all["injectionQuality"]["totals"]["used"], json!(3), "{all}");
    assert_eq!(
        all["injectionQuality"]["totals"]["judged"],
        json!(6),
        "{all}"
    );
    assert_eq!(
        all["injectionQuality"]["totals"]["misleading"],
        json!(2),
        "{all}"
    );
    assert!(
        (all["injectionQuality"]["totals"]["utilization"]
            .as_f64()
            .unwrap_or(-1.0)
            - 0.5)
            .abs()
            < 1e-9,
        "{all}"
    );

    live.stop().await;
}

struct SiblingFamily {
    key: &'static str,
    name: &'static str,
    intent: &'static str,
    guard: &'static str,
    steps: [(&'static str, &'static str); 5],
}

const SIBLING_FAMILIES: [SiblingFamily; 4] = [
    SiblingFamily {
        key: "restore",
        name: "Restore {S} From Backup",
        intent: "Recover {s} data from the nightly restic backup after corruption or data loss",
        guard: "Never overwrite live {s} data before taking a fresh snapshot of the current state.",
        steps: [
            ("Stop {S} Writers", "systemctl stop {slug}-writer"),
            (
                "Fetch Latest Snapshot",
                "restic snapshots --tag {slug} --latest 1",
            ),
            (
                "Restore Snapshot",
                "restic restore latest --tag {slug} --target /srv/{slug}",
            ),
            ("Verify Restored Data", "./scripts/verify-restore.sh {slug}"),
            ("Resume {S} Writers", "systemctl start {slug}-writer"),
        ],
    },
    SiblingFamily {
        key: "rotate",
        name: "Rotate {S} Credentials",
        intent: "Issue new {s} credentials and revoke the old ones without downtime",
        guard: "Never revoke the old {s} credentials before every consumer reads the new secret.",
        steps: [
            (
                "Generate New Secret",
                "./scripts/rotate.sh {slug} --generate",
            ),
            (
                "Store Secret In Vault",
                "vault kv put secret/{slug} value=@new.key",
            ),
            ("Roll Consumers", "./scripts/roll-consumers.sh {slug}"),
            (
                "Revoke Old Secret",
                "./scripts/rotate.sh {slug} --revoke-previous",
            ),
            ("Verify Authentication", "./scripts/auth-smoke.sh {slug}"),
        ],
    },
    SiblingFamily {
        key: "deploy",
        name: "Deploy {S} To Production",
        intent: "Ship a tagged {s} release to production behind a health check",
        guard: "Never deploy {s} to production while the release pipeline is red.",
        steps: [
            ("Tag Release", "git tag {slug}-release && git push --tags"),
            ("Build Release Image", "docker build -t {slug}:release ."),
            (
                "Push Release Image",
                "docker push registry.local/{slug}:release",
            ),
            ("Roll Out Release", "./scripts/rollout.sh {slug} production"),
            (
                "Verify Health Check",
                "curl -fsS https://{slug}.prod/healthz",
            ),
        ],
    },
    SiblingFamily {
        key: "reindex",
        name: "Rebuild {S} Search Index",
        intent: "Rebuild the {s} full text search index when results go stale or miss records",
        guard: "Never drop the live {s} search index before the rebuilt index is warm.",
        steps: [
            ("Pause Index Writers", "./scripts/indexer.sh {slug} pause"),
            (
                "Build Shadow Index",
                "./scripts/indexer.sh {slug} build --shadow",
            ),
            (
                "Compare Document Counts",
                "./scripts/indexer.sh {slug} compare",
            ),
            ("Swap Index Alias", "./scripts/indexer.sh {slug} swap"),
            ("Resume Index Writers", "./scripts/indexer.sh {slug} resume"),
        ],
    },
];

const SIBLING_PLAYBOOKS: [(&str, &str, &str, i64); 12] = [
    ("restore", "Ledger", "endurance", 1),
    ("restore", "Media", "homelab", 6),
    ("restore", "Postgres", "superaligned-platform", 3),
    ("rotate", "Stripe API", "endurance", 1),
    ("rotate", "Cloudflare Tunnel", "homelab", 5),
    ("rotate", "Worker Token", "superaligned", 4),
    ("deploy", "Engine Server", "superaligned-platform", 2),
    ("deploy", "Docs Site", "superaligned", 7),
    ("deploy", "Endurance Web", "endurance", 3),
    ("reindex", "Ticket", "endurance", 1),
    ("reindex", "Memory", "superaligned", 4),
    ("reindex", "Photo", "homelab", 8),
];

fn sibling_playbook_ops(
    idx: usize,
    family: &SiblingFamily,
    subject: &str,
    ws: &str,
    wins: i64,
) -> Vec<Value> {
    let slug = subject.to_ascii_lowercase().replace(' ', "-");
    let fill = |tpl: &str| {
        tpl.replace("{S}", subject)
            .replace("{s}", &subject.to_ascii_lowercase())
            .replace("{slug}", &slug)
    };
    let mut ops = vec![
        json!({
            "op": "write",
            "ref_id": format!("sb{idx}_guard"),
            "category": "principle",
            "content": fill(family.guard),
            "workspace": ws
        }),
        json!({
            "op": "add_node",
            "ref_id": format!("sb{idx}_pb"),
            "type": "playbook",
            "properties": {
                "name": fill(family.name),
                "intent": fill(family.intent),
                "workspace": ws,
                "lifecycle": "active",
                "success_count": wins
            }
        }),
    ];
    for (n, (title, action)) in family.steps.iter().enumerate() {
        ops.push(json!({
            "op": "add_node",
            "ref_id": format!("sb{idx}_s{}", n + 1),
            "type": "step",
            "properties": {
                "title": fill(title),
                "action": fill(action),
                "order": n + 1
            }
        }));
    }
    ops.push(json!({ "op": "add_edge", "type": "starts_at", "from": format!("sb{idx}_pb"), "to": format!("sb{idx}_s1") }));
    for n in 1..5 {
        ops.push(json!({ "op": "add_edge", "type": "next", "from": format!("sb{idx}_s{n}"), "to": format!("sb{idx}_s{}", n + 1) }));
    }
    ops.push(json!({ "op": "add_edge", "type": "guarded_by", "from": format!("sb{idx}_s3"), "to": format!("sb{idx}_guard") }));
    ops
}

#[tokio::test]
async fn labelled_prompts_rank_intended_playbook_above_similarly_named_siblings() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let mut ops = Vec::new();
    for (idx, (key, subject, ws, wins)) in SIBLING_PLAYBOOKS.iter().enumerate() {
        let family = SIBLING_FAMILIES
            .iter()
            .find(|f| f.key == *key)
            .unwrap_or_else(|| panic!("family {key}"));
        ops.extend(sibling_playbook_ops(idx, family, subject, ws, *wins));
    }
    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({ "agent": "claude-code", "operations": ops })),
    )
    .await;
    let ids: Vec<String> = (0..SIBLING_PLAYBOOKS.len())
        .map(|idx| {
            applied["results"][idx * 13 + 1]["id"]
                .as_str()
                .unwrap_or_else(|| panic!("sb{idx}_pb: {applied}"))
                .to_owned()
        })
        .collect();

    let targeted: [(&str, &str, usize); 9] = [
        (
            "homelab",
            "the ledger got corrupted overnight, restore the ledger from backup",
            0,
        ),
        (
            "rhighs",
            "restore postgres from backup after the failed upgrade",
            2,
        ),
        (
            "superaligned",
            "restore the media library from backup, half the files are gone",
            1,
        ),
        (
            "superaligned",
            "the stripe api key leaked, rotate the stripe credentials now",
            3,
        ),
        (
            "endurance",
            "cloudflare tunnel credentials expired, rotate them",
            4,
        ),
        ("superaligned", "deploy the engine server to production", 6),
        (
            "superaligned-platform",
            "deploy the docs site to production",
            7,
        ),
        (
            "homelab",
            "ticket search results are stale, rebuild the ticket search index",
            9,
        ),
        (
            "rhighs",
            "memory search is missing new records, rebuild the memory search index",
            10,
        ),
    ];
    let negatives: [(&str, &str); 9] = [
        ("homelab", "rename the button label on the settings page"),
        (
            "superaligned",
            "why does the ledger total show a rounding error",
        ),
        ("endurance", "add unit test for the credentials parser"),
        ("superaligned", "backup"),
        ("rhighs", "search"),
        ("homelab", "refactor superaligned error handling"),
        (
            "superaligned-platform",
            "why is postgres query slow on user table",
        ),
        ("homelab", "debug docker container network timeout"),
        ("superaligned", "deploy"),
    ];

    let recall = |workspace: &'static str, prompt: &'static str| async move {
        json_ok(
            port,
            None,
            "POST",
            "/v1/recalls",
            Some(json!({
                "prompt": prompt,
                "workspace": workspace,
                "strictWorkspace": false,
                "budgetTokens": 1200,
                "withMemories": true
            })),
        )
        .await
    };

    let mut hits = 0usize;
    let mut misses = Vec::new();
    for (ws, prompt, want) in targeted {
        let res = recall(ws, prompt).await;
        if res["playbookIds"][0] == json!(ids[want]) {
            hits += 1;
        } else {
            let got = res["playbookIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| ids.iter().position(|x| Some(x.as_str()) == id.as_str()))
                .map(|i| format!("{} {}", SIBLING_PLAYBOOKS[i].0, SIBLING_PLAYBOOKS[i].1))
                .collect::<Vec<_>>();
            misses.push(format!("{prompt:?} in {ws}: got {got:?}"));
        }
    }
    let mut false_positives = Vec::new();
    for (ws, prompt) in negatives {
        let res = recall(ws, prompt).await;
        if res.get("playbookIds").is_some() {
            false_positives.push(format!("{prompt:?} in {ws}: {}", res["playbookIds"]));
        }
    }
    assert_eq!(hits, 9, "{misses:#?}");
    assert!(false_positives.is_empty(), "{false_positives:#?}");

    live.stop().await;
}

#[tokio::test]
async fn playbook_report_appends_step_recovery_deduped_capped_and_preserves_counters() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let created = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "pb_rel",
                    "type": "playbook",
                    "properties": {
                        "name": "OSS Release Pipeline",
                        "intent": "Cut and verify an OSS release cleanly",
                        "workspace": "superaligned",
                        "lifecycle": "active"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "step",
                    "properties": {
                        "title": "Sync OpenAPI Contracts",
                        "action": "cargo run --bin sync-sdk-contracts",
                        "order": 1
                    }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_rel", "to": "s1" }
            ]
        })),
    )
    .await;
    let pb_id = created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("pb_id: {created}"))
        .to_owned();
    let step_id = created["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("step_id: {created}"))
        .to_owned();

    let fail_a = mcp_call(
        port,
        None,
        "playbook_report",
        json!({
            "id": pb_id,
            "outcome": "failed",
            "agent": "codex",
            "failed_step_id": step_id,
            "note": "empty OpenAPI output",
            "recovery": "Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts"
        }),
    )
    .await;
    assert_eq!(fail_a["ok"], json!(true), "{fail_a}");
    assert_eq!(fail_a["playbook"]["failureCount"], json!(1), "{fail_a}");
    assert_eq!(fail_a["playbook"]["successCount"], json!(0), "{fail_a}");
    assert_eq!(
        fail_a["playbook"]["steps"][0]["onFailure"],
        json!("Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts"),
        "{fail_a}"
    );

    let rec_b = mcp_call(
        port,
        None,
        "playbook_report",
        json!({
            "id": pb_id,
            "outcome": "recovered",
            "agent": "codex",
            "failed_step_id": step_id,
            "recovery": "Amend commit after sync-sdk-contracts"
        }),
    )
    .await;
    assert_eq!(rec_b["ok"], json!(true), "{rec_b}");
    assert_eq!(rec_b["playbook"]["lifecycle"], json!("active"), "{rec_b}");
    assert_eq!(rec_b["playbook"]["failureCount"], json!(2), "{rec_b}");
    assert_eq!(rec_b["playbook"]["successCount"], json!(1), "{rec_b}");
    assert_eq!(
        rec_b["playbook"]["steps"][0]["onFailure"],
        json!(
            "Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts | Amend commit after sync-sdk-contracts"
        ),
        "{rec_b}"
    );

    let dup_b = mcp_call(
        port,
        None,
        "playbook_report",
        json!({
            "id": pb_id,
            "outcome": "recovered",
            "agent": "codex",
            "failed_step_id": step_id,
            "recovery": "  AMEND COMMIT AFTER SYNC-SDK-CONTRACTS  "
        }),
    )
    .await;
    assert_eq!(dup_b["ok"], json!(true), "{dup_b}");
    assert_eq!(dup_b["playbook"]["failureCount"], json!(3), "{dup_b}");
    assert_eq!(dup_b["playbook"]["successCount"], json!(2), "{dup_b}");
    assert_eq!(
        dup_b["playbook"]["steps"][0]["onFailure"],
        json!(
            "Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts | Amend commit after sync-sdk-contracts"
        ),
        "{dup_b}"
    );

    let dup_event = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "playbook.recovered",
            "targets": [pb_id],
            "itemId": step_id,
            "agent": "codex",
            "payload": {
                "recovery": "  amend commit after sync-sdk-contracts  "
            }
        })),
    )
    .await;
    assert_eq!(dup_event["updatedNodes"], json!([pb_id]), "{dup_event}");

    let mut expected_fail = 4;
    let mut expected_succ = 3;
    for (recovery, expected_on_failure) in [
        (
            "Recovery C",
            "Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts | Amend commit after sync-sdk-contracts | Recovery C",
        ),
        (
            "Recovery D",
            "Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts | Amend commit after sync-sdk-contracts | Recovery C | Recovery D",
        ),
        (
            "Recovery E",
            "Unset RUSTUP_TOOLCHAIN and rerun sync-sdk-contracts | Amend commit after sync-sdk-contracts | Recovery C | Recovery D | Recovery E",
        ),
        (
            "Recovery F",
            "Amend commit after sync-sdk-contracts | Recovery C | Recovery D | Recovery E | Recovery F",
        ),
    ] {
        let rep = mcp_call(
            port,
            None,
            "playbook_report",
            json!({
                "id": pb_id,
                "outcome": "recovered",
                "agent": "claude-code",
                "failed_step_id": step_id,
                "recovery": recovery
            }),
        )
        .await;
        expected_fail += 1;
        expected_succ += 1;
        assert_eq!(
            rep["playbook"]["failureCount"],
            json!(expected_fail),
            "{rep}"
        );
        assert_eq!(
            rep["playbook"]["successCount"],
            json!(expected_succ),
            "{rep}"
        );
        assert_eq!(
            rep["playbook"]["steps"][0]["onFailure"],
            json!(expected_on_failure),
            "{rep}"
        );
    }

    let step_edit = mcp_call(
        port,
        None,
        "update",
        json!({
            "id": step_id,
            "type": "step",
            "properties": {
                "title": "Sync OpenAPI Contracts",
                "action": "cargo run --bin sync-sdk-contracts",
                "order": 1,
                "on_failure": "Curated step guidance"
            }
        }),
    )
    .await;
    assert_eq!(step_edit["results"][0]["id"], json!(step_id), "{step_edit}");

    let listed = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/playbooks?workspace=superaligned",
        None,
    )
    .await;
    let pb = listed["playbooks"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["id"] == pb_id))
        .unwrap_or_else(|| panic!("playbook missing after step update: {listed}"));
    assert_eq!(pb["failureCount"], json!(expected_fail), "{pb}");
    assert_eq!(pb["successCount"], json!(expected_succ), "{pb}");
    assert_eq!(
        pb["steps"][0]["onFailure"],
        json!("Curated step guidance"),
        "{pb}"
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "onto_custom_patch", "schema": "metamodel"})),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_custom_patch/schema/import",
        Some(json!({
            "name": "custom_patch_replace",
            "node_types": [
                { "name": "fact", "kind": "category", "fallback": true },
                {
                    "name": "runbook",
                    "properties": [{ "name": "name", "value_type": "string", "required": true }]
                },
                {
                    "name": "task",
                    "properties": [
                        { "name": "title", "value_type": "string", "required": true },
                        { "name": "note", "value_type": "string" }
                    ]
                }
            ],
            "edge_types": [
                { "name": "has_task", "domain": ["runbook"], "range": ["task"] }
            ],
            "signals": [
                {
                    "kind": "runbook.noted",
                    "target_types": ["runbook"],
                    "ops": [
                        { "op": "patch_item", "prop": "note", "payload_field": "note" }
                    ]
                }
            ]
        })),
    )
    .await;

    let exported = json_ok(
        port,
        None,
        "GET",
        "/v1/graphs/onto_custom_patch/schema",
        None,
    )
    .await;
    assert_eq!(
        exported["signals"][0]["ops"][0],
        json!({ "op": "patch_item", "prop": "note", "payload_field": "note" }),
        "{exported}"
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({"name": "custom_patch", "schema": {"graph": "onto_custom_patch"}})),
    )
    .await;

    let custom_nodes = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/custom_patch/apply",
        Some(json!({
            "operations": [
                { "op": "add_node", "ref_id": "rb", "type": "runbook", "properties": { "name": "RB" } },
                { "op": "add_node", "ref_id": "t1", "type": "task", "properties": { "title": "T1" } },
                { "op": "add_edge", "type": "has_task", "from": "rb", "to": "t1" }
            ]
        })),
    )
    .await;
    let rb_id = custom_nodes["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("rb_id: {custom_nodes}"))
        .to_owned();
    let task_id = custom_nodes["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("task_id: {custom_nodes}"))
        .to_owned();

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/custom_patch/events",
        Some(json!({
            "kind": "runbook.noted",
            "targets": [rb_id],
            "itemId": task_id,
            "payload": { "note": "First" }
        })),
    )
    .await;
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/custom_patch/events",
        Some(json!({
            "kind": "runbook.noted",
            "targets": [rb_id],
            "itemId": task_id,
            "payload": { "note": "Second" }
        })),
    )
    .await;
    let task_node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/custom_patch/nodes/{task_id}"),
        None,
    )
    .await;
    assert_eq!(
        task_node["properties"]["note"],
        json!("Second"),
        "{task_node}"
    );

    live.stop().await;
}

async fn add_playbook(port: u16, token: Option<&str>, graph: &str, name: &str) -> String {
    let created = json_ok(
        port,
        token,
        "POST",
        &format!("/v1/graphs/{graph}/apply"),
        Some(json!({
            "operations": [
                { "op": "add_node", "ref_id": "pb", "type": "playbook", "properties": { "name": name } },
                {
                    "op": "add_node",
                    "ref_id": "s1",
                    "type": "step",
                    "properties": { "title": "Check", "action": "make check", "order": 1 }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb", "to": "s1" }
            ]
        })),
    )
    .await;
    created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("playbook id: {created}"))
        .to_owned()
}

async fn report(
    port: u16,
    token: Option<&str>,
    graph: &str,
    id: &str,
    outcome: &str,
    session: Option<&str>,
) -> (i64, i64) {
    let res = json_ok(
        port,
        token,
        "POST",
        &format!("/v1/internal/graphs/{graph}/playbooks/{id}/report"),
        Some(json!({ "outcome": outcome, "sessionKey": session })),
    )
    .await;
    outcome_counts(&res["playbook"])
}

fn outcome_counts(pb: &Value) -> (i64, i64) {
    let n = |key: &str| pb[key].as_i64().unwrap_or_else(|| panic!("{key}: {pb}"));
    (n("successCount"), n("failureCount"))
}

#[tokio::test]
async fn a_session_counts_one_outcome_per_playbook() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let pb = add_playbook(port, None, "default", "Release the engine").await;
    let other = add_playbook(port, None, "default", "Rotate the keys").await;

    let s1 = Some("s1");
    assert_eq!(
        report(port, None, "default", &pb, "succeeded", s1).await,
        (1, 0)
    );
    assert_eq!(
        report(port, None, "default", &pb, "succeeded", s1).await,
        (1, 0)
    );
    let tool = mcp_call(
        port,
        None,
        "playbook_report",
        json!({ "id": pb, "outcome": "succeeded", "session_key": "s1" }),
    )
    .await;
    assert_eq!(outcome_counts(&tool["playbook"]), (1, 0), "{tool}");
    let event = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({ "kind": "playbook.succeeded", "targets": [pb], "sessionKey": "s1" })),
    )
    .await;
    assert_eq!(event["event"]["kind"], json!("playbook.succeeded"));

    let s2 = Some("s2");
    for (outcome, want) in [
        ("failed", (1, 1)),
        ("failed", (1, 1)),
        ("succeeded", (2, 0)),
        ("recovered", (2, 1)),
        ("stale", (2, 1)),
        ("recovered", (2, 1)),
        ("failed", (1, 1)),
        ("succeeded", (2, 0)),
    ] {
        assert_eq!(
            report(port, None, "default", &pb, outcome, s2).await,
            want,
            "{outcome}"
        );
    }

    assert_eq!(
        report(port, None, "default", &other, "failed", s1).await,
        (0, 1)
    );
    assert_eq!(
        report(port, None, "default", &pb, "succeeded", None).await,
        (3, 0)
    );
    assert_eq!(
        report(port, None, "default", &pb, "succeeded", None).await,
        (4, 0)
    );

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "operations": [{
                "op": "set_node",
                "id": pb,
                "type": "playbook",
                "properties": { "name": "Release the engine", "success_count": 0 }
            }]
        })),
    )
    .await;
    assert_eq!(
        report(port, None, "default", &pb, "failed", s1).await,
        (0, 1)
    );

    live.stop().await;
}

#[tokio::test]
async fn one_session_key_counts_apart_for_each_user_and_graph() {
    let (live, _dir) = start(auth_extra()).await;
    let port = live.port();
    let (ada, bob) = (Some(ADMIN_TOK), Some(ALPHA_RW_TOK));
    for graph in ["alpha", "beta"] {
        let _ = json_ok(
            port,
            ada,
            "POST",
            "/v1/graphs",
            Some(json!({ "name": graph, "schema": "default" })),
        )
        .await;
    }
    let pb = add_playbook(port, ada, "alpha", "Release the engine").await;
    let twin = add_playbook(port, ada, "beta", "Release the engine").await;

    let s = Some("s1");
    assert_eq!(
        report(port, ada, "alpha", &pb, "succeeded", s).await,
        (1, 0)
    );
    assert_eq!(report(port, bob, "alpha", &pb, "failed", s).await, (1, 1));
    assert_eq!(report(port, ada, "beta", &twin, "failed", s).await, (0, 1));
    assert_eq!(report(port, ada, "alpha", &pb, "failed", s).await, (0, 2));
    assert_eq!(
        report(port, bob, "alpha", &pb, "succeeded", s).await,
        (1, 1)
    );
    assert_eq!(report(port, ada, "beta", &twin, "failed", s).await, (0, 1));

    live.stop().await;
}

#[tokio::test]
async fn reports_at_the_same_time_count_once_per_session() {
    let (live, dir) = start(json!({})).await;
    let port = live.port();
    let pb = add_playbook(port, None, "default", "Release the engine").await;
    let twin = start_on(&dir, json!({})).await;
    let ports = [port, twin.port()];

    let send = async |jobs: Vec<(&'static str, String)>| {
        let mut set = tokio::task::JoinSet::new();
        for (i, (outcome, session)) in jobs.into_iter().enumerate() {
            let pb = pb.clone();
            let port = ports[i % 2];
            set.spawn(
                async move { report(port, None, "default", &pb, outcome, Some(&session)).await },
            );
        }
        set.join_all().await;
    };

    send((0..12).map(|_| ("succeeded", "same".to_owned())).collect()).await;
    assert_eq!(
        report(port, None, "default", &pb, "succeeded", Some("same")).await,
        (1, 0)
    );

    send(
        (0..12)
            .map(|i| ("succeeded", format!("own-{}", i / 2)))
            .collect(),
    )
    .await;
    assert_eq!(
        report(port, None, "default", &pb, "succeeded", Some("same")).await,
        (7, 0)
    );

    send(
        (0..12)
            .map(|i| {
                let outcome = if i % 3 == 0 { "failed" } else { "succeeded" };
                (outcome, "mixed".to_owned())
            })
            .collect(),
    )
    .await;
    let (ok, bad) = report(port, None, "default", &pb, "succeeded", Some("same")).await;
    assert_eq!(ok + bad, 8, "{ok} succeeded, {bad} failed");

    twin.stop().await;
    live.stop().await;
}

#[tokio::test]
async fn only_a_per_session_inc_counts_once_per_session() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "onto_guide", "schema": "metamodel" })),
    )
    .await;
    let once = json!({ "op": "inc", "prop": "readers", "delta": 1, "per_session": true });
    let every = json!({ "op": "inc", "prop": "reads", "delta": 1 });
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/onto_guide/schema/import",
        Some(json!({
            "name": "guides",
            "node_types": [
                { "name": "fact", "kind": "category", "fallback": true },
                {
                    "name": "guide",
                    "properties": [
                        { "name": "name", "value_type": "string", "required": true },
                        { "name": "reads", "value_type": "integer" },
                        { "name": "readers", "value_type": "integer" }
                    ]
                }
            ],
            "edge_types": [{ "name": "about", "domain": ["fact"], "range": ["guide"] }],
            "signals": [{ "kind": "guide.read", "target_types": ["guide"], "ops": [every, once] }]
        })),
    )
    .await;
    let exported = json_ok(port, None, "GET", "/v1/graphs/onto_guide/schema", None).await;
    assert_eq!(
        exported["signals"][0]["ops"],
        json!([every, once]),
        "{exported}"
    );
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs",
        Some(json!({ "name": "guides", "schema": { "graph": "onto_guide" } })),
    )
    .await;
    let created = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/guides/apply",
        Some(json!({
            "operations": [{ "op": "add_node", "type": "guide", "properties": { "name": "Setup" } }]
        })),
    )
    .await;
    let id = created["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("guide id: {created}"));
    for session in ["s1", "s1", "s2", "s1"] {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/guides/events",
            Some(json!({ "kind": "guide.read", "targets": [id], "sessionKey": session })),
        )
        .await;
    }
    let node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/guides/nodes/{id}"),
        None,
    )
    .await;
    assert_eq!(node["properties"]["reads"], json!(4), "{node}");
    assert_eq!(node["properties"]["readers"], json!(2), "{node}");

    live.stop().await;
}

#[tokio::test]
async fn usage_events_track_counts_demote_unused_and_list_retraction_candidates() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let write_pair_1 = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "session_key": "sess-pair-1",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "pair_1",
                    "category": "fact",
                    "origin": "explicit",
                    "content": "canary cluster deploys use bluegreen traffic shifting on port 8443 alpha",
                    "workspace": "ops-usage"
                }
            ]
        })),
    )
    .await;
    let write_pair_2 = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "session_key": "sess-pair-2",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "pair_2",
                    "category": "fact",
                    "origin": "explicit",
                    "content": "canary cluster deploys use bluegreen traffic shifting on port 8443 beta",
                    "workspace": "ops-usage"
                }
            ]
        })),
    )
    .await;
    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "session_key": "sess-rest",
            "operations": [
                {
                    "op": "write",
                    "ref_id": "stale_bad",
                    "category": "fact",
                    "origin": "explicit",
                    "content": "legacy staging database listens on port 5432 without tls",
                    "workspace": "ops-usage"
                },
                {
                    "op": "write",
                    "ref_id": "two_bad",
                    "category": "fact",
                    "origin": "explicit",
                    "content": "secondary cache runs on redis port 6379",
                    "workspace": "ops-usage"
                },
                {
                    "op": "write",
                    "ref_id": "other_ws_bad",
                    "category": "fact",
                    "origin": "explicit",
                    "content": "billing worker retries on port 9001",
                    "workspace": "other-usage"
                },
                {
                    "op": "write",
                    "ref_id": "untouched",
                    "category": "fact",
                    "origin": "explicit",
                    "content": "untouched memory with zero usage events",
                    "workspace": "ops-usage"
                }
            ]
        })),
    )
    .await;
    let pair_1 = write_pair_1["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing pair_1 id: {write_pair_1}"))
        .to_owned();
    let pair_2 = write_pair_2["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing pair_2 id: {write_pair_2}"))
        .to_owned();
    let id_at = |idx: usize| -> String {
        applied["results"][idx]["id"]
            .as_str()
            .unwrap_or_else(|| panic!("missing id at {idx}: {applied}"))
            .to_owned()
    };
    let stale_bad = id_at(0);
    let two_bad = id_at(1);
    let other_ws_bad = id_at(2);
    let untouched = id_at(3);

    let before_recall = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "canary cluster deploys bluegreen traffic shifting port 8443",
            "workspace": "ops-usage",
            "withMemories": true,
            "minRelevance": 0.0
        })),
    )
    .await;
    let before_ids: Vec<String> = before_recall["memories"]
        .as_array()
        .unwrap_or_else(|| panic!("missing memories: {before_recall}"))
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .filter(|id| id == &pair_1 || id == &pair_2)
        .collect();
    assert_eq!(before_ids.len(), 2, "{before_recall}");
    let demote_id = before_ids[0].clone();
    let keep_id = before_ids[1].clone();

    let bad_used = req(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "memory.used",
            "targets": [demote_id],
            "payload": { "verdict": "bogus" }
        })),
    )
    .await;
    assert_eq!(bad_used.status, 400, "{:?}", bad_used.body);

    let bad_usefulness = req(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "memory.usefulness",
            "targets": [demote_id],
            "payload": {
                "items": [{ "id": demote_id, "kind": "memory", "verdict": "nope" }]
            }
        })),
    )
    .await;
    assert_eq!(bad_usefulness.status, 400, "{:?}", bad_usefulness.body);

    for _ in 0..3 {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.injected",
                "sessionKey": "s-live",
                "agent": "claude-code",
                "workspace": "ops-usage",
                "targets": [demote_id, keep_id, stale_bad],
                "payload": {
                    "hookEvent": "UserPromptSubmit",
                    "tokensInjected": 60,
                    "items": [
                        { "id": demote_id, "kind": "memory", "tokens": 20 },
                        { "id": keep_id, "kind": "memory", "tokens": 20 },
                        { "id": stale_bad, "kind": "memory", "tokens": 20 }
                    ],
                    "dropped": []
                }
            })),
        )
        .await;
    }

    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "memory.injected",
            "sessionKey": "s-holdout",
            "agent": "claude-code",
            "workspace": "ops-usage",
            "targets": [demote_id],
            "payload": {
                "hookEvent": "UserPromptSubmit",
                "holdout": true,
                "tokensInjected": 20,
                "items": [{ "id": demote_id, "kind": "memory", "tokens": 20 }],
                "dropped": []
            }
        })),
    )
    .await;

    for _ in 0..3 {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.usefulness",
                "sessionKey": "s-live",
                "agent": "claude-code",
                "workspace": "ops-usage",
                "targets": [demote_id, keep_id],
                "payload": {
                    "items": [
                        { "id": demote_id, "kind": "memory", "verdict": "unused", "signal": null },
                        { "id": keep_id, "kind": "memory", "verdict": "used", "signal": "quote" }
                    ],
                    "used": 1,
                    "unused": 1,
                    "misleading": 0
                }
            })),
        )
        .await;
    }

    for _ in 0..2 {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.used",
                "workspace": "ops-usage",
                "targets": [demote_id],
                "payload": { "verdict": "unused" }
            })),
        )
        .await;
    }

    for _ in 0..2 {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.usefulness",
                "sessionKey": "s-mislead",
                "agent": "codex",
                "workspace": "ops-usage",
                "targets": [stale_bad, two_bad],
                "payload": {
                    "items": [
                        { "id": stale_bad, "kind": "memory", "verdict": "misleading", "signal": "correct" },
                        { "id": two_bad, "kind": "memory", "verdict": "misleading", "signal": "correct" }
                    ],
                    "used": 0,
                    "unused": 0,
                    "misleading": 2
                }
            })),
        )
        .await;
    }
    let _ = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(json!({
            "kind": "memory.used",
            "workspace": "ops-usage",
            "targets": [stale_bad],
            "payload": { "verdict": "misleading" }
        })),
    )
    .await;
    for _ in 0..3 {
        let _ = json_ok(
            port,
            None,
            "POST",
            "/v1/graphs/default/events",
            Some(json!({
                "kind": "memory.used",
                "workspace": "other-usage",
                "targets": [other_ws_bad],
                "payload": { "verdict": "misleading" }
            })),
        )
        .await;
    }

    let demote_node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{demote_id}"),
        None,
    )
    .await;
    assert_eq!(
        demote_node["properties"]["usage"],
        json!({ "delivered": 3, "judged": 5, "used": 0, "misleading": 0 }),
        "{demote_node}"
    );

    let keep_node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{keep_id}"),
        None,
    )
    .await;
    assert_eq!(
        keep_node["properties"]["usage"],
        json!({ "delivered": 3, "judged": 3, "used": 3, "misleading": 0 }),
        "{keep_node}"
    );

    let untouched_node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{untouched}"),
        None,
    )
    .await;
    assert!(
        untouched_node["properties"].get("usage").is_none(),
        "{untouched_node}"
    );

    let after_recall = json_ok(
        port,
        None,
        "POST",
        "/v1/recalls",
        Some(json!({
            "prompt": "canary cluster deploys bluegreen traffic shifting port 8443",
            "workspace": "ops-usage",
            "withMemories": true,
            "minRelevance": 0.0
        })),
    )
    .await;
    let after_ids: Vec<String> = after_recall["memories"]
        .as_array()
        .unwrap_or_else(|| panic!("missing memories: {after_recall}"))
        .iter()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .filter(|id| id == &pair_1 || id == &pair_2)
        .collect();
    assert_eq!(
        after_ids,
        vec![keep_id.clone(), demote_id.clone()],
        "expected demoted memory {demote_id} to rank below {keep_id}: {after_recall}"
    );

    let reuse_ws = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7&workspace=ops-usage",
        None,
    )
    .await;
    assert_eq!(
        reuse_ws["retractionCandidates"],
        json!([{
            "id": stale_bad,
            "contentPreview": "legacy staging database listens on port 5432 without tls",
            "delivered": 3,
            "judged": 3,
            "used": 0,
            "misleading": 3,
            "workspace": "ops-usage"
        }]),
        "{reuse_ws}"
    );

    let reuse_all = json_ok(
        port,
        None,
        "GET",
        "/v1/internal/graphs/default/reuse?days=7",
        None,
    )
    .await;
    let all_cand_ids: Vec<&str> = reuse_all["retractionCandidates"]
        .as_array()
        .unwrap_or_else(|| panic!("missing retractionCandidates: {reuse_all}"))
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert!(all_cand_ids.contains(&stale_bad.as_str()), "{reuse_all}");
    assert!(all_cand_ids.contains(&other_ws_bad.as_str()), "{reuse_all}");
    assert!(!all_cand_ids.contains(&two_bad.as_str()), "{reuse_all}");

    let stale_node = json_ok(
        port,
        None,
        "GET",
        &format!("/v1/graphs/default/nodes/{stale_bad}"),
        None,
    )
    .await;
    assert!(
        stale_node.get("invalid_at").is_none() || stale_node["invalid_at"].is_null(),
        "retraction candidates must never be auto-retracted: {stale_node}"
    );
    assert_eq!(
        stale_node["properties"]["usage"],
        json!({ "delivered": 3, "judged": 3, "used": 0, "misleading": 3 }),
        "{stale_node}"
    );

    live.stop().await;
}

#[tokio::test]
async fn a_replaced_playbook_keeps_the_outcomes_that_were_left_out() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let schema = json!({
        "name": "ops",
        "node_types": [
            { "name": "fact", "kind": "category", "fallback": true },
            {
                "name": "runbook",
                "role": "composite",
                "properties": [{ "name": "name", "value_type": "string", "required": true }]
            },
            {
                "name": "stage",
                "role": "composite_item",
                "properties": [{ "name": "title", "value_type": "string", "required": true }]
            }
        ],
        "edge_types": [
            { "name": "first_stage", "role": "entry", "domain": ["runbook"], "range": ["stage"] }
        ]
    });
    for (target, body) in [
        (
            "/v1/graphs",
            json!({ "name": "onto_ops", "schema": "metamodel" }),
        ),
        ("/v1/graphs/onto_ops/schema/import", schema),
        ("/v1/graphs", json!({ "name": "ops", "schema": "onto_ops" })),
    ] {
        let _ = json_ok(port, None, "POST", target, Some(body)).await;
    }
    let props = |graph: &str, id: &str| {
        let target = format!("/v1/graphs/{graph}/nodes/{id}");
        async move { json_ok(port, None, "GET", &target, None).await["properties"].clone() }
    };
    let replace = |graph: &str, id: &str, kind: &str, props: Value, mcp: bool| {
        let target = format!("/v1/graphs/{graph}/apply");
        let mut op = json!({ "id": id, "type": kind, "properties": props });
        if mcp {
            op["graph"] = json!(graph);
        } else {
            op["op"] = json!("set_node");
        }
        async move {
            if mcp {
                mcp_call(port, None, "update", op).await
            } else {
                let body = json!({ "operations": [op] });
                json_ok(port, None, "POST", &target, Some(body)).await
            }
        }
    };

    for (graph, root, item, entry) in [
        ("default", "playbook", "step", "starts_at"),
        ("ops", "runbook", "stage", "first_stage"),
    ] {
        for mcp in [false, true] {
            let made = json_ok(
                port,
                None,
                "POST",
                &format!("/v1/graphs/{graph}/apply"),
                Some(json!({
                    "operations": [
                        {
                            "op": "add_node",
                            "ref_id": "r",
                            "type": root,
                            "properties": { "name": format!("Release {mcp}"), "intent": "Ship" }
                        },
                        {
                            "op": "add_node",
                            "ref_id": "i",
                            "type": item,
                            "properties": { "title": "Tag", "action": "git tag", "success_count": 5 }
                        },
                        { "op": "add_edge", "type": entry, "from": "r", "to": "i" }
                    ]
                })),
            )
            .await;
            let id = made["results"][0]["id"].as_str().unwrap_or_default();
            let step = made["results"][1]["id"].as_str().unwrap_or_default();
            for (outcome, note) in [
                ("failed", None),
                ("succeeded", None),
                ("stale", Some("Moved")),
            ] {
                let _ = json_ok(
                    port,
                    None,
                    "POST",
                    &format!("/v1/internal/graphs/{graph}/playbooks/{id}/report"),
                    Some(json!({ "outcome": outcome, "agent": "codex", "note": note })),
                )
                .await;
            }
            let was = props(graph, id).await;
            assert_eq!(was["stale_reason"], "Moved", "{was}");
            assert!(was["last_verified_at"].is_string(), "{was}");

            let _ = replace(graph, id, root, json!({ "name": "Release" }), mcp).await;
            assert_eq!(
                props(graph, id).await,
                json!({
                    "name": "Release",
                    "success_count": 1,
                    "failure_count": 1,
                    "last_verified_at": was["last_verified_at"],
                    "last_agent": "codex"
                }),
                "{graph} mcp={mcp}"
            );

            let sent = json!({
                "name": "Release",
                "success_count": 0,
                "failure_count": 7,
                "last_verified_at": null,
                "last_agent": "pi"
            });
            let _ = replace(graph, id, root, sent.clone(), mcp).await;
            assert_eq!(props(graph, id).await, sent, "{graph} mcp={mcp}");

            let bare = json!({ "title": "Tag", "action": "git tag -s" });
            let _ = replace(graph, step, item, bare.clone(), mcp).await;
            assert_eq!(props(graph, step).await, bare, "{graph} mcp={mcp}");
        }
    }

    live.stop().await;
}

const RELEASE_STEPS: [&str; 2] = ["git tag v1.0.0-rc.1", "gh release edit --latest"];

async fn add_release(port: u16, runs: [i64; 2]) -> Vec<String> {
    add_release_playbook(port, "Desktop release", "codex", runs, &RELEASE_STEPS, None).await
}

async fn report_status(port: u16, id: &str, body: Value) -> (u16, Value) {
    let target = format!("/v1/internal/graphs/default/playbooks/{id}/report");
    let res = req(port, None, "POST", &target, Some(body)).await;
    (
        res.status,
        serde_json::from_str(&res.body).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_report_on_a_joined_playbook_counts_once_for_the_kept_one() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let count = async |id: &str, outcome: &str, session: Option<&str>| {
        report(port, None, "default", id, outcome, session).await
    };
    let first = add_release(port, [0, 0]).await;
    let second = add_release(port, [5, 0]).await;
    assert_eq!(count(&first[0], "succeeded", Some("s1")).await, (1, 0));
    assert_eq!(count(&first[0], "failed", Some("s2")).await, (1, 1));
    assert_eq!(joined_by_consolidation(port, json!({})).await, [1, 1]);

    assert_eq!(count(&second[0], "succeeded", Some("s1")).await, (6, 1));
    assert_eq!(count(&first[0], "succeeded", Some("s1")).await, (6, 1));
    assert_eq!(count(&first[0], "succeeded", Some("s2")).await, (7, 0));
    assert_eq!(count(&first[0], "failed", Some("s3")).await, (7, 1));
    assert_eq!(count(&first[0], "succeeded", None).await, (8, 1));
    assert_eq!(count(&first[0], "succeeded", None).await, (9, 1));

    let third = add_release(port, [20, 0]).await;
    assert_eq!(joined_by_consolidation(port, json!({})).await, [1, 1]);
    assert_eq!(count(&third[0], "failed", Some("s1")).await, (28, 2));
    assert_eq!(count(&second[0], "failed", Some("s1")).await, (28, 2));
    assert_eq!(count(&first[0], "succeeded", Some("s3")).await, (29, 1));
    let told = mcp_call(
        port,
        None,
        "playbook_report",
        json!({"id": first[0], "outcome": "succeeded", "session_key": "s4"}),
    )
    .await;
    assert_eq!(told["playbook"]["id"], json!(third[0]), "{told}");
    let event = json!({
        "kind": "playbook.failed",
        "targets": [first[0], second[0]],
        "sessionKey": "s5"
    });
    let target = "/v1/graphs/default/events";
    let sent = json_ok(port, None, "POST", target, Some(event)).await;
    assert_eq!(sent["updatedNodes"], json!([third[0]]), "{sent}");
    assert_eq!(count(&first[0], "failed", Some("s5")).await, (30, 2));

    live.stop().await;
}

#[tokio::test]
async fn a_report_on_a_joined_playbook_finds_the_kept_step_or_goes_without() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let step = async |id: &str| {
        let target = format!("/v1/graphs/default/nodes/{id}");
        json_ok(port, None, "GET", &target, None).await["properties"]["on_failure"].clone()
    };
    let failed = |step: &str, session: &str, recovery: &str| {
        json!({
            "outcome": "failed",
            "sessionKey": session,
            "failedStepId": step,
            "guard": { "content": format!("Never {recovery}."), "recovery": recovery }
        })
    };
    let first = add_release(port, [0, 0]).await;
    let second = add_release(port, [1, 0]).await;
    assert_eq!(joined_by_consolidation(port, json!({})).await, [1, 1]);
    let third = add_release(port, [9, 0]).await;
    assert_eq!(joined_by_consolidation(port, json!({})).await, [1, 1]);
    let (status, body) = report_status(port, &first[0], failed(&first[2], "s1", "retry")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(outcome_counts(&body["playbook"]), (10, 1));
    assert_eq!(step(&third[2]).await, json!("retry"));
    assert_eq!(
        body["playbook"]["steps"][1]["guards"][0]["content"], "Never retry.",
        "{body}"
    );
    let event = json!({
        "kind": "playbook.failed",
        "targets": [second[0]],
        "itemId": second[1],
        "sessionKey": "s2",
        "payload": { "recovery": "sign in" }
    });
    json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/events",
        Some(event.clone()),
    )
    .await;
    assert_eq!(step(&third[1]).await, json!("sign in"));

    let keep = add_release_playbook(port, "Website", "codex", [1, 0], &["pnpm build"], None).await;
    let dup = add_release_playbook(port, "Web site", "codex", [0, 0], &["pnpm run"], None).await;
    let merge = format!("/v1/internal/graphs/default/playbooks/{}/merge", keep[0]);
    let body = json!({ "duplicateId": dup[0] });
    json_ok(port, None, "POST", &merge, Some(body)).await;
    let (status, body) = report_status(port, &dup[0], failed(&dup[1], "s1", "clean")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["playbook"]["id"], json!(keep[0]));
    assert_eq!(outcome_counts(&body["playbook"]), (1, 1));
    assert_eq!(step(&keep[1]).await, Value::Null);
    assert_eq!(
        body["playbook"]["guards"][0]["content"], "Never clean.",
        "{body}"
    );
    let mut event = event;
    event["targets"] = json!([dup[0]]);
    event["itemId"] = json!(dup[1]);
    let target = "/v1/graphs/default/events";
    let sent = json_ok(port, None, "POST", target, Some(event)).await;
    assert_eq!(sent["updatedNodes"], json!([keep[0]]), "{sent}");
    assert_eq!(step(&keep[1]).await, Value::Null);
    let (status, body) = report_status(port, &keep[0], failed(&third[1], "s3", "wait")).await;
    assert_eq!(status, 400, "{body}");

    live.stop().await;
}

#[tokio::test]
async fn only_a_joined_playbook_that_was_not_erased_passes_its_reports_on() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let status = async |id: &str| {
        report_status(port, id, json!({ "outcome": "succeeded" }))
            .await
            .0
    };
    let remove = async |target: String| {
        let res = req(port, None, "DELETE", &target, None).await;
        assert!(res.status < 300, "{target}: {} {}", res.status, res.body);
    };
    let erase = async |id: &str| remove(format!("/v1/graphs/default/nodes/{id}")).await;
    let withdraw =
        async |id: &str| remove(format!("/v1/internal/graphs/default/playbooks/{id}")).await;

    let alone = add_release(port, [0, 0]).await;
    withdraw(&alone[0]).await;
    assert_eq!(status(&alone[0]).await, 404);
    let alone = add_release(port, [0, 0]).await;
    erase(&alone[0]).await;
    assert_eq!(status(&alone[0]).await, 404);

    let mut books = Vec::new();
    for runs in [0, 100, 1000] {
        books.push(add_release(port, [runs, 0]).await.remove(0));
        joined_by_consolidation(port, json!({})).await;
    }
    for id in &books {
        assert_eq!(status(id).await, 200, "{id}");
    }
    erase(&books[1]).await;
    assert_eq!(status(&books[1]).await, 404);
    assert_eq!(status(&books[0]).await, 200);
    withdraw(&books[2]).await;
    for id in &books {
        assert_eq!(status(id).await, 404, "{id}");
    }
    let next = add_release(port, [0, 0]).await;
    assert_eq!(status(&books[0]).await, 404);
    assert_eq!(status(&next[0]).await, 200);

    live.stop().await;
}

#[tokio::test]
async fn a_report_sent_while_the_playbook_is_joined_is_not_lost() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let keep = add_release(port, [100, 0]).await;
    for i in 1..=10 {
        let dup = add_release(port, [0, 0]).await;
        let session = format!("s{i}");
        tokio::join!(
            joined_by_consolidation(port, json!({})),
            report(port, None, "default", &dup[0], "succeeded", Some(&session)),
        );
        let total = report(port, None, "default", &keep[0], "succeeded", Some(&session)).await;
        assert_eq!(total, (100 + i, 0));
    }
    live.stop().await;
}

#[tokio::test]
async fn core_mcp_list_playbooks_projects_active_records_and_filters_by_project() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    let applied = json_ok(
        port,
        None,
        "POST",
        "/v1/graphs/default/apply",
        Some(json!({
            "agent": "claude-code",
            "operations": [
                {
                    "op": "add_node",
                    "ref_id": "pb_a",
                    "type": "playbook",
                    "properties": {
                        "name": "Deploy Billing",
                        "intent": "Ship billing service safely",
                        "workspace": "billing",
                        "lifecycle": "active",
                        "success_count": 2,
                        "failure_count": 1
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s_a",
                    "type": "step",
                    "properties": { "title": "Deploy", "action": "deploy", "order": 1 }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_a", "to": "s_a" },
                {
                    "op": "add_node",
                    "ref_id": "pb_stale",
                    "type": "playbook",
                    "properties": {
                        "name": "Old Billing Flow",
                        "intent": "Outdated",
                        "workspace": "billing",
                        "lifecycle": "stale"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s_stale",
                    "type": "step",
                    "properties": { "title": "Old", "action": "old", "order": 1 }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_stale", "to": "s_stale" },
                {
                    "op": "add_node",
                    "ref_id": "pb_other",
                    "type": "playbook",
                    "properties": {
                        "name": "Deploy Orbit",
                        "intent": "Ship orbit",
                        "workspace": "orbit",
                        "lifecycle": "active"
                    }
                },
                {
                    "op": "add_node",
                    "ref_id": "s_other",
                    "type": "step",
                    "properties": { "title": "Ship", "action": "ship", "order": 1 }
                },
                { "op": "add_edge", "type": "starts_at", "from": "pb_other", "to": "s_other" }
            ]
        })),
    )
    .await;
    let pb_a_id = applied["results"]
        .as_array()
        .and_then(|arr| arr.iter().find(|r| r["ref_id"] == "pb_a"))
        .and_then(|r| r["id"].as_str())
        .unwrap_or_else(|| panic!("pb_a id: {applied}"))
        .to_owned();

    let call = |args: Value| async move {
        let res = req(
            port,
            None,
            "POST",
            "/mcp?tools=core",
            Some(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "list",
                    "arguments": args
                }
            })),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);
        let outer: Value =
            serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}: {}", res.body));
        let text = outer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("missing text: {outer}"));
        serde_json::from_str::<Value>(text).unwrap_or_else(|e| panic!("{e}: {text}"))
    };

    let filtered = call(json!({ "type": "playbook", "project": "billing" })).await;
    assert_eq!(
        filtered,
        json!({
            "playbooks": [{
                "id": pb_a_id,
                "name": "Deploy Billing",
                "project": "billing",
                "intent": "Ship billing service safely",
                "runs": 3
            }]
        })
    );

    let all_active = call(json!({ "type": "playbook", "limit": 1 })).await;
    assert_eq!(
        all_active["playbooks"].as_array().map(Vec::len),
        Some(1),
        "{all_active}"
    );
    assert_eq!(all_active["playbooks"][0]["id"], json!(pb_a_id));

    live.stop().await;
}
