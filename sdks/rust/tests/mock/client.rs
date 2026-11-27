use std::time::Duration;

use bfm::{Client, ErrorKind};
use serde_json::json;

use crate::support::{Mock, Reply, client};

fn ok() -> Reply {
    Reply::json(200, &json!({"ok": true}))
}

#[tokio::test]
async fn health_decodes_the_answer() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"ok": true, "alerts": {"problems": [{"at": "2026-11-12T10:00:00.000Z", "level": "warn", "message": "slow"}], "providers": {"llm": {"provider": "openai"}}}}),
    )])
    .await;
    let health = client(&mock).health().await.unwrap();
    assert!(health.ok);
    let alerts = health.alerts.unwrap();
    assert_eq!(alerts.problems[0].level, "warn");
    assert!(alerts.providers.contains_key("llm"));
    let seen = mock.only();
    assert_eq!(seen.method, "GET");
    assert_eq!(seen.path, "/v1/health");
    assert_eq!(seen.query, "");
}

#[tokio::test]
async fn no_authorization_header_is_sent_without_a_token() {
    let mock = Mock::start(vec![ok()]).await;
    client(&mock).health().await.unwrap();
    assert!(mock.only().header("authorization").is_none());
}

#[tokio::test]
async fn the_token_is_sent_as_a_bearer_and_never_printed() {
    let mock = Mock::start(vec![ok()]).await;
    let c = Client::builder(&mock.url)
        .bearer("tok-secret-123")
        .build()
        .unwrap();
    c.health().await.unwrap();
    assert_eq!(
        mock.only().header("authorization"),
        Some("Bearer tok-secret-123")
    );
    assert!(!format!("{c:?}").contains("tok-secret-123"));
    assert!(
        !format!(
            "{:?}",
            Client::builder("http://x.test").bearer("tok-secret-123")
        )
        .contains("tok-secret-123")
    );
}

#[tokio::test]
async fn the_builder_refuses_bad_settings_before_sending() {
    for (builder, why) in [
        (Client::builder("not a url"), "not a url"),
        (Client::builder("ftp://host"), "scheme"),
        (Client::builder("http://user:pw@host"), "credentials"),
        (Client::builder("http://host").bearer(""), "empty token"),
        (
            Client::builder("http://host").on_behalf_of(""),
            "empty on_behalf_of",
        ),
        (
            Client::builder("http://host").on_behalf_of("bad token"),
            "whitespace in on_behalf_of",
        ),
        (
            Client::builder("http://host").timeout(Duration::ZERO),
            "zero timeout",
        ),
    ] {
        let err = builder.build().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Config, "{why}");
        assert!(!err.request_sent(), "{why}");
        assert!(!err.to_string().contains("pw"), "{why}");
    }
}

#[tokio::test]
async fn on_behalf_of_header_is_sent_only_when_configured() {
    let mock = Mock::start(vec![ok(), ok(), ok(), ok()]).await;
    let base = Client::builder(&mock.url)
        .bearer("tok-worker")
        .build()
        .unwrap();
    base.health().await.unwrap();

    let delegated = base.with_on_behalf_of("tok-alice").unwrap();
    delegated.health().await.unwrap();

    // Base client remains untouched and without_on_behalf_of clears the header.
    base.health().await.unwrap();
    delegated.without_on_behalf_of().health().await.unwrap();

    let seen = mock.seen();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].header("bfm-on-behalf-of"), None);
    assert_eq!(seen[1].header("bfm-on-behalf-of"), Some("tok-alice"));
    assert_eq!(seen[2].header("bfm-on-behalf-of"), None);
    assert_eq!(seen[3].header("bfm-on-behalf-of"), None);

    let builder_set = Client::builder(&mock.url)
        .on_behalf_of("tok-bob")
        .build()
        .unwrap();
    builder_set.health().await.unwrap();
    assert_eq!(mock.seen()[4].header("bfm-on-behalf-of"), Some("tok-bob"));

    assert_eq!(
        base.with_on_behalf_of("has space").unwrap_err().kind(),
        ErrorKind::Config
    );
}

#[tokio::test]
async fn a_base_url_path_prefix_is_kept() {
    let mock = Mock::start(vec![ok()]).await;
    let c = Client::builder(format!("{}/bfm/", mock.url))
        .build()
        .unwrap();
    c.health().await.unwrap();
    assert_eq!(mock.only().path, "/bfm/v1/health");
}

#[tokio::test]
async fn a_status_without_an_envelope_maps_by_status() {
    let mock = Mock::start(vec![Reply::raw(502, "<html>bad gateway</html>")]).await;
    let err = client(&mock).health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Internal);
    assert_eq!(err.status(), Some(502));
    assert!(err.request_sent());
}

#[tokio::test]
async fn a_rate_limit_carries_the_wait() {
    let mock = Mock::start(vec![
        Reply::error(429, "rate_limited", "slow down").header("retry-after", "30"),
    ])
    .await;
    let err = client(&mock).health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::RateLimited);
    assert_eq!(err.retry_after(), Some(Duration::from_secs(30)));
}

#[tokio::test]
async fn the_server_message_stays_out_of_display_and_debug() {
    let mock = Mock::start(vec![Reply::error(
        400,
        "invalid_request",
        "prompt was: my-private-prompt",
    )])
    .await;
    let err = client(&mock).health().await.unwrap_err();
    assert_eq!(err.message(), Some("prompt was: my-private-prompt"));
    assert!(!err.to_string().contains("my-private-prompt"));
    assert!(!format!("{err:?}").contains("my-private-prompt"));
}

#[tokio::test]
async fn a_response_of_the_wrong_shape_is_a_decode_error() {
    let mock = Mock::start(vec![Reply::json(200, &json!({"ok": "secret-value"}))]).await;
    let err = client(&mock).health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Decode);
    assert!(!err.to_string().contains("secret-value"));
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let mock = Mock::start(vec![
        Reply::raw(302, "").header("location", "http://127.0.0.1:1/elsewhere"),
    ])
    .await;
    let err = client(&mock).health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Transport);
    assert_eq!(err.status(), Some(302));
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn a_refused_connection_says_nothing_was_sent_and_hides_the_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let c = Client::builder(format!("http://{addr}")).build().unwrap();
    let err = c.health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Transport);
    assert!(!err.request_sent());
    let mut text = err.to_string();
    let mut source = std::error::Error::source(&err);
    while let Some(s) = source {
        text.push_str(&s.to_string());
        source = s.source();
    }
    assert!(!text.contains(&addr.port().to_string()), "{text}");
}

#[tokio::test]
async fn a_slow_server_times_out() {
    let mock = Mock::start(vec![ok().delayed(Duration::from_millis(1500))]).await;
    let c = client(&mock).with_timeout(Duration::from_millis(100));
    let err = c.health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Timeout);
    assert!(err.request_sent());
}

#[tokio::test]
async fn dropping_the_future_cancels_the_request() {
    let mock = Mock::start(vec![ok().delayed(Duration::from_secs(30))]).await;
    let c = client(&mock);
    let cut = tokio::time::timeout(Duration::from_millis(150), c.health()).await;
    assert!(cut.is_err());
    assert!(mock.handler_was_dropped().await);
}

fn assert_send<T: Send>(_: &T) {}

#[tokio::test]
async fn the_client_and_its_futures_are_send() {
    fn check<T: Send + Sync + Clone + 'static>() {}
    check::<Client>();
    let mock = Mock::start(vec![ok()]).await;
    let c = client(&mock);
    let fut = c.health();
    assert_send(&fut);
    fut.await.unwrap();
}
