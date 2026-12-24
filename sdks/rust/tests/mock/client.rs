use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use superaligned::{Client, ErrorKind, TokenFuture, TokenSource};

use crate::support::{Mock, Reply, client};

fn ok() -> Reply {
    Reply::json(200, &json!({"ok": true}))
}

#[tokio::test]
async fn health_decodes_the_answer() {
    let mock = Mock::start(vec![Reply::json(200, &json!({"ok": true}))]).await;
    let health = client(&mock).health().await.unwrap();
    assert!(health.ok);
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

#[derive(Default)]
struct Rotating {
    ended: bool,
    asked: Mutex<Vec<Option<String>>>,
}

impl TokenSource for Rotating {
    fn token<'a>(&'a self, rejected: Option<&'a str>) -> TokenFuture<'a> {
        Box::pin(async move {
            if self.ended {
                return Err("the session ended".to_owned());
            }
            let mut asked = self.asked.lock().map_err(|e| e.to_string())?;
            asked.push(rejected.map(str::to_owned));
            Ok(Some(rejected.map_or("tok-old", |_| "tok-new").to_owned()))
        })
    }
}

#[tokio::test]
async fn a_token_source_is_asked_on_every_call_and_once_more_after_a_401() {
    let refused = || Reply::error(401, "unauthenticated", "no");
    let mock = Mock::start(vec![ok(), refused(), ok(), refused(), refused()]).await;
    let source = Arc::new(Rotating::default());
    let c = Client::builder(&mock.url)
        .token_source(Arc::<Rotating>::clone(&source))
        .build()
        .unwrap();
    c.health().await.unwrap();
    c.with_graph("work").health().await.unwrap();
    let err = c.health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unauthenticated);

    let rejected = Some("tok-old".to_owned());
    assert_eq!(
        *source.asked.lock().unwrap(),
        [None, None, rejected.clone(), None, rejected]
    );
    let seen = mock.seen();
    let sent: Vec<_> = seen.iter().map(|r| r.header("authorization")).collect();
    let (old, new) = (Some("Bearer tok-old"), Some("Bearer tok-new"));
    assert_eq!(sent, [old, old, new, old, new]);
}

#[tokio::test]
async fn a_token_source_failure_stops_the_call_and_says_why() {
    let mock = Mock::start(vec![ok()]).await;
    let c = Client::builder(&mock.url)
        .token_source(Arc::new(Rotating {
            ended: true,
            ..Rotating::default()
        }))
        .build()
        .unwrap();
    let err = c.health().await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unauthenticated);
    assert!(!err.request_sent());
    assert!(err.to_string().contains("the session ended"));
    assert!(mock.seen().is_empty());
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

    base.health().await.unwrap();
    delegated.without_on_behalf_of().health().await.unwrap();

    let seen = mock.seen();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0].header("superaligned-on-behalf-of"), None);
    assert_eq!(
        seen[1].header("superaligned-on-behalf-of"),
        Some("tok-alice")
    );
    assert_eq!(seen[2].header("superaligned-on-behalf-of"), None);
    assert_eq!(seen[3].header("superaligned-on-behalf-of"), None);

    let builder_set = Client::builder(&mock.url)
        .on_behalf_of("tok-bob")
        .build()
        .unwrap();
    builder_set.health().await.unwrap();
    assert_eq!(
        mock.seen()[4].header("superaligned-on-behalf-of"),
        Some("tok-bob")
    );

    assert_eq!(
        base.with_on_behalf_of("has space").unwrap_err().kind(),
        ErrorKind::Config
    );
}

#[tokio::test]
async fn a_base_url_path_prefix_is_kept() {
    let mock = Mock::start(vec![ok()]).await;
    let c = Client::builder(format!("{}/superaligned/", mock.url))
        .build()
        .unwrap();
    c.health().await.unwrap();
    assert_eq!(mock.only().path, "/superaligned/v1/health");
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
