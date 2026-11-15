use std::sync::Arc;

use bfm_tests::http_bridge::{Stub, boot, exchange, fixture, local_gate, parse, server_cfg, wire};

#[tokio::test]
async fn host_content_type_json_and_non_api_path_guards_are_preserved() {
    let doc = fixture();
    let live = boot(local_gate(), Arc::new(Stub), server_cfg(&doc)).await;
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
        "target": "/v1/memories",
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
        "target": "/v1/memories",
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
    let live = boot(local_gate(), Arc::new(Stub), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);

    let bodiless_delete = serde_json::json!({
        "method": "DELETE",
        "target": "/v1/memories/mem-aaaaaaaaaaaaaaaaaaaaaaaa",
        "headers": [["Host", "{host}"]]
    });
    let deleted = parse(
        &exchange(live.port, wire(&bodiless_delete, &host)).await,
        &host,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body);

    let bodiless_post = serde_json::json!({
        "method": "POST",
        "target": "/v1/memories",
        "headers": [["Host", "{host}"]]
    });
    let posted = parse(
        &exchange(live.port, wire(&bodiless_post, &host)).await,
        &host,
    );
    assert_eq!(posted.status, 200, "{}", posted.body);

    let untyped_body = serde_json::json!({
        "method": "POST",
        "target": "/v1/memories",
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
async fn cors_allows_only_content_type_and_rejects_foreign_origins() {
    let doc = fixture();
    let live = boot(local_gate(), Arc::new(Stub), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);
    let preflight = serde_json::json!({
        "method": "OPTIONS",
        "target": "/v1/memories",
        "headers": [
            ["Host", "{host}"],
            ["Origin", "https://app.example"],
            ["Access-Control-Request-Method", "POST"],
            ["Access-Control-Request-Headers", "content-type"]
        ]
    });
    let allowed = parse(&exchange(live.port, wire(&preflight, &host)).await, &host);
    assert_eq!(allowed.status, 204);
    assert_eq!(
        allowed
            .headers
            .get("access-control-allow-headers")
            .map(String::as_str),
        Some("content-type")
    );
    assert_eq!(
        allowed
            .headers
            .get("access-control-allow-origin")
            .map(String::as_str),
        Some("https://app.example")
    );

    let foreign = serde_json::json!({
        "method": "GET",
        "target": "/v1/health",
        "headers": [
            ["Host", "{host}"],
            ["Origin", "https://evil.example"]
        ]
    });
    let denied = parse(&exchange(live.port, wire(&foreign, &host)).await, &host);
    assert_eq!(denied.status, 403);
    assert!(!denied.headers.contains_key("access-control-allow-origin"));
}

#[tokio::test]
async fn a_panic_in_a_handler_answers_the_same_500_shape() {
    use bfm_core::js_json::JsonValue;
    use bfm_server::{Backend, Call, Fail, Fut, McpCall, Out};

    struct Panics(Stub);
    impl Backend for Panics {
        fn refresh(&self) -> Fut<'_, Result<(), Fail>> {
            self.0.refresh()
        }
        fn routes(&self) -> &[&str] {
            self.0.routes()
        }
        fn call<'a>(&'a self, _call: &'a Call<'a>) -> Fut<'a, Result<Out, Fail>> {
            Box::pin(async { panic!("handler exploded") })
        }
        fn mcp<'a>(&'a self, call: &'a McpCall<'a>) -> Fut<'a, Result<JsonValue, Fail>> {
            self.0.mcp(call)
        }
    }

    static LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    fn sink(line: &str) {
        if let Ok(mut g) = LINES.lock() {
            g.push(line.to_owned());
        }
    }
    bfm_core::log::set_sink(Some(sink));

    let doc = fixture();
    let backend = Arc::new(Panics(Stub));
    let live = boot(local_gate(), backend, server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);
    let spec = serde_json::json!({
        "method": "GET", "target": "/v1/health", "headers": [["Host", "{host}"]]
    });
    let got = parse(&exchange(live.port, wire(&spec, &host)).await, &host);
    assert_eq!(got.status, 500);
    assert_eq!(
        got.body,
        r#"{"error":{"code":"internal","message":"handler exploded"}}"#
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
    bfm_core::log::set_sink(None);
}

#[tokio::test]
async fn the_stale_ok_header_marks_the_hit_under_the_bfm_name_only() {
    let doc = fixture();
    let live = boot(local_gate(), Arc::new(Stub), server_cfg(&doc)).await;
    let host = format!("127.0.0.1:{}", live.port);
    let name = "x-bfm-stale-ok";
    let target = format!("/v1/graph?asOf={name}");
    let req = serde_json::json!({
        "method": "GET",
        "target": target,
        "headers": [["Host", &host], [name, "30"]]
    });
    let first = parse(&exchange(live.port, wire(&req, &host)).await, &host);
    assert_eq!(first.status, 200, "{}", first.body);
    assert!(!first.headers.contains_key("x-bfm-cache"));
    let hit = parse(&exchange(live.port, wire(&req, &host)).await, &host);
    assert_eq!(hit.status, 200);
    assert!(hit.headers.contains_key("x-bfm-cache"));
    assert!(!hit.headers.contains_key("x-memory-cache"));
}

async fn get_ui(
    live: &bfm_tests::http_bridge::Live,
    method: &str,
    target: &str,
) -> bfm_tests::http_bridge::Parsed {
    let host = format!("127.0.0.1:{}", live.port);
    let spec = serde_json::json!({
        "method": method,
        "target": target,
        "headers": [["Host", "{host}"]]
    });
    parse(&exchange(live.port, wire(&spec, &host)).await, &host)
}

fn header<'a>(res: &'a bfm_tests::http_bridge::Parsed, name: &str) -> Option<&'a str> {
    res.headers.get(name).map(String::as_str)
}

fn assert_hardened(res: &bfm_tests::http_bridge::Parsed) {
    assert_eq!(
        header(res, "content-security-policy"),
        Some("frame-ancestors 'none'")
    );
    assert_eq!(header(res, "x-frame-options"), Some("DENY"));
    assert_eq!(header(res, "x-content-type-options"), Some("nosniff"));
}

#[tokio::test]
async fn a_ui_dir_serves_the_built_ui_with_cache_rules_and_spa_fallback() {
    let root = std::env::temp_dir().join(format!("bfm-ui-wire-{}", std::process::id()));
    let ui = root.join("ui");
    std::fs::create_dir_all(ui.join("assets")).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(ui.join("index.html"), "<html>app</html>").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(ui.join("assets/app-abc123.js"), "let a=1;").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(ui.join("favicon.svg"), "<svg/>").unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(root.join("secret.txt"), "TOPSECRET").unwrap_or_else(|e| panic!("{e}"));

    let doc = fixture();
    let mut cfg = server_cfg(&doc);
    cfg.ui_dir = Some(ui.clone());
    let live = boot(local_gate(), Arc::new(Stub), cfg).await;

    let index = get_ui(&live, "GET", "/").await;
    assert_eq!(index.status, 200);
    assert_eq!(index.body, "<html>app</html>");
    assert_eq!(
        header(&index, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(header(&index, "cache-control"), Some("no-cache"));
    assert_hardened(&index);

    let js = get_ui(&live, "GET", "/assets/app-abc123.js").await;
    assert_eq!(js.status, 200);
    assert_eq!(
        header(&js, "content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        header(&js, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    let icon = get_ui(&live, "GET", "/favicon.svg").await;
    assert_eq!(icon.status, 200);
    assert_eq!(header(&icon, "cache-control"), Some("no-cache"));

    for path in ["/memories/m_1", "/settings"] {
        let res = get_ui(&live, "GET", path).await;
        assert_eq!(res.status, 200, "{path}");
        assert_eq!(res.body, "<html>app</html>", "{path}");
        assert_eq!(header(&res, "cache-control"), Some("no-cache"), "{path}");
    }
    let missing = get_ui(&live, "GET", "/assets/missing.js").await;
    assert_eq!(missing.status, 404);
    assert_hardened(&missing);

    let head = get_ui(&live, "HEAD", "/").await;
    assert_eq!(head.status, 200);
    assert_eq!(
        header(&head, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert!(head.body.is_empty());

    for path in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/assets/%2e%2e/%2e%2e/secret.txt",
        "/..%2fsecret.txt",
        "/..%5csecret.txt",
        "/.hidden",
        "/assets/.%2e/secret.txt",
    ] {
        let res = get_ui(&live, "GET", path).await;
        assert!(!res.body.contains("TOPSECRET"), "{path}");
    }

    for path in ["/healthz", "/readyz"] {
        let res = get_ui(&live, "GET", path).await;
        assert_eq!(
            header(&res, "content-type"),
            Some("application/json"),
            "{path}"
        );
    }
    assert_eq!(get_ui(&live, "GET", "/metrics").await.status, 404);
    assert_hardened(&get_ui(&live, "GET", "/metrics").await);
    let api = get_ui(&live, "GET", "/v1/nope").await;
    assert_eq!(api.status, 404);
    assert!(api.body.contains("no such route"));
    assert!(header(&api, "content-security-policy").is_none());

    let host = format!("127.0.0.1:{}", live.port);
    let rpc = serde_json::json!({
        "method": "POST",
        "target": "/mcp",
        "headers": [["Host", "{host}"], ["Content-Type", "application/json"]],
        "body": "{}"
    });
    let rpc = parse(&exchange(live.port, wire(&rpc, &host)).await, &host);
    assert_eq!(rpc.status, 400);
    assert!(rpc.body.contains("jsonrpc"));

    let _ = std::fs::remove_dir_all(&root);
}
