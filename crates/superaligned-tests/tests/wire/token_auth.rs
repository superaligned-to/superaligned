#![recursion_limit = "256"]

use std::sync::Mutex;

use serde_json::{Value, json};
use superaligned_engine::core::access::{
    CatalogScope, CatalogScopes, Grants, Scope, Scopes, Token, User, UserKind, token_hash,
};
use superaligned_engine::core::compat::Env;
use superaligned_engine::server::boot::{BootOpts, Booted, boot};
use superaligned_engine::server::routes::ROUTES;
use superaligned_engine::service::config::parse_config;
use superaligned_engine::store::postgres::Accounts;
use superaligned_tests::http_bridge::{Parsed, exchange, parse, wire};
use superaligned_tests::{TempDir, temp_dir};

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
    superaligned_engine::core::log::set_sink(Some(collect));
    let dir = temp_dir("token-auth-");
    let mut raw = json!({
        "database_url": dir.database_url(),
        "listen_address": "127.0.0.1",
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        raw[k] = v.clone();
    }
    let cfg = parse_config(&raw, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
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
            kind: "application/json",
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
    let tools = superaligned_engine::server::mcp::tools();
    assert!(tools.len() >= 15, "only {} MCP tools", tools.len());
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

async fn admitted(port: u16, token: &str) -> u16 {
    send(
        port,
        &rpc("tools/list", "tools/list", json!({})),
        &bearer(token),
    )
    .await
    .status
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
    for req in [
        get("/v1/graphs"),
        rpc("tools/list", "tools/list", json!({})),
    ] {
        for authorization in &malformed {
            let case = format!("{} header(s)", authorization.len());
            assert_refused(&send(port, &req, authorization).await, &req.label, &case);
        }
        let lower = send(port, &req, &[format!("bearer {ADMIN}")]).await;
        assert_eq!(lower.status, 200, "{}: {}", req.label, lower.body);
        let query = get(&format!("/v1/graphs?access_token={ADMIN}"));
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
async fn only_the_admin_scope_opens_admin_routes() {
    let (live, _dir) = start(auth_config()).await;
    let port = live.port();
    let graphs = send(port, &get("/v1/graphs"), &bearer(SERVICE)).await;
    assert_eq!(graphs.status, 403, "{}", graphs.body);
    let graphs = send(port, &get("/v1/graphs"), &bearer(ADMIN)).await;
    assert_eq!(graphs.status, 200, "{}", graphs.body);
    let call = rpc(
        "graph_list",
        "tools/call",
        json!({"name": "graph_list", "arguments": {}}),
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
        assert_eq!(listed.contains("\"graph_list\""), admin, "{listed}");
    }

    let named = get("/v1/graphs/default/nodes?namespace=default");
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
        assert_eq!(admitted(port, token).await, 200);
        assert_eq!(send(port, &list, &bearer(token)).await.status, 200);
    }

    redeclare(&dir, &["ada-old", "ada-doomed"], &["old"]).await;
    for req in [
        get("/v1/graphs"),
        rpc("tools/list", "tools/list", json!({})),
    ] {
        let res = send(port, &req, &bearer(DOOMED)).await;
        assert_refused(&res, &req.label, "a token revoked a moment ago");
    }
    assert_eq!(admitted(port, ADMIN).await, 200, "the user's other token");
    assert_eq!(admitted(port, EVE).await, 200);

    redeclare(&dir, &["ada-old", "ada-doomed"], &["old", "eve"]).await;
    for req in [
        get("/v1/graphs"),
        rpc("tools/list", "tools/list", json!({})),
    ] {
        let res = send(port, &req, &bearer(EVE)).await;
        assert_refused(&res, &req.label, "a user disabled a moment ago");
    }

    redeclare(&dir, &["ada-old"], &["old"]).await;
    assert_eq!(admitted(port, DOOMED).await, 200);
    assert_eq!(admitted(port, EVE).await, 200);
    assert_nothing_secret_was_logged();
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_token_lookup_admits_no_one() {
    let (live, dir) = start(auth_config()).await;
    let port = live.port();
    assert_eq!(admitted(port, ADMIN).await, 200);
    superaligned_engine::store::testing::drop_schema(
        &superaligned_engine::store::testing::database_url(),
        dir.schema(),
    )
    .await;
    let res = send(port, &get("/v1/graphs"), &bearer(ADMIN)).await;
    assert_eq!(res.status, 503, "{}", res.body);
    let body: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
    assert_eq!(body["error"]["code"], "unavailable", "{}", res.body);
    assert!(!res.body.contains(ADMIN), "{}", res.body);
    assert_refused(
        &send(port, &get("/v1/graphs"), &[]).await,
        "GET /v1/graphs",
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
    let res = send(port, &get("/v1/graphs"), &[]).await;
    assert_eq!(res.status, 200, "{}", res.body);
    let ignored = send(port, &get("/v1/graphs"), &bearer(UNKNOWN)).await;
    assert_eq!(ignored.status, 200, "{}", ignored.body);
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_declared_accounts_replace_the_stored_ones_at_every_start() {
    let (live, dir) = start(auth_config()).await;
    assert_eq!(admitted(live.port(), SERVICE).await, 200);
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
    next["database_url"] = Value::String(dir.database_url());
    let cfg = parse_config(&next, &Env::new()).unwrap_or_else(|e| panic!("{e:?}"));
    let live = boot(
        cfg,
        BootOpts {
            port: Some(0),
            ..BootOpts::default()
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let res = send(live.port(), &get("/v1/graphs"), &bearer(SERVICE)).await;
    assert_refused(&res, "GET /v1/graphs", "a token removed from the config");
    assert_eq!(admitted(live.port(), ADMIN).await, 200);
    live.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn per_graph_scopes_and_provenance_actor_are_enforced_across_surfaces() {
    let other_secret = "oth-3a5c7e9b1d3f5a7c9e1b3d5f7a9c1e3a5c7e9b1d";
    let read_only_secret = "rdo-7e9b1d3f5a7c9e1b3d5f7a9c1e3a5c7e9b1d3f5a";
    let full_default_secret = "full-1d3f5a7c9e1b3d5f7a9c1e3a5c7e9b1d3f5a7c9e";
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
    let (live, _dir) = start(cfg).await;
    let port = live.port();

    for req in [
        get("/v1/graphs/default/nodes"),
        Req {
            label: "POST /v1/graphs/default/apply".to_owned(),
            method: "POST",
            target: "/v1/graphs/default/apply".to_owned(),
            kind: "application/json",
            body: json!({"operations": [{"op": "write", "content": "nope", "category": "fact"}]})
                .to_string(),
        },
        Req {
            label: "DELETE /v1/graphs/default/nodes/{id}".to_owned(),
            method: "DELETE",
            target: "/v1/graphs/default/nodes/mem-1".to_owned(),
            kind: "application/json",
            body: String::new(),
        },
    ] {
        let res = send(port, &req, &bearer(other_secret)).await;
        assert_eq!(res.status, 403, "{}: {}", req.label, res.body);
    }
    let mcp_write = rpc(
        "batch",
        "tools/call",
        json!({"name": "batch", "arguments": {"graph": "default", "operations": [{"op": "write", "content": "nope", "category": "fact"}]}}),
    );
    let mcp_res = send(port, &mcp_write, &bearer(other_secret)).await;
    let mcp_body: Value = serde_json::from_str(&mcp_res.body).unwrap_or(Value::Null);
    assert_eq!(mcp_body["error"]["data"]["code"], "forbidden", "{mcp_body}");

    assert_eq!(
        send(
            port,
            &get("/v1/graphs/default/nodes"),
            &bearer(read_only_secret)
        )
        .await
        .status,
        200
    );
    assert_eq!(
        send(port, &get("/v1/graphs"), &bearer(read_only_secret))
            .await
            .status,
        403
    );
    assert_eq!(
        send(
            port,
            &Req {
                label: "POST /v1/graphs/default/apply".to_owned(),
                method: "POST",
                target: "/v1/graphs/default/apply".to_owned(),
                kind: "application/json",
                body:
                    json!({"operations": [{"op": "write", "content": "nope", "category": "fact"}]})
                        .to_string(),
            },
            &bearer(read_only_secret),
        )
        .await
        .status,
        403
    );

    let write_res = send(
        port,
        &Req {
            label: "POST /v1/graphs/default/apply".to_owned(),
            method: "POST",
            target: "/v1/graphs/default/apply".to_owned(),
            kind: "application/json",
            body: json!({
                "operations": [{
                    "op": "write",
                    "content": "the quartz turbine runs at 900rpm",
                    "category": "fact",
                }]
            })
            .to_string(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(write_res.status, 200, "{}", write_res.body);
    let written: Value = serde_json::from_str(&write_res.body).unwrap_or(Value::Null);
    let id = written["results"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{written}"));
    let mcp_get = rpc(
        "get",
        "tools/call",
        json!({"name": "get", "arguments": {"graph": "default", "id": id}}),
    );
    let read_back = send(port, &mcp_get, &bearer(full_default_secret)).await;
    assert_eq!(read_back.status, 200, "{}", read_back.body);
    let rpc_body: Value = serde_json::from_str(&read_back.body).unwrap_or(Value::Null);
    let got: Value = serde_json::from_str(
        rpc_body["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default(),
    )
    .unwrap_or(Value::Null);
    assert_eq!(
        got["provenance"]["actor"]["principal"], "bob",
        "provenance actor principal must come from token, not body: {got}"
    );
    assert_eq!(
        got["provenance"]["actor"]["token"], "bob-full-default",
        "provenance actor token must come from token, not body: {got}"
    );

    let erase_res = send(
        port,
        &Req {
            label: "DELETE /v1/graphs/default/nodes/{id}".to_owned(),
            method: "DELETE",
            target: format!("/v1/graphs/default/nodes/{id}"),
            kind: "application/json",
            body: json!({"reason": "audit check"}).to_string(),
        },
        &bearer(full_default_secret),
    )
    .await;
    assert_eq!(erase_res.status, 200, "{}", erase_res.body);

    live.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn work_stats_are_listed_only_to_the_person_they_belong_to() {
    let (live, _dir) = start(auth_config()).await;
    let port = live.port();
    let target = "/v1/graphs/default/events";
    let people = [(EVE, "eve-session"), (SERVICE, "ci-session")];
    for (token, session) in people {
        for kind in ["session.usage", "deploy.done"] {
            let req = Req {
                method: "POST",
                body: json!({"kind": kind, "sessionKey": session, "payload": {"edits": 3}})
                    .to_string(),
                ..get(target)
            };
            let res = send(port, &req, &bearer(token)).await;
            assert_eq!(res.status, 200, "{}", res.body);
        }
    }
    for (token, own) in people {
        let res = send(port, &get(target), &bearer(token)).await;
        assert_eq!(res.status, 200, "{}", res.body);
        let page: Value = serde_json::from_str(&res.body).unwrap_or(Value::Null);
        let sessions = |kind: &str| -> Vec<&str> {
            page["events"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|ev| ev["kind"] == kind)
                .filter_map(|ev| ev["sessionKey"].as_str())
                .collect()
        };
        assert_eq!(sessions("session.usage"), [own]);
        assert_eq!(sessions("deploy.done"), ["eve-session", "ci-session"]);
    }
    live.stop().await;
}
