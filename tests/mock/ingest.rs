use bfm::{ErrorKind, Item, ItemStatus, Kind};
use serde_json::json;
use std::time::Duration;

use crate::support::{Mock, Reply, client};

fn fact(id: &str) -> Item {
    Item::new(
        "billing",
        Kind::Fact,
        json!({"content": "Exports run nightly.", "category": "fact"}),
    )
    .external_id(id)
}

#[tokio::test]
async fn one_item_is_posted_as_the_item_itself() {
    let mock = Mock::start(vec![Reply::json(
        202,
        &json!({"results": [{"index": 0, "status": "accepted", "id": 41}], "accepted": 1, "duplicate": 0, "rejected": 0, "depth": 1, "credit": 499}),
    )])
    .await;
    let res = client(&mock)
        .ingest()
        .send(&fact("inv-1").at("2026-11-12T02:00:00.000Z").actor("cron"))
        .await
        .unwrap();
    assert_eq!(res.accepted, 1);
    assert_eq!(res.results[0].status, ItemStatus::Accepted);
    assert_eq!(res.results[0].id, Some(41));
    assert_eq!(res.credit, 499);
    let seen = mock.only();
    assert_eq!(seen.path, "/v1/ingest");
    assert_eq!(
        seen.json(),
        json!({"source": "billing", "kind": "fact", "externalId": "inv-1", "at": "2026-11-12T02:00:00.000Z", "actor": "cron", "payload": {"content": "Exports run nightly.", "category": "fact"}})
    );
}

#[tokio::test]
async fn a_batch_is_posted_under_items() {
    let mock = Mock::start(vec![Reply::json(
        202,
        &json!({"results": [{"index": 0, "status": "accepted", "id": 1}, {"index": 1, "status": "duplicate", "id": 1}], "accepted": 1, "duplicate": 1, "rejected": 0, "depth": 1, "credit": 9}),
    )])
    .await;
    let items = [fact("a"), fact("a")];
    let res = client(&mock).ingest().send_batch(&items).await.unwrap();
    assert_eq!(res.duplicate, 1);
    assert_eq!(res.results[1].status, ItemStatus::Duplicate);
    let body = mock.only().json();
    assert_eq!(body["items"].as_array().map(Vec::len), Some(2));
    assert!(body.get("source").is_none());
}

#[tokio::test]
async fn a_partial_rejection_comes_back_as_a_result() {
    let mock = Mock::start(vec![Reply::json(
        207,
        &json!({"results": [{"index": 0, "status": "accepted", "id": 5}, {"index": 1, "status": "rejected", "reason": "kind_invalid"}], "accepted": 1, "duplicate": 0, "rejected": 1, "depth": 1, "credit": 9}),
    )])
    .await;
    let res = client(&mock)
        .ingest()
        .send_batch(&[fact("a"), fact("b")])
        .await
        .unwrap();
    assert_eq!(res.rejected, 1);
    assert_eq!(res.results[1].status, ItemStatus::Rejected);
    assert_eq!(res.results[1].reason.as_deref(), Some("kind_invalid"));
}

#[tokio::test]
async fn a_full_rejection_comes_back_as_a_result() {
    let mock = Mock::start(vec![Reply::json(
        422,
        &json!({"results": [{"index": 0, "status": "rejected", "reason": "session_required"}], "accepted": 0, "duplicate": 0, "rejected": 1, "depth": 0, "credit": 10}),
    )])
    .await;
    let res = client(&mock)
        .ingest()
        .send(&Item::new(
            "bot",
            Kind::Turn,
            json!({"role": "user", "content": "hi"}),
        ))
        .await
        .unwrap();
    assert_eq!(res.accepted, 0);
    assert_eq!(res.results[0].reason.as_deref(), Some("session_required"));
}

#[tokio::test]
async fn an_unknown_status_does_not_break_decoding() {
    let mock = Mock::start(vec![Reply::json(
        202,
        &json!({"results": [{"index": 0, "status": "parked"}], "accepted": 0, "duplicate": 0, "rejected": 0, "depth": 0, "credit": 1}),
    )])
    .await;
    let res = client(&mock).ingest().send(&fact("a")).await.unwrap();
    assert_eq!(res.results[0].status, ItemStatus::Unknown);
}

#[tokio::test]
async fn a_full_queue_is_rate_limited_with_the_wait() {
    let mock = Mock::start(vec![
        Reply::error(429, "rate_limited", "queue full").header("retry-after", "30"),
    ])
    .await;
    let err = client(&mock).ingest().send(&fact("a")).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::RateLimited);
    assert_eq!(err.retry_after(), Some(Duration::from_secs(30)));
}

#[tokio::test]
async fn an_empty_batch_is_refused_before_sending() {
    let mock = Mock::start(vec![]).await;
    let err = client(&mock).ingest().send_batch(&[]).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidRequest);
    assert!(!err.request_sent());
    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn an_unparseable_body_is_invalid_request() {
    let mock = Mock::start(vec![Reply::error(
        400,
        "invalid_request",
        "body is not json",
    )])
    .await;
    let err = client(&mock).ingest().send(&fact("a")).await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidRequest);
}
