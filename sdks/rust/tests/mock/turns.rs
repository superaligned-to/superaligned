use bfm::{Role, Turn};
use serde_json::json;

use crate::support::{Mock, Reply, client};

#[tokio::test]
async fn send_posts_the_turn_and_returns_the_extracted_count() {
    let mock = Mock::start(vec![Reply::json(200, &json!({"extracted": 2}))]).await;
    let res = client(&mock)
        .turns()
        .send(
            &Turn::new("s1", Role::User, "We chose sqlite for the cache.")
                .flush()
                .observed_at("2026-11-12T10:00:00.000Z")
                .turn_id("t1"),
        )
        .await
        .unwrap();
    assert_eq!(res.extracted, 2);
    let seen = mock.only();
    assert_eq!(seen.path, "/v1/turns");
    assert_eq!(
        seen.json(),
        json!({"sessionKey": "s1", "role": "user", "content": "We chose sqlite for the cache.", "flush": true, "observedAt": "2026-11-12T10:00:00.000Z", "turnId": "t1"})
    );
}

#[tokio::test]
async fn an_assistant_turn_has_its_role() {
    let mock = Mock::start(vec![Reply::json(200, &json!({"extracted": 0}))]).await;
    client(&mock)
        .turns()
        .send(&Turn::new("s1", Role::Assistant, "ok"))
        .await
        .unwrap();
    assert_eq!(
        mock.only().json(),
        json!({"sessionKey": "s1", "role": "assistant", "content": "ok"})
    );
}
