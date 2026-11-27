#![recursion_limit = "256"]

use bfm_cli::commands::alias::run_alias;
use bfm_core::access::token_hash;
use bfm_core::compat::Env;
use bfm_core::correction::{CorrectionCandidate, pick_target};
use bfm_core::types::{MemoryFile, MemoryFrontmatter};
use bfm_server::boot::{BootOpts, Booted, boot};
use bfm_service::config::parse_config;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Map, Value, json};

async fn start(mut extra: Value) -> (Booted, TempDir) {
    let dir = temp_dir("worker-routes-");
    extra["data_dir"] = Value::String(dir.path().to_string_lossy().into_owned());
    extra["storage_driver"] = json!("postgres");
    extra["database_url"] = Value::String(dir.database_url());
    extra["embedding_driver"] = json!("none");
    extra["listen_address"] = json!("127.0.0.1");
    let cfg = parse_config(&extra, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

async fn req_with_headers(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&Value>,
    token: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> (u16, Value, Parsed) {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    if let Some(tok) = token {
        headers.push(json!(["Authorization", format!("Bearer {tok}")]));
    }
    for (k, v) in extra_headers {
        headers.push(json!([*k, *v]));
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

async fn req(
    port: u16,
    method: &str,
    target: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> (u16, Value) {
    let (status, val, _) = req_with_headers(port, method, target, body, token, &[]).await;
    (status, val)
}

fn candidate_to_memory(val: &Value) -> CorrectionCandidate {
    let fm_obj = val["frontmatter"]
        .as_object()
        .cloned()
        .unwrap_or_else(Map::new);
    CorrectionCandidate {
        file: MemoryFile {
            locator: val["locator"].as_str().unwrap_or_default().to_owned(),
            frontmatter: MemoryFrontmatter::from_entries(fm_obj),
            content: val["content"].as_str().unwrap_or_default().to_owned(),
        },
        score: val["score"].as_f64().unwrap_or(0.0),
    }
}

#[tokio::test]
async fn worker_routes_cover_aliases_source_turns_recurrence_provenance_and_snapshot() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (status, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "alpha_w", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(status, 201);

    // 1. Aliases log read & commit + `bfm alias` CLI over HTTP (including graph isolation).
    let (status, empty_aliases) = req(port, "GET", "/v1/graphs/alpha_w/aliases", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(empty_aliases["entries"], json!([]));

    let (status, committed) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/aliases",
        Some(&json!({
            "entries": [
                {
                    "from": "auth_svc",
                    "to": "service:auth",
                    "verdict": "same",
                    "reason": "batch b1; note merged"
                },
                {
                    "from": "auth_svc",
                    "to": "library:auth0",
                    "verdict": "same",
                    "at": "2026-06-01T00:00:00.000Z",
                    "reason": "batch b2; note refined"
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(status, 200, "{committed:?}");
    assert_eq!(committed["committed"], 2);

    let (status, bad_alias) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/aliases",
        Some(&json!({"entries": [{"from": "", "to": "x", "verdict": "same"}]})),
        None,
    )
    .await;
    assert_eq!(status, 400, "{bad_alias:?}");

    let (status, listed) = req(port, "GET", "/v1/graphs/alpha_w/aliases", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(listed["entries"].as_array().map(Vec::len), Some(2));
    let (status, def_listed) = req(port, "GET", "/v1/graphs/default/aliases", None, None).await;
    assert_eq!(status, 200);
    assert_eq!(def_listed["entries"], json!([]));

    let cli_cfg =
        parse_config(&json!({}), &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e}"));
    let url = format!("http://127.0.0.1:{port}");
    let cli_list = run_alias(
        &cli_cfg,
        &[
            "list".to_owned(),
            "--graph".to_owned(),
            "alpha_w".to_owned(),
            "--url".to_owned(),
            url.clone(),
        ],
    )
    .await;
    assert_eq!(cli_list.exit_code, 0, "{:?}", cli_list.err);
    assert!(
        cli_list.out[0].starts_with("auth_svc -> library:auth0\t"),
        "{:?}",
        cli_list.out
    );
    let cli_rm = run_alias(
        &cli_cfg,
        &[
            "remove".to_owned(),
            "auth_svc".to_owned(),
            "--graph".to_owned(),
            "alpha_w".to_owned(),
            "--url".to_owned(),
            url.clone(),
        ],
    )
    .await;
    assert_eq!(cli_rm.exit_code, 0, "{:?}", cli_rm.err);
    assert_eq!(
        cli_rm.out,
        ["removed auth_svc; restored auth_svc -> service:auth"]
    );

    // 2. Source-turn write, dedup, screening, and lookup.
    let (status, t1) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/source-turns",
        Some(&json!({
            "observation_id": "obs-1",
            "session_key": "sess-1",
            "role": "user",
            "text": "Database runs on PostgreSQL 16.",
            "at": "2026-06-02T00:00:00.000Z"
        })),
        None,
    )
    .await;
    assert_eq!(status, 200, "{t1:?}");
    assert_eq!(t1["stored"], true);
    assert_eq!(t1["duplicate"], false);
    assert_eq!(t1["filtered"], false);
    assert_eq!(t1["turn"]["id"], "turn-obs-1");

    let (status, t1_dup) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/source-turns",
        Some(&json!({
            "observation_id": "obs-1",
            "session_key": "sess-1",
            "role": "user",
            "text": "Database runs on PostgreSQL 16."
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(t1_dup["stored"], false);
    assert_eq!(t1_dup["duplicate"], true);
    assert_eq!(t1_dup["turn"]["id"], "turn-obs-1");

    let (status, t_secret) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/source-turns",
        Some(&json!({
            "id": "turn-secret",
            "session_key": "sess-1",
            "role": "user",
            "text": "use sk-proj-abcdefghijklmnopqrstuvwxyz123456"
        })),
        None,
    )
    .await;
    assert_eq!(status, 200, "{t_secret:?}");
    assert_eq!(t_secret["stored"], false);
    assert_eq!(t_secret["filtered"], true);
    assert_eq!(t_secret["turn"], Value::Null);

    let (status, fetched) = req(
        port,
        "GET",
        "/v1/graphs/alpha_w/source-turns/turn-obs-1",
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{fetched:?}");
    assert_eq!(fetched["sessionKey"], "sess-1");

    let (status, _) = req(
        port,
        "GET",
        "/v1/graphs/alpha_w/source-turns/turn-missing",
        None,
        None,
    )
    .await;
    assert_eq!(status, 404);

    let (status, batch_turns) = req(
        port,
        "GET",
        "/v1/graphs/alpha_w/source-turns?ids=turn-obs-1,turn-missing&session_key=sess-1",
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{batch_turns:?}");
    assert_eq!(batch_turns["turns"].as_array().map(Vec::len), Some(1));
    assert_eq!(batch_turns["missing"], json!(["turn-missing"]));

    // 3. Write memories + plain node, bump recurrence, provenance search, and snapshot.
    let (status, mutated) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/mutate",
        Some(&json!({
            "operations": [
                {
                    "op": "write",
                    "content": "Primary cache uses Redis cluster in production.",
                    "category": "fact",
                    "entity_ref": "auth_svc",
                    "session_key": "sess-1",
                    "sources": [{"id": "obs-1", "turnId": "turn-obs-1", "observedAt": "2026-06-02T00:00:00.000Z"}]
                },
                {
                    "op": "write",
                    "content": "Secondary cache uses Redis Sentinel in staging.",
                    "category": "fact",
                    "entity_ref": "redis_staging",
                    "session_key": "sess-2",
                    "sources": [{"id": "obs-2", "observedAt": "2026-06-02T00:00:00.000Z"}]
                },
                {
                    "op": "add_node",
                    "ref_id": "bare",
                    "type": "service",
                    "properties": {"name": "billing"}
                }
            ]
        })),
        None,
    )
    .await;
    assert_eq!(status, 200, "{mutated:?}");
    let m1_id = mutated["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("m1 id"))
        .to_owned();
    let m2_id = mutated["results"][1]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("m2 id"))
        .to_owned();
    let bare_id = mutated["results"][2]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("bare id"))
        .to_owned();

    let (status, bump1) = req(
        port,
        "POST",
        &format!("/v1/graphs/alpha_w/nodes/{m1_id}/recurrence"),
        Some(&json!({"at": "2026-06-03T00:00:00.000Z"})),
        None,
    )
    .await;
    assert_eq!(status, 200, "{bump1:?}");
    assert_eq!(bump1["id"], m1_id);
    assert_eq!(bump1["recurrence"]["count"], 1);
    assert_eq!(bump1["recurrence"]["firstSeen"], "2026-06-03T00:00:00.000Z");

    let (status, bump2) = req(
        port,
        "POST",
        &format!("/v1/graphs/alpha_w/nodes/{m1_id}/recurrence"),
        Some(&json!({"at": "2026-06-04T00:00:00.000Z"})),
        None,
    )
    .await;
    assert_eq!(status, 200, "{bump2:?}");
    assert_eq!(bump2["recurrence"]["count"], 2);
    assert_eq!(bump2["recurrence"]["lastSeen"], "2026-06-04T00:00:00.000Z");

    // Non-content node or missing/wrong-graph node returns 404.
    let (status, _) = req(
        port,
        "POST",
        &format!("/v1/graphs/alpha_w/nodes/{bare_id}/recurrence"),
        Some(&json!({})),
        None,
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = req(
        port,
        "POST",
        &format!("/v1/graphs/default/nodes/{m1_id}/recurrence"),
        Some(&json!({})),
        None,
    )
    .await;
    assert_eq!(status, 404);

    // 4. Scored provenance search filters strictly by sessionKey and works with pick_target.
    let (status, cand_res) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/corrections/candidates",
        Some(&json!({
            "query": "Redis cache",
            "sessions": ["sess-1"],
            "limit": 10
        })),
        None,
    )
    .await;
    assert_eq!(status, 200, "{cand_res:?}");
    let cands = cand_res["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("candidates array"));
    assert_eq!(cands.len(), 1, "{cand_res:?}");
    assert_eq!(cands[0]["id"], m1_id);
    assert!(cands[0]["score"].as_f64().unwrap_or(0.0) > 0.0);
    let parsed_cands: Vec<CorrectionCandidate> = cands.iter().map(candidate_to_memory).collect();
    assert_eq!(
        pick_target(&parsed_cands, None).and_then(|f| f.frontmatter.id()),
        Some(m1_id.as_str())
    );

    let (status, excluded_res) = req(
        port,
        "POST",
        "/v1/graphs/alpha_w/corrections/candidates",
        Some(&json!({
            "query": "Redis cache",
            "sessions": ["sess-1", "sess-2"],
            "exclude_ids": [m1_id]
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let excl_cands = excluded_res["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("cands"));
    assert_eq!(excl_cands.len(), 1);
    assert_eq!(excl_cands[0]["id"], m2_id);

    // 5. Extraction snapshot returns corpus, resolved canonical entities, and alias log.
    let (status, snap) = req(
        port,
        "GET",
        "/v1/graphs/alpha_w/extraction/snapshot",
        None,
        None,
    )
    .await;
    assert_eq!(status, 200, "{snap:?}");
    assert_eq!(snap["graph"], "alpha_w");
    assert_eq!(snap["corpus"].as_array().map(Vec::len), Some(2));
    assert_eq!(snap["aliases"].as_array().map(Vec::len), Some(4));
    let slugs: Vec<&str> = snap["entities"]
        .as_array()
        .unwrap_or_else(|| panic!("entities"))
        .iter()
        .filter_map(|e| e["slug"].as_str())
        .collect();
    // Remember CLI remove restored `auth_svc -> service:auth`, so canonical entity slug is `service:auth`!
    assert!(slugs.contains(&"service:auth"), "{slugs:?}");
    assert!(slugs.contains(&"redis_staging"), "{slugs:?}");

    live.stop().await;
}

#[tokio::test]
async fn scopes_and_on_behalf_of_attribution_enforce_doc_304_rules() {
    let worker_secret = "bfm-worker-secret-0123456789abcdef";
    let no_del_secret = "bfm-nodel-secret-0123456789abcdef0";
    let reader_secret = "bfm-reader-secret-0123456789abcdef";
    let writer_secret = "bfm-writer-secret-0123456789abcdef";
    let alice_secret = "bfm-alice-secret-0123456789abcdef0";
    let revoked_secret = "bfm-revok-secret-0123456789abcdef0";
    let disabled_secret = "bfm-disab-secret-0123456789abcdef0";
    let admin_secret = "bfm-admin-secret-0123456789abcdef0";

    let auth_cfg = json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "admin", "kind": "user", "name": "Admin"},
            {"id": "svc-worker", "kind": "service", "name": "First-Party Worker"},
            {"id": "alice", "kind": "user", "name": "Alice"},
            {"id": "disabled-u", "kind": "user", "name": "Disabled", "disabled": true}
        ],
        "tokens": [
            {
                "id": "tok-admin",
                "user": "admin",
                "hash": token_hash(admin_secret),
                "catalog": ["admin"],
                "grants": {"*": ["read", "write", "lifecycle", "erase"]}
            },
            {
                "id": "tok-worker",
                "user": "svc-worker",
                "hash": token_hash(worker_secret),
                "delegate": true,
                "grants": {"*": ["read", "write", "lifecycle"]}
            },
            {
                "id": "tok-nodel",
                "user": "svc-worker",
                "hash": token_hash(no_del_secret),
                "delegate": false,
                "grants": {"*": ["read", "write"]}
            },
            {
                "id": "tok-reader",
                "user": "alice",
                "hash": token_hash(reader_secret),
                "grants": {"alpha_s": ["read"]}
            },
            {
                "id": "tok-writer",
                "user": "alice",
                "hash": token_hash(writer_secret),
                "grants": {"alpha_s": ["write"]}
            },
            {
                "id": "tok-alice",
                "user": "alice",
                "hash": token_hash(alice_secret),
                "delegate": true,
                "grants": {"alpha_s": ["read", "write", "erase"]}
            },
            {
                "id": "tok-revoked",
                "user": "alice",
                "hash": token_hash(revoked_secret),
                "revoked": true,
                "grants": {"*": ["read", "write"]}
            },
            {
                "id": "tok-disabled",
                "user": "disabled-u",
                "hash": token_hash(disabled_secret),
                "grants": {"*": ["read", "write"]}
            }
        ]
    });

    let (live, _dir) = start(auth_cfg).await;
    let port = live.port();

    for g in ["alpha_s", "beta_s"] {
        let (st, body) = req(
            port,
            "POST",
            "/v1/graphs",
            Some(&json!({"name": g, "ontology": "none"})),
            Some(admin_secret),
        )
        .await;
        assert_eq!(st, 201, "{body:?}");
    }

    // Read-only vs write-only scope enforcement on the new routes.
    let (st, _) = req(
        port,
        "GET",
        "/v1/graphs/alpha_s/aliases",
        None,
        Some(reader_secret),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = req(
        port,
        "GET",
        "/v1/graphs/beta_s/aliases",
        None,
        Some(reader_secret),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha_s/aliases",
        Some(&json!({"entries": [{"from": "a", "to": "b", "verdict": "same"}]})),
        Some(reader_secret),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha_s/aliases",
        Some(&json!({"entries": [{"from": "a", "to": "b", "verdict": "same"}]})),
        Some(writer_secret),
    )
    .await;
    assert_eq!(st, 200);
    let (st, _) = req(
        port,
        "GET",
        "/v1/graphs/alpha_s/extraction/snapshot",
        None,
        Some(writer_secret),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs/alpha_s/corrections/candidates",
        Some(&json!({"query": "anything"})),
        Some(writer_secret),
    )
    .await;
    assert_eq!(st, 403);

    // Valid BFM-On-Behalf-Of stamps provenance.actor with worker + onBehalfOf origin.
    let (st, written, _) = req_with_headers(
        port,
        "POST",
        "/v1/graphs/alpha_s/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Alice stores notes in Obsidian.",
                "category": "fact"
            }]
        })),
        Some(worker_secret),
        &[("BFM-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 200, "{written:?}");
    let node_id = written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("node id"))
        .to_owned();
    let (st, node) = req(
        port,
        "GET",
        &format!("/v1/graphs/alpha_s/nodes/{node_id}"),
        None,
        Some(admin_secret),
    )
    .await;
    assert_eq!(st, 200, "{node:?}");
    assert_eq!(
        node["provenance"]["actor"],
        json!({
            "principal": "svc-worker",
            "token": "tok-worker",
            "onBehalfOf": {
                "principal": "alice",
                "token": "tok-alice"
            }
        })
    );

    // Origin lacks grant on `beta_s` -> 403 even though worker holds `*`.
    let (st, denied_graph, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/beta_s/aliases",
        None,
        Some(worker_secret),
        &[("BFM-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 403, "{denied_graph:?}");

    // Worker lacks `erase` even though `tok-alice` holds `erase` on `alpha_s` -> 403.
    let (st, denied_scope, _) = req_with_headers(
        port,
        "DELETE",
        &format!("/v1/graphs/alpha_s/nodes/{node_id}"),
        None,
        Some(worker_secret),
        &[("BFM-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 403, "{denied_scope:?}");

    // Worker token without `delegate: true` cannot act on behalf of anyone -> 403.
    let (st, denied_delegate, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/alpha_s/aliases",
        None,
        Some(no_del_secret),
        &[("BFM-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 403, "{denied_delegate:?}");

    // Revoked, disabled-user, or unknown origin token -> 403.
    for bad_origin in ["tok-revoked", "tok-disabled", "tok-nonexistent"] {
        let (st, body, _) = req_with_headers(
            port,
            "GET",
            "/v1/graphs/alpha_s/aliases",
            None,
            Some(worker_secret),
            &[("BFM-On-Behalf-Of", bad_origin)],
        )
        .await;
        assert_eq!(st, 403, "{bad_origin}: {body:?}");
        assert_eq!(body["error"]["code"], "forbidden");
    }

    // Empty or duplicated BFM-On-Behalf-Of header -> 400.
    let (st, _, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/alpha_s/aliases",
        None,
        Some(worker_secret),
        &[("BFM-On-Behalf-Of", "   ")],
    )
    .await;
    assert_eq!(st, 400);
    let (st, _, _) = req_with_headers(
        port,
        "GET",
        "/v1/graphs/alpha_s/aliases",
        None,
        Some(worker_secret),
        &[
            ("BFM-On-Behalf-Of", "tok-alice"),
            ("BFM-On-Behalf-Of", "tok-alice"),
        ],
    )
    .await;
    assert_eq!(st, 400);

    // Notice GET /v1/me shape remains untouched.
    let (st, me, _) = req_with_headers(
        port,
        "GET",
        "/v1/me",
        None,
        Some(worker_secret),
        &[("BFM-On-Behalf-Of", "tok-alice")],
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        me,
        json!({"id": "svc-worker", "name": "First-Party Worker", "kind": "service", "admin": false})
    );

    live.stop().await;
}

#[tokio::test]
async fn local_auth_mode_accepts_on_behalf_of_header() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();

    let (st, written, _) = req_with_headers(
        port,
        "POST",
        "/v1/graphs/default/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Local worker attributed write.",
                "category": "fact"
            }]
        })),
        None,
        &[("BFM-On-Behalf-Of", "queued-origin-tok")],
    )
    .await;
    assert_eq!(st, 200, "{written:?}");
    let node_id = written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("node id"))
        .to_owned();
    let (st, node) = req(
        port,
        "GET",
        &format!("/v1/graphs/default/nodes/{node_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(
        node["provenance"]["actor"],
        json!({
            "principal": "local",
            "token": "local",
            "onBehalfOf": {
                "principal": "local",
                "token": "queued-origin-tok"
            }
        })
    );

    live.stop().await;
}

#[tokio::test]
async fn worker_routes_screen_never_store_and_erase_cleans_source_turns_and_snapshot() {
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz123456";
    let (live, _dir) = start(json!({"never_store_patterns": ["top_secret_worker"]})).await;
    let port = live.port();

    let (st, _) = req(
        port,
        "POST",
        "/v1/graphs",
        Some(&json!({"name": "g_wrk_sec", "ontology": "none"})),
        None,
    )
    .await;
    assert_eq!(st, 201);

    // 1. Aliases reject never-store in from/to/reason without committing.
    for body in [
        json!({"entries": [{"from": secret, "to": "ent:a", "verdict": "same"}]}),
        json!({"entries": [{"from": "ent:a", "to": "top_secret_worker", "verdict": "same"}]}),
        json!({"entries": [{"from": "ent:a", "to": "ent:b", "verdict": "same", "reason": secret}]}),
    ] {
        let (st, resp) = req(
            port,
            "POST",
            "/v1/graphs/g_wrk_sec/aliases",
            Some(&body),
            None,
        )
        .await;
        assert_eq!(st, 400, "aliases must reject never-store: {resp}");
    }
    let (st, alias_list) = req(port, "GET", "/v1/graphs/g_wrk_sec/aliases", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(alias_list["entries"], json!([]));

    // 2. Source-turns reject never-store in id / session_key / role.
    for body in [
        json!({"id": "top_secret_worker", "session_key": "s1", "role": "user", "text": "ok"}),
        json!({"id": "turn-a", "session_key": secret, "role": "user", "text": "ok"}),
        json!({"id": "turn-b", "session_key": "s1", "role": "top_secret_worker", "text": "ok"}),
    ] {
        let (st, resp) = req(
            port,
            "POST",
            "/v1/graphs/g_wrk_sec/source-turns",
            Some(&body),
            None,
        )
        .await;
        assert_eq!(
            st, 400,
            "source-turns metadata must reject never-store: {resp}"
        );
    }

    // 3. Provenance search & recurrence reject never-store query / id.
    let (st, resp) = req(
        port,
        "POST",
        "/v1/graphs/g_wrk_sec/corrections/candidates",
        Some(&json!({"query": secret})),
        None,
    )
    .await;
    assert_eq!(st, 400, "provenance search must reject never-store: {resp}");
    let (st, resp) = req(
        port,
        "POST",
        "/v1/graphs/g_wrk_sec/nodes/top_secret_worker/recurrence",
        Some(&json!({})),
        None,
    )
    .await;
    assert_eq!(st, 400, "recurrence must reject never-store id: {resp}");

    // 4. Record turn -> write memory citing turn via sources[].turnId -> warm snapshot -> erase memory.
    let (st, turn_ok) = req(
        port,
        "POST",
        "/v1/graphs/g_wrk_sec/source-turns",
        Some(&json!({
            "observation_id": "obs-erase-1",
            "session_key": "sess-erase",
            "role": "user",
            "text": "ephemeral source turn text"
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{turn_ok}");
    assert_eq!(turn_ok["turn"]["id"], "turn-obs-erase-1");

    let (st, m_written) = req(
        port,
        "POST",
        "/v1/graphs/g_wrk_sec/mutate",
        Some(&json!({
            "operations": [{
                "op": "write",
                "content": "Memory linked to ephemeral turn",
                "category": "fact",
                "session_key": "sess-erase",
                "sources": [{"id": "obs-erase-1", "turnId": "turn-obs-erase-1", "observedAt": "2026-06-02T00:00:00.000Z"}]
            }]
        })),
        None,
    )
    .await;
    assert_eq!(st, 200, "{m_written}");
    let mem_id = m_written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing id: {m_written}"))
        .to_owned();

    // Warm extraction/snapshot before erase.
    let (st, snap_before) = req(
        port,
        "GET",
        "/v1/graphs/g_wrk_sec/extraction/snapshot",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        snap_before["corpus"]
            .as_array()
            .is_some_and(|a| a.iter().any(|m| m["id"] == mem_id)),
        "{snap_before}"
    );

    let (st, erased) = req(
        port,
        "DELETE",
        &format!("/v1/graphs/g_wrk_sec/nodes/{mem_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(st, 200, "{erased}");

    let (st, turn_after) = req(
        port,
        "GET",
        "/v1/graphs/g_wrk_sec/source-turns/turn-obs-erase-1",
        None,
        None,
    )
    .await;
    assert_eq!(
        st, 404,
        "erased node's orphaned turn must return 404: {turn_after}"
    );

    let (st, list_after) = req(port, "GET", "/v1/graphs/g_wrk_sec/source-turns", None, None).await;
    assert_eq!(st, 200);
    assert_eq!(list_after["turns"], json!([]), "{list_after}");

    let (st, snap_after) = req(
        port,
        "GET",
        "/v1/graphs/g_wrk_sec/extraction/snapshot",
        None,
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(
        snap_after["corpus"]
            .as_array()
            .is_some_and(|a| a.iter().all(|m| m["id"] != mem_id)),
        "erased node leaked in extraction snapshot: {snap_after}"
    );

    live.stop().await;
}
