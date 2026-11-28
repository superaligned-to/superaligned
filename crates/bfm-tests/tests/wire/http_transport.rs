use std::sync::Arc;

use bfm_tests::http_bridge::{Stub, boot, exchange, fixture, local_auth, parse, server_cfg, wire};

#[tokio::test]
async fn host_content_type_json_and_non_api_path_guards_are_preserved() {
    let doc = fixture();
    let live = boot(local_auth(), Arc::new(Stub), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let foreign_host = serde_json::json!({
        "method": "GET",
        "target": "/v1/health",
        "headers": [["Host", "evil.example"]]
    });
    let denied_host = parse(
        &exchange(live.port, wire(&foreign_host, &host)).await,
        &host,
    );
    assert_eq!(denied_host.status, 400);

    let text_mutation = serde_json::json!({
        "method": "POST",
        "target": "/v1/graphs/default/mutate",
        "headers": [
            ["Host", "{host}"],
            ["Content-Type", "text/plain"]
        ],
        "body": "content=x"
    });
    let denied_content_type = parse(
        &exchange(live.port, wire(&text_mutation, &host)).await,
        &host,
    );
    assert_eq!(denied_content_type.status, 400);

    let malformed_json = serde_json::json!({
        "method": "POST",
        "target": "/v1/graphs/default/mutate",
        "headers": [
            ["Host", "{host}"],
            ["Content-Type", "application/json"]
        ],
        "body": "{"
    });
    let denied_json = parse(
        &exchange(live.port, wire(&malformed_json, &host)).await,
        &host,
    );
    assert_eq!(denied_json.status, 400);

    let non_api_path = serde_json::json!({
        "method": "GET",
        "target": "/",
        "headers": [["Host", "{host}"]]
    });
    let not_exposed = parse(
        &exchange(live.port, wire(&non_api_path, &host)).await,
        &host,
    );
    assert_eq!(not_exposed.status, 404);
    assert_eq!(
        not_exposed
            .headers
            .get("content-security-policy")
            .map(String::as_str),
        Some("frame-ancestors 'none'")
    );
    assert_eq!(
        not_exposed
            .headers
            .get("x-frame-options")
            .map(String::as_str),
        Some("DENY")
    );
    assert_eq!(
        not_exposed
            .headers
            .get("x-content-type-options")
            .map(String::as_str),
        Some("nosniff")
    );
}

#[tokio::test]
async fn a_content_type_is_required_only_when_a_request_carries_a_body() {
    let doc = fixture();
    let live = boot(local_auth(), Arc::new(Stub), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let bodiless_delete = serde_json::json!({
        "method": "DELETE",
        "target": "/v1/graphs/default/nodes/mem-aaaaaaaaaaaaaaaaaaaaaaaa",
        "headers": [["Host", "{host}"]]
    });
    let deleted = parse(
        &exchange(live.port, wire(&bodiless_delete, &host)).await,
        &host,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body);

    let bodiless_post = serde_json::json!({
        "method": "POST",
        "target": "/v1/graphs/default/mutate",
        "headers": [["Host", "{host}"]]
    });
    let posted = parse(
        &exchange(live.port, wire(&bodiless_post, &host)).await,
        &host,
    );
    assert_eq!(posted.status, 200, "{}", posted.body);

    let untyped_body = serde_json::json!({
        "method": "POST",
        "target": "/v1/graphs/default/mutate",
        "headers": [["Host", "{host}"]],
        "body": "{\"content\":\"x\"}"
    });
    let refused = parse(
        &exchange(live.port, wire(&untyped_body, &host)).await,
        &host,
    );
    assert_eq!(refused.status, 400);
    assert!(refused.body.contains("invalid_request"), "{}", refused.body);
    assert!(
        refused.body.contains("Content-Type: application/json"),
        "{}",
        refused.body
    );
}

#[tokio::test]
async fn a_browser_origin_passes_only_when_it_is_the_server_itself() {
    let doc = fixture();
    let live = boot(local_auth(), Arc::new(Stub), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);
    let from = |origin: &str| {
        serde_json::json!({
            "method": "GET",
            "target": "/v1/health",
            "headers": [["Host", "{host}"], ["Origin", origin]]
        })
    };
    let own = parse(
        &exchange(live.port, wire(&from("http://{host}"), &host)).await,
        &host,
    );
    assert_eq!(own.status, 200, "{}", own.body);
    for origin in [
        "https://app.example",
        "http://localhost:3000",
        "http://127.0.0.1:1",
        "null",
    ] {
        let denied = parse(
            &exchange(live.port, wire(&from(origin), &host)).await,
            &host,
        );
        assert_eq!(denied.status, 403, "{origin}");
        assert!(
            denied.body.contains("is not this server's own origin"),
            "{}",
            denied.body
        );
        assert!(!denied.headers.contains_key("access-control-allow-origin"));
    }

    let preflight = serde_json::json!({
        "method": "OPTIONS",
        "target": "/v1/graphs/default/mutate",
        "headers": [
            ["Host", "{host}"],
            ["Origin", "https://app.example"],
            ["Access-Control-Request-Method", "POST"]
        ]
    });
    let refused = parse(&exchange(live.port, wire(&preflight, &host)).await, &host);
    assert_eq!(refused.status, 403);
    assert!(!refused.headers.contains_key("access-control-allow-origin"));
}

#[tokio::test]
async fn a_panic_in_a_handler_answers_the_same_500_shape() {
    use bfm_engine::server::{Backend, Call, Fail, Fut, McpCall, Out};
    use serde_json::Value;

    struct Panics(Stub);
    impl Backend for Panics {
        fn routes(&self) -> &[bfm_engine::server::routes::Route] {
            self.0.routes()
        }
        fn call<'a>(&'a self, _call: &'a Call<'a>) -> Fut<'a, Result<Out, Fail>> {
            Box::pin(async { panic!("handler exploded") })
        }
        fn mcp<'a>(&'a self, call: &'a McpCall<'a>) -> Fut<'a, Result<Value, Fail>> {
            self.0.mcp(call)
        }
    }

    static LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    fn sink(line: &str) {
        if let Ok(mut g) = LINES.lock() {
            g.push(line.to_owned());
        }
    }
    bfm_engine::core::log::set_sink(Some(sink));

    let doc = fixture();
    let backend = Arc::new(Panics(Stub));
    let live = boot(local_auth(), backend, server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);
    let spec = serde_json::json!({
        "method": "GET", "target": "/v1/health", "headers": [["Host", "{host}"]]
    });
    let got = parse(&exchange(live.port, wire(&spec, &host)).await, &host);
    assert_eq!(got.status, 500);
    let id = got.headers.get("x-request-id").cloned().unwrap_or_default();
    assert_eq!(id.len(), 32);
    assert_eq!(
        got.body,
        format!(r#"{{"error":{{"code":"internal","message":"internal error; request id {id}"}}}}"#)
    );
    assert_eq!(
        got.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );

    let next = serde_json::json!({
        "method": "GET", "target": "/healthz", "headers": [["Host", "{host}"]]
    });
    assert_eq!(
        parse(&exchange(live.port, wire(&next, &host)).await, &host).status,
        200
    );

    let lines = LINES.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        lines
            .iter()
            .any(|l| l.contains(r#""msg":"request panicked""#)
                && l.contains("handler exploded")
                && l.contains(r#""route":"GET /v1/health""#))
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains(r#""msg":"request failed""#))
    );
    bfm_engine::core::log::set_sink(None);
}
