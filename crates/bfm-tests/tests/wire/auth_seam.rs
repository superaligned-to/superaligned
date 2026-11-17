use std::sync::Arc;

use bfm_core::access::Capabilities;
use bfm_server::reply::err_reply;
use bfm_server::transport::ParsedUrl;
use bfm_server::{
    AccessRequest, Admitted, Auth, Backend, Call, Fail, Fut, Grant, Head, McpCall, Out, Reply,
};
use bfm_tests::http_bridge::{boot, exchange, fixture, parse, server_cfg, wire};
use serde_json::Value;

const EXTRA_ROUTES: [&str; 3] = ["GET /v1/health", "GET /v1/whoami", "POST /v1/whoami"];

struct BearerAuth;

impl Auth for BearerAuth {
    type Principal = String;

    fn claims(&self, _method: &str, pathname: &str) -> bool {
        pathname.starts_with("/auth/")
    }

    fn exempt<'a>(&'a self, head: &'a Head, _body: &'a [u8]) -> Fut<'a, Option<Reply>> {
        Box::pin(async move {
            (head.target == "/auth/status").then(|| {
                Reply::json(
                    200,
                    &Value::Object(
                        vec![("mode".to_owned(), Value::String("test".to_owned()))]
                            .into_iter()
                            .collect(),
                    ),
                )
            })
        })
    }

    fn authenticate<'a>(
        &'a self,
        head: &'a Head,
        _url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<String>, Reply>> {
        Box::pin(async move {
            match head
                .header("authorization")
                .and_then(|v| v.strip_prefix("Bearer "))
            {
                Some(name) => Ok(Admitted {
                    principal: name.to_owned(),
                    bearer: true,
                }),
                None => Err(err_reply(401, "sign in first")),
            }
        })
    }

    fn access<'a>(
        &'a self,
        principal: &'a String,
        _req: &'a AccessRequest<'a>,
    ) -> Fut<'a, Result<Grant, Fail>> {
        Box::pin(async move {
            if principal == "denied" {
                return Err(Fail::new(403, "namespace is not yours"));
            }
            Ok(Grant {
                token_id: format!("tok-{principal}"),
                read_namespaces: vec!["team".to_owned()],
                write_namespace: "team".to_owned(),
                capabilities: Capabilities::default(),
                agent: None,
            })
        })
    }

    fn internal(&self, token_id: &str) -> Grant {
        Grant {
            token_id: token_id.to_owned(),
            read_namespaces: vec!["team".to_owned()],
            write_namespace: "team".to_owned(),
            capabilities: Capabilities { admin: true },
            agent: None,
        }
    }

    fn aclp_authorization(&self) -> Option<String> {
        None
    }

    fn cors_allow_headers(&self) -> &'static str {
        "authorization, content-type"
    }
}

struct WhoAmI;

impl Backend<String> for WhoAmI {
    fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
        Box::pin(async { Ok(()) })
    }

    fn routes(&self) -> &[&str] {
        &EXTRA_ROUTES
    }

    fn call<'a>(&'a self, call: &'a Call<'a, String>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async move {
            Ok(Out::Json(Value::Object(
                vec![
                    (
                        "principal".to_owned(),
                        Value::String(call.principal.clone()),
                    ),
                    (
                        "token".to_owned(),
                        Value::String(call.access.token_id.to_owned()),
                    ),
                ]
                .into_iter()
                .collect(),
            )))
        })
    }

    fn mcp<'a>(&'a self, call: &'a McpCall<'a, String>) -> Fut<'a, Result<Value, Fail>> {
        Box::pin(async move { Ok(Value::String(call.principal.clone())) })
    }
}

struct Cold;

impl Backend<String> for Cold {
    fn ready(&self) -> Fut<'_, Vec<&'static str>> {
        Box::pin(async { vec!["database_unreachable", "embeddings_warming"] })
    }

    fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
        Box::pin(async { Ok(()) })
    }

    fn routes(&self) -> &[&str] {
        &EXTRA_ROUTES
    }

    fn call<'a>(&'a self, _call: &'a Call<'a, String>) -> Fut<'a, Result<Out, Fail>> {
        Box::pin(async { Err(Fail::new(500, "unused")) })
    }

    fn mcp<'a>(&'a self, _call: &'a McpCall<'a, String>) -> Fut<'a, Result<Value, Fail>> {
        Box::pin(async { Err(Fail::new(500, "unused")) })
    }
}

async fn request(port: u16, host: &str, spec: serde_json::Value) -> bfm_tests::http_bridge::Parsed {
    parse(&exchange(port, wire(&spec, host)).await, host)
}

#[tokio::test]
async fn auth_serves_its_claimed_paths_before_authentication() {
    let doc = fixture();
    let live = boot(BearerAuth, Arc::new(WhoAmI), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let status = request(
        live.port,
        &host,
        serde_json::json!({"method": "GET", "target": "/auth/status", "headers": [["Host", "{host}"]]}),
    )
    .await;
    assert_eq!(status.status, 200);
    assert!(status.body.contains("\"mode\":\"test\""), "{}", status.body);

    let unknown = request(
        live.port,
        &host,
        serde_json::json!({"method": "GET", "target": "/auth/other", "headers": [["Host", "{host}"]]}),
    )
    .await;
    assert_eq!(unknown.status, 404);
}

#[tokio::test]
async fn auth_refuses_unauthenticated_and_denied_callers() {
    let doc = fixture();
    let live = boot(BearerAuth, Arc::new(WhoAmI), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let anonymous = request(
        live.port,
        &host,
        serde_json::json!({"method": "GET", "target": "/v1/health", "headers": [["Host", "{host}"]]}),
    )
    .await;
    assert_eq!(anonymous.status, 401);
    assert!(
        anonymous.body.contains("sign in first"),
        "{}",
        anonymous.body
    );

    let denied = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "GET", "target": "/v1/health",
            "headers": [["Host", "{host}"], ["Authorization", "Bearer denied"]]
        }),
    )
    .await;
    assert_eq!(denied.status, 403);
    assert!(
        denied.body.contains("namespace is not yours"),
        "{}",
        denied.body
    );

    let denied_rpc = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "POST", "target": "/mcp",
            "headers": [["Host", "{host}"], ["Authorization", "Bearer denied"], ["Content-Type", "application/json"]],
            "body": "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/list\"}"
        }),
    )
    .await;
    assert_eq!(denied_rpc.status, 200);
    assert!(denied_rpc.body.contains("\"error\""), "{}", denied_rpc.body);
    assert!(denied_rpc.body.contains("\"id\":7"), "{}", denied_rpc.body);
}

#[tokio::test]
async fn a_backend_serves_its_own_routes_with_the_admitted_principal() {
    let doc = fixture();
    let live = boot(BearerAuth, Arc::new(WhoAmI), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let whoami = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "GET", "target": "/v1/whoami",
            "headers": [["Host", "{host}"], ["Authorization", "Bearer ada"]]
        }),
    )
    .await;
    assert_eq!(whoami.status, 200);
    assert!(
        whoami.body.contains("\"principal\":\"ada\""),
        "{}",
        whoami.body
    );
    assert!(
        whoami.body.contains("\"token\":\"tok-ada\""),
        "{}",
        whoami.body
    );

    let bearer_text_post = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "POST", "target": "/v1/whoami",
            "headers": [["Host", "{host}"], ["Authorization", "Bearer ada"], ["Content-Type", "text/plain"]]
        }),
    )
    .await;
    assert_eq!(bearer_text_post.status, 200, "{}", bearer_text_post.body);

    let unregistered = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "GET", "target": "/v1/write",
            "headers": [["Host", "{host}"], ["Authorization", "Bearer ada"]]
        }),
    )
    .await;
    assert_eq!(unregistered.status, 404);
    assert!(
        unregistered.body.contains("\"code\":\"not_found\""),
        "{}",
        unregistered.body
    );

    let former_ee_route = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "DELETE", "target": "/v1/credentials/tok-1",
            "headers": [["Host", "{host}"], ["Authorization", "Bearer ada"]]
        }),
    )
    .await;
    assert_eq!(former_ee_route.status, 404);
    assert!(
        former_ee_route.body.contains("\"code\":\"not_found\""),
        "{}",
        former_ee_route.body
    );
}

#[tokio::test]
async fn allowed_origins_receive_the_auth_cors_headers() {
    let doc = fixture();
    let origin = doc["uiOrigins"][0]
        .as_str()
        .unwrap_or_else(|| panic!("fixture lists a UI origin"))
        .to_owned();
    let live = boot(BearerAuth, Arc::new(WhoAmI), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let preflight = request(
        live.port,
        &host,
        serde_json::json!({
            "method": "OPTIONS", "target": "/v1/whoami",
            "headers": [["Host", "{host}"], ["Origin", origin]]
        }),
    )
    .await;
    assert_eq!(preflight.status, 204);
    assert_eq!(
        preflight
            .headers
            .get("access-control-allow-headers")
            .map(String::as_str),
        Some("authorization, content-type")
    );
}

#[tokio::test]
async fn readyz_answers_without_a_credential_and_healthz_ignores_it() {
    let doc = fixture();
    let cold = boot(BearerAuth, Arc::new(Cold), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", cold.port);
    let get = |t: &'static str| serde_json::json!({"method": "GET", "target": t, "headers": [["Host", "{host}"]]});

    let res = request(cold.port, &host, get("/readyz")).await;
    assert_eq!(res.status, 503);
    assert_eq!(res.body, r#"{"ok":false}"#);
    let health = request(cold.port, &host, get("/healthz")).await;
    assert_eq!(health.status, 200);

    let warm = boot(BearerAuth, Arc::new(WhoAmI), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", warm.port);
    let res = request(warm.port, &host, get("/readyz")).await;
    assert_eq!(res.status, 200);
    assert_eq!(res.body, r#"{"ok":true}"#);
}
