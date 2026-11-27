#![recursion_limit = "256"]

use std::sync::Mutex;
use std::time::{Duration, Instant};

use bfm_core::access::{
    CatalogScope, CatalogScopes, Grants, Scope, Scopes, Token, User, UserKind, token_hash,
};
use bfm_core::compat::Env;
use bfm_server::boot::{BootOpts, Booted, boot};
use bfm_server::routes::ROUTES;
use bfm_service::config::parse_config;
use bfm_store::postgres::Accounts;
use bfm_tests::http_bridge::{Parsed, exchange, parse, wire};
use bfm_tests::{TempDir, temp_dir};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

const ADMIN: &str = "adm-4f1c9a7e2b6d4c0f8a3e5b7d9c1f2a4e6b8d0c2f";
const SERVICE: &str = "svc-7a3e5b9d1c2f4a6e8b0d2c4f6a8e0b2d4c6f8a0e";
const DOOMED: &str = "dmd-1b3d5f7a9c0e2a4c6e8b0d2f4a6c8e0b1d3f5a7c";
const EVE: &str = "eve-9c1e3a5c7e9b1d3f5a7c9e1b3d5f7a9c1e3a5c7e";
const REVOKED: &str = "rvk-2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2c4e6b8d0f";
const DISABLED: &str = "dsb-5a7c9e1b3d5f7a9c1e3a5c7e9b1d3f5a7c9e1b3d";
const UNKNOWN: &str = "unk-8e0b2d4f6a8c0e2b4d6f8a0c2e4b6d8f0a2c4e6b";
const SECRETS: [&str; 7] = [ADMIN, SERVICE, DOOMED, EVE, REVOKED, DISABLED, UNKNOWN];

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn collect(line: &str) {
    LINES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(line.to_owned());
}

fn logged() -> Vec<String> {
    LINES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn assert_nothing_secret_was_logged() {
    for line in logged() {
        for secret in SECRETS {
            assert!(!line.contains(secret), "a token was logged: {line}");
            assert!(
                !line.contains(&token_hash(secret)),
                "a token hash was logged: {line}"
            );
        }
    }
}

fn declared(revoked: &[&str], disabled: &[&str]) -> (Vec<User>, Vec<Token>) {
    let user = |id: &str, kind: UserKind, name: &str| User {
        id: id.to_owned(),
        kind,
        name: name.to_owned(),
        email: (kind == UserKind::User).then(|| format!("{id}@example.com")),
        disabled: disabled.contains(&id),
    };
    let token = |id: &str, user: &str, secret: &str, admin: bool| Token {
        id: id.to_owned(),
        user: user.to_owned(),
        hash: token_hash(secret),
        catalog: if admin {
            CatalogScopes::default().with(CatalogScope::Admin)
        } else {
            CatalogScopes::default()
        },
        grants: if admin {
            Grants::default()
        } else {
            Grants::new(
                Scopes::default().with(Scope::Read).with(Scope::Write),
                Vec::new(),
            )
        },
        revoked: revoked.contains(&id),
        delegate: false,
    };
    (
        vec![
            user("ada", UserKind::User, "Ada Lovelace"),
            user("ci", UserKind::Service, "CI runner"),
            user("eve", UserKind::User, "Eve"),
            user("old", UserKind::User, "Old"),
        ],
        vec![
            token("ada-admin", "ada", ADMIN, true),
            token("ci-main", "ci", SERVICE, false),
            token("ada-doomed", "ada", DOOMED, false),
            token("eve-main", "eve", EVE, false),
            token("ada-old", "ada", REVOKED, false),
            token("old-main", "old", DISABLED, false),
        ],
    )
}

fn auth_config() -> Value {
    let (users, tokens) = declared(&["ada-old"], &["old"]);
    let users: Vec<Value> = users
        .iter()
        .map(|u| json!({"id": u.id, "kind": u.kind.as_str(), "name": u.name, "disabled": u.disabled}))
        .collect();
    let tokens: Vec<Value> = tokens
        .iter()
        .map(|t| {
            let catalog: &[&str] = if t.catalog.has(CatalogScope::Admin) {
                &["admin"]
            } else {
                &[]
            };
            let grants: Value = if t.grants.all().is_empty() {
                json!({})
            } else {
                json!({"*": ["read", "write"]})
            };
            json!({"id": t.id, "user": t.user, "hash": t.hash, "catalog": catalog, "grants": grants, "revoked": t.revoked})
        })
        .collect();
    json!({"auth_mode": "tokens", "users": users, "tokens": tokens})
}

async fn start(extra: Value) -> (Booted, TempDir) {
    bfm_core::log::set_sink(Some(collect));
    let dir = temp_dir("token-auth-");
    let mut raw = json!({
        "data_dir": dir.path().to_string_lossy(),
        "storage_driver": "postgres",
        "database_url": dir.database_url(),
        "embedding_driver": "none",
        "listen_address": "127.0.0.1",
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        raw[k] = v.clone();
    }
    let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    (live, dir)
}

async fn redeclare(dir: &TempDir, revoked: &[&str], disabled: &[&str]) {
    let (users, tokens) = declared(revoked, disabled);
    Accounts::new(dir.store().clone())
        .load(&users, &tokens)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

struct Req {
    label: String,
    method: &'static str,
    target: String,
    kind: &'static str,
    body: String,
}

fn rpc(label: &str, method: &str, params: Value) -> Req {
    Req {
        label: format!("POST /mcp {label}"),
        method: "POST",
        target: "/mcp".to_owned(),
        kind: "application/json",
        body: json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string(),
    }
}

fn requests() -> Vec<Req> {
    let mut out = Vec::new();
    for route in ROUTES {
        let key = route.key;
        let (method, path) = key.split_once(' ').unwrap_or_else(|| panic!("{key}"));
        out.push(Req {
            label: key.to_owned(),
            method,
            target: path.replace("{graph}", "default").replace("{id}", "x"),
            kind: if path == "/v1/ingest/stream" {
                "application/x-ndjson"
            } else {
                "application/json"
            },
            body: if method == "GET" {
                String::new()
            } else {
                "{}".to_owned()
            },
        });
    }
    for (method, target) in [
        ("GET", "/v1/unknown"),
        ("POST", "/v1/unknown"),
        ("GET", "/mcp"),
    ] {
        out.push(Req {
            label: format!("{method} {target}"),
            method,
            target: target.to_owned(),
            kind: "application/json",
            body: String::new(),
        });
    }
    for method in ["initialize", "tools/list", "ping"] {
        out.push(rpc(method, method, json!({})));
    }
    let tools = bfm_server::mcp::tools();
    assert!(tools.len() >= 20, "only {} MCP tools", tools.len());
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_else(|| panic!("{tool}"));
        out.push(rpc(
            name,
            "tools/call",
            json!({"name": name, "arguments": {}}),
        ));
    }
    out
}

async fn send(port: u16, req: &Req, authorization: &[String]) -> Parsed {
    let host = format!("127.0.0.1:{port}");
    let mut headers = vec![json!(["Host", "{host}"])];
    for val in authorization {
        headers.push(json!(["Authorization", val]));
    }
    let mut spec = json!({"method": req.method, "target": req.target});
    if !req.body.is_empty() {
        headers.push(json!(["Content-Type", req.kind]));
        spec["body"] = Value::String(req.body.clone());
    }
    spec["headers"] = Value::Array(headers);
    parse(&exchange(port, wire(&spec, &host)).await, &host)
}

fn bearer(token: &str) -> Vec<String> {
    vec![format!("Bearer {token}")]
}

fn get(target: &str) -> Req {
    Req {
        label: format!("GET {target}"),
        method: "GET",
        target: target.to_owned(),
        kind: "application/json",
        body: String::new(),
    }
}

async fn me(port: u16, token: &str) -> (u16, Value) {
    let res = send(port, &get("/v1/me"), &bearer(token)).await;
    (
        res.status,
        serde_json::from_str(&res.body).unwrap_or(Value::Null),
    )
}

fn assert_refused(res: &Parsed, label: &str, case: &str) {
    assert_eq!(res.status, 401, "{label} with {case}: {}", res.body);
    let body: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
    assert_eq!(
        body["error"]["code"], "unauthenticated",
        "{label} with {case}: {}",
        res.body
    );
    assert_eq!(
        res.headers.get("www-authenticate").map(String::as_str),
        Some("Bearer"),
        "{label} with {case}"
    );
    for secret in SECRETS {
        assert!(
            !res.body.contains(secret),
            "{label} with {case} echoed a token: {}",
            res.body
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_and_mcp_call_needs_a_live_token() {
    let (live, _dir) = start(auth_config()).await;
    let port = live.port();
    assert!(live.aclp_addr.is_none(), "ACLP must stay off");
    let cases = [
        ("no token", Vec::new()),
        ("a malformed header", vec![format!("Basic {ADMIN}")]),
        ("an unknown token", bearer(UNKNOWN)),
        ("a revoked token", bearer(REVOKED)),
        ("a disabled user's token", bearer(DISABLED)),
    ];
    let reqs = requests();
    assert!(reqs.len() > ROUTES.len() + 20);
    for req in &reqs {
        for (case, authorization) in &cases {
            assert_refused(&send(port, req, authorization).await, &req.label, case);
        }
        let admitted = send(port, req, &bearer(ADMIN)).await;
        assert_ne!(admitted.status, 401, "{}: {}", req.label, admitted.body);
    }
    let refusals = logged()
        .iter()
        .filter(|l| l.contains("\"msg\":\"request\"") && l.contains("\"status\":401"))
        .count();
    assert!(refusals >= reqs.len() * cases.len(), "{refusals} logged");
    assert_nothing_secret_was_logged();
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_authorization_header_is_never_a_credential() {
    let (live, _dir) = start(auth_config()).await;
    let port = live.port();
    let malformed: [Vec<String>; 9] = [
        vec![String::new()],
        vec!["Bearer".to_owned()],
        vec![ADMIN.to_owned()],
        vec![format!("Bearer  {ADMIN}")],
        vec![format!("Bearer {ADMIN} {ADMIN}")],
        vec![format!("Bearer {ADMIN}, Bearer {ADMIN}")],
        vec![format!("Token {ADMIN}")],
        vec![format!("Basic {ADMIN}")],
        vec![format!("Bearer {ADMIN}"), format!("Bearer {ADMIN}")],
    ];
    for req in [get("/v1/me"), rpc("tools/list", "tools/list", json!({}))] {
        for authorization in &malformed {
            let case = format!("{} header(s)", authorization.len());
            assert_refused(&send(port, &req, authorization).await, &req.label, &case);
        }
        let lower = send(port, &req, &[format!("bearer {ADMIN}")]).await;
        assert_eq!(lower.status, 200, "{}: {}", req.label, lower.body);
        let query = get(&format!("/v1/me?access_token={ADMIN}"));
        assert_refused(
            &send(port, &query, &[]).await,
            &query.label,
            "a query token",
        );
    }
    assert_nothing_secret_was_logged();
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn me_names_the_account_and_only_the_admin_scope_opens_admin_routes() {
    let (live, _dir) = start(auth_config()).await;
    let port = live.port();
    assert_eq!(
        me(port, ADMIN).await,
        (
            200,
            json!({"id": "ada", "name": "Ada Lovelace", "kind": "user", "admin": true})
        )
    );
    assert_eq!(
        me(port, SERVICE).await,
        (
            200,
            json!({"id": "ci", "name": "CI runner", "kind": "service", "admin": false})
        )
    );
    assert_eq!(
        me(port, DOOMED).await.1,
        json!({"id": "ada", "name": "Ada Lovelace", "kind": "user", "admin": false})
    );

    let settings = send(port, &get("/v1/settings"), &bearer(SERVICE)).await;
    assert_eq!(settings.status, 403, "{}", settings.body);
    let settings = send(port, &get("/v1/settings"), &bearer(ADMIN)).await;
    assert_eq!(settings.status, 200, "{}", settings.body);
    let view: Value = serde_json::from_str(&settings.body).unwrap_or(Value::Null);
    assert_eq!(view["secrets"]["tokens"], "set", "{view}");
    assert_eq!(view["readOnly"]["auth_mode"], "tokens", "{view}");
    for secret in SECRETS {
        assert!(!settings.body.contains(&token_hash(secret)));
    }

    let diagnostics = send(port, &get("/v1/diagnostics"), &bearer(SERVICE)).await;
    assert_eq!(diagnostics.status, 403, "{}", diagnostics.body);
    let diagnostics = send(port, &get("/v1/diagnostics"), &bearer(ADMIN)).await;
    assert_eq!(diagnostics.status, 200, "{}", diagnostics.body);
    let call = rpc(
        "settings_get",
        "tools/call",
        json!({"name": "settings_get", "arguments": {}}),
    );
    let list = rpc("tools/list", "tools/list", json!({}));
    for (token, admin) in [(SERVICE, false), (ADMIN, true)] {
        let res = send(port, &call, &bearer(token)).await;
        let body: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
        assert_eq!(
            body["error"]["data"]["code"] == "forbidden",
            !admin,
            "{body}"
        );
        assert_eq!(body["result"].is_object(), admin, "{body}");
        let listed = send(port, &list, &bearer(token)).await.body;
        assert_eq!(listed.contains("\"settings_get\""), admin, "{listed}");
    }

    let named = get("/v1/memories?namespace=default");
    let refused = send(port, &named, &bearer(SERVICE)).await;
    assert_eq!(refused.status, 400, "{}", refused.body);
    assert_nothing_secret_was_logged();
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_token_and_a_disabled_user_are_refused_on_the_next_request() {
    let (live, dir) = start(auth_config()).await;
    let port = live.port();
    let list = rpc("tools/list", "tools/list", json!({}));
    for token in [DOOMED, EVE] {
        assert_eq!(me(port, token).await.0, 200);
        assert_eq!(send(port, &list, &bearer(token)).await.status, 200);
    }

    redeclare(&dir, &["ada-old", "ada-doomed"], &["old"]).await;
    for req in [get("/v1/me"), rpc("tools/list", "tools/list", json!({}))] {
        let res = send(port, &req, &bearer(DOOMED)).await;
        assert_refused(&res, &req.label, "a token revoked a moment ago");
    }
    assert_eq!(me(port, ADMIN).await.0, 200, "the user's other token");
    assert_eq!(me(port, EVE).await.0, 200);

    redeclare(&dir, &["ada-old", "ada-doomed"], &["old", "eve"]).await;
    for req in [get("/v1/me"), rpc("tools/list", "tools/list", json!({}))] {
        let res = send(port, &req, &bearer(EVE)).await;
        assert_refused(&res, &req.label, "a user disabled a moment ago");
    }

    redeclare(&dir, &["ada-old"], &["old"]).await;
    assert_eq!(me(port, DOOMED).await.0, 200);
    assert_eq!(me(port, EVE).await.0, 200);
    assert_nothing_secret_was_logged();
    live.stop().await;
}

fn chunk(text: &str) -> Vec<u8> {
    format!("{:x}\r\n{text}\r\n", text.len()).into_bytes()
}

async fn read_until(stream: &mut TcpStream, raw: &mut Vec<u8>, needle: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    while !String::from_utf8_lossy(raw).contains(needle) {
        assert!(
            Instant::now() < end,
            "never saw {needle} in {}",
            String::from_utf8_lossy(raw)
        );
        let mut buf = [0u8; 4096];
        if let Ok(Ok(n)) =
            tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf)).await
        {
            assert!(n > 0, "closed before {needle}");
            raw.extend_from_slice(&buf[..n]);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_stream_stops_writing_once_its_token_is_revoked() {
    let (live, dir) = start(auth_config()).await;
    let port = live.port();
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let head = format!(
        "POST /v1/ingest/stream HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {DOOMED}\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    let event = |n: usize| {
        json!({"source": "ci", "kind": "event", "externalId": format!("e-{n}"), "payload": {"text": format!("step {n}")}})
            .to_string()
            + "\n"
    };
    stream
        .write_all(head.as_bytes())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    stream
        .write_all(&chunk(&event(1)))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let mut raw = Vec::new();
    read_until(&mut stream, &mut raw, "\"credit\"").await;
    let seen = String::from_utf8_lossy(&raw).into_owned();
    assert!(seen.starts_with("HTTP/1.1 200"), "{seen}");
    assert!(
        seen.contains("\"line\":1,\"status\":\"accepted\""),
        "{seen}"
    );

    redeclare(&dir, &["ada-old", "ada-doomed"], &["old"]).await;
    stream
        .write_all(&chunk(&event(2)))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    stream
        .write_all(b"0\r\n\r\n")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    read_until(&mut stream, &mut raw, "\"done\"").await;
    let seen = String::from_utf8_lossy(&raw).into_owned();
    assert!(
        seen.contains("\"line\":2,\"status\":\"rejected\",\"reason\":\"unauthenticated\""),
        "{seen}"
    );
    assert!(seen.contains("\"accepted\":1"), "{seen}");
    assert!(!seen.contains(DOOMED), "{seen}");
    assert_nothing_secret_was_logged();
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_token_lookup_admits_no_one() {
    let (live, dir) = start(auth_config()).await;
    let port = live.port();
    assert_eq!(me(port, ADMIN).await.0, 200);
    bfm_store::testing::drop_schema(&bfm_store::testing::database_url(), dir.schema()).await;
    let res = send(port, &get("/v1/me"), &bearer(ADMIN)).await;
    assert_eq!(res.status, 503, "{}", res.body);
    let body: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
    assert_eq!(body["error"]["code"], "unavailable", "{}", res.body);
    assert!(!res.body.contains(ADMIN), "{}", res.body);
    assert_refused(
        &send(port, &get("/v1/me"), &[]).await,
        "GET /v1/me",
        "no token",
    );
    assert!(
        logged()
            .iter()
            .any(|l| l.contains("\"msg\":\"token lookup failed\"")),
        "the failure was not logged"
    );
    assert_nothing_secret_was_logged();
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_auth_the_caller_is_the_local_administrator() {
    let (live, _dir) = start(json!({})).await;
    let port = live.port();
    assert!(live.aclp_addr.is_some());
    let res = send(port, &get("/v1/me"), &[]).await;
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(
        serde_json::from_str::<Value>(&res.body).unwrap_or(Value::Null),
        json!({"id": "local", "name": "local", "kind": "user", "admin": true})
    );
    let ignored = send(port, &get("/v1/me"), &bearer(UNKNOWN)).await;
    assert_eq!(ignored.status, 200, "{}", ignored.body);
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_metrics_address_off_loopback_is_refused_without_auth() {
    let dir = temp_dir("token-auth-metrics-");
    let raw = json!({
        "data_dir": dir.path().to_string_lossy(),
        "storage_driver": "postgres",
        "database_url": dir.database_url(),
        "embedding_driver": "none",
        "listen_address": "127.0.0.1",
    });
    let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let err = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(bfm_core::compat::env_of([(
                "BFM_METRICS_LISTEN",
                "0.0.0.0:0",
            )])),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .err()
    .map(|e| e.0)
    .unwrap_or_else(|| panic!("an open metrics listener must be refused"));
    assert!(
        err.starts_with("BFM_METRICS_LISTEN 0.0.0.0:0 is not a loopback address"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_declared_accounts_replace_the_stored_ones_at_every_start() {
    let (live, dir) = start(auth_config()).await;
    assert_eq!(me(live.port(), SERVICE).await.0, 200);
    live.stop().await;

    let mut next = auth_config();
    let kept: Vec<Value> = next["tokens"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| t["id"] != "ci-main")
        .cloned()
        .collect();
    next["tokens"] = Value::Array(kept);
    next["data_dir"] = Value::String(dir.path().to_string_lossy().into_owned());
    next["storage_driver"] = json!("postgres");
    next["database_url"] = Value::String(dir.database_url());
    next["embedding_driver"] = json!("none");
    let cfg = parse_config(&next, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            env: Some(Env::new()),
            quiet: true,
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let res = send(live.port(), &get("/v1/me"), &bearer(SERVICE)).await;
    assert_refused(&res, "GET /v1/me", "a token removed from the config");
    assert_eq!(me(live.port(), ADMIN).await.0, 200);
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn per_graph_scopes_provenance_actor_and_audit_are_enforced_across_surfaces() {
    let other_secret = "oth-3a5c7e9b1d3f5a7c9e1b3d5f7a9c1e3a5c7e9b1d";
    let read_only_secret = "rdo-7e9b1d3f5a7c9e1b3d5f7a9c1e3a5c7e9b1d3f5a";
    let full_default_secret = "ful-1d3f5a7c9e1b3d5f7a9c1e3a5c7e9b1d3f5a7c9e";
    let cfg = json!({
        "auth_mode": "tokens",
        "users": [
            {"id": "ada", "kind": "user", "name": "Ada", "disabled": false},
            {"id": "bob", "kind": "user", "name": "Bob", "disabled": false},
        ],
        "tokens": [
            {
                "id": "ada-admin",
                "user": "ada",
                "hash": token_hash(ADMIN),
                "catalog": ["admin"],
                "revoked": false,
            },
            {
                "id": "bob-other-graph",
                "user": "bob",
                "hash": token_hash(other_secret),
                "catalog": [],
                "grants": {"alpha": ["read", "write", "lifecycle", "erase"]},
                "revoked": false,
            },
            {
                "id": "bob-read-default",
                "user": "bob",
                "hash": token_hash(read_only_secret),
                "catalog": [],
                "grants": {"default": ["read"]},
                "revoked": false,
            },
            {
                "id": "bob-full-default",
                "user": "bob",
                "hash": token_hash(full_default_secret),
                "catalog": [],
                "grants": {"default": ["read", "write", "lifecycle", "erase"]},
                "revoked": false,
            },
        ],
    });
    let (live, dir) = start(cfg).await;
    let port = live.port();

    // 1. Token for graph `alpha` gets 403 on `default` across HTTP routes and MCP tools.
    for req in [
        get("/v1/memories"),
        Req {
            label: "POST /v1/memories".to_owned(),
            method: "POST",
            target: "/v1/memories".to_owned(),
            kind: "application/json",
            body: json!({"content": "nope", "category": "fact"}).to_string(),
        },
        Req {
            label: "DELETE /v1/memories/{id}".to_owned(),
            method: "DELETE",
            target: "/v1/memories/mem-1".to_owned(),
            kind: "application/json",
            body: String::new(),
        },
        Req {
            label: "POST /v1/purges".to_owned(),
            method: "POST",
            target: "/v1/purges".to_owned(),
            kind: "application/json",
            body: json!({"apply": false}).to_string(),
        },
    ] {
        let res = send(port, &req, &bearer(other_secret)).await;
        assert_eq!(res.status, 403, "{}: {}", req.label, res.body);
    }
    let mcp_write = rpc(
        "memory_write",
        "tools/call",
        json!({"name": "memory_write", "arguments": {"content": "nope", "category": "fact"}}),
    );
    let mcp_res = send(port, &mcp_write, &bearer(other_secret)).await;
    let mcp_body: Value = serde_json::from_str(&mcp_res.body).unwrap_or(Value::Null);
    assert_eq!(mcp_body["error"]["data"]["code"], "forbidden", "{mcp_body}");

    // 2. Read-only token on `default` can read, gets 403 on write/lifecycle/erase/admin.
    assert_eq!(
        send(port, &get("/v1/memories"), &bearer(read_only_secret))
            .await
            .status,
        200
    );
    assert_eq!(
        send(port, &get("/v1/settings"), &bearer(read_only_secret))
            .await
            .status,
        403
    );
    assert_eq!(
        send(
            port,
            &Req {
                label: "POST /v1/memories".to_owned(),
                method: "POST",
                target: "/v1/memories".to_owned(),
                kind: "application/json",
                body: json!({"content": "nope", "category": "fact"}).to_string(),
            },
            &bearer(read_only_secret),
        )
        .await
        .status,
        403
    );

    // 3. Write with `bob-full-default`: provenance actor comes from token, not body.
    let write_res = send(
        port,
        &Req {
            label: "POST /v1/memories".to_owned(),
            method: "POST",
            target: "/v1/memories".to_owned(),
            kind: "application/json",
            body: json!({
                "content": "the quartz turbine runs at 900rpm",
                "category": "fact",
                "actor": {"principal": "spoofed", "token": "spoofed"},
            })
            .to_string(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(write_res.status, 200, "{}", write_res.body);
    let written: Value = serde_json::from_str(&write_res.body).unwrap_or(Value::Null);
    let id = written["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{written}"));
    let read_back = send(
        port,
        &Req {
            label: "GET /v1/memories/{id}".to_owned(),
            method: "GET",
            target: format!("/v1/memories/{id}"),
            kind: "application/json",
            body: String::new(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(read_back.status, 200, "{}", read_back.body);
    let got: Value = serde_json::from_str(&read_back.body).unwrap_or(Value::Null);
    assert_eq!(
        got["frontmatter"]["actor"]["principal"], "bob",
        "provenance actor principal must come from token, not body: {got}"
    );
    assert_eq!(
        got["frontmatter"]["actor"]["token"], "bob-full-default",
        "provenance actor token must come from token, not body: {got}"
    );

    // 4. Lifecycle (`forget`, `confirm`) and `purge` write audit entries with `actor` and `graph`.
    let forget_res = send(
        port,
        &Req {
            label: "DELETE /v1/memories/{id}".to_owned(),
            method: "DELETE",
            target: format!("/v1/memories/{id}"),
            kind: "application/json",
            body: String::new(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(forget_res.status, 200, "{}", forget_res.body);

    let confirm_res = send(
        port,
        &Req {
            label: "POST /v1/memories/confirm".to_owned(),
            method: "POST",
            target: "/v1/memories/confirm".to_owned(),
            kind: "application/json",
            body: json!({"ids": [id]}).to_string(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(confirm_res.status, 200, "{}", confirm_res.body);

    let purge_res = send(
        port,
        &Req {
            label: "POST /v1/purges".to_owned(),
            method: "POST",
            target: "/v1/purges".to_owned(),
            kind: "application/json",
            body: json!({"windowDays": 1, "apply": true, "expect": 0}).to_string(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(purge_res.status, 200, "{}", purge_res.body);

    let audit = bfm_service::audit::read_audit_tail(&dir.path().to_string_lossy(), 10)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let keys: Vec<&str> = audit.iter().filter_map(|e| e["key"].as_str()).collect();
    assert!(keys.contains(&"memory.forget"), "{audit:?}");
    assert!(keys.contains(&"memory.confirm"), "{audit:?}");
    assert!(keys.contains(&"memory.purge"), "{audit:?}");
    for entry in &audit {
        assert_eq!(entry["actor"]["principal"], "bob", "{entry}");
        assert_eq!(entry["actor"]["token"], "bob-full-default", "{entry}");
        assert_eq!(entry["graph"], "default", "{entry}");
    }

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_tools_list_filters_by_principal_graph_grants() {
    let secret = "mcp-scope-4f1c9a7e2b6d4c0f8a3e5b7d9c1f2a4e6b8d0c2f";
    let dir = temp_dir("bfm-mcp-tools-list-");
    let raw = json!({
        "data_dir": dir.path(),
        "storage_driver": "postgres",
        "database_url": dir.database_url(),
        "embedding_driver": "none",
        "listen_address": "127.0.0.1",
        "auth_mode": "tokens",
        "users": [
            {"id": "ada", "kind": "user", "name": "Ada"},
            {"id": "bob", "kind": "user", "name": "Bob"}
        ],
        "tokens": [
            {"id": "ada-adm", "user": "ada", "hash": token_hash(ADMIN), "catalog": ["admin"], "grants": {}},
            {
                "id": "bob-scoped",
                "user": "bob",
                "hash": token_hash(secret),
                "catalog": [],
                "grants": {
                    "default": ["read"],
                    "other": ["read", "write"]
                }
            }
        ]
    });
    let cfg = parse_config(&raw, &Env::new(), "/home/test").unwrap_or_else(|e| panic!("{e}"));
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
    let port = live.port();

    let res = send(
        port,
        &rpc("tools/list", "tools/list", json!({})),
        &bearer(secret),
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    let body: Value = serde_json::from_str(&res.body).unwrap_or_else(|e| panic!("{e}"));
    let tools = body["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools array missing: {body}"));
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"recall_run"), "{names:?}");
    assert!(
        !names.contains(&"memory_write"),
        "write tool from another graph leaked on default graph: {names:?}"
    );
    assert!(
        !names.contains(&"turn_observe"),
        "observe tool from another graph leaked on default graph: {names:?}"
    );
    assert!(
        !names.contains(&"memory_forget"),
        "lifecycle tool leaked on read-only default graph: {names:?}"
    );

    live.stop().await;
}
