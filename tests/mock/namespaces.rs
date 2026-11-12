use bfm::{Client, Paging};
use serde_json::json;

use crate::support::{Mock, Reply};

#[tokio::test]
async fn listing_namespaces_sends_paging_and_no_namespace() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"items": ["alpha", "beta"], "nextCursor": "c2", "total": 3}),
    )])
    .await;
    let c = Client::builder(&mock.url)
        .namespace("alpha")
        .build()
        .unwrap();
    let page = c
        .namespaces()
        .list(&Paging::new().limit(2).cursor("c1"))
        .await
        .unwrap();
    assert_eq!(page.items, vec!["alpha", "beta"]);
    assert_eq!(page.next_cursor.as_deref(), Some("c2"));
    assert_eq!(page.total, Some(3));
    let seen = mock.only();
    assert_eq!(seen.path, "/v1/namespaces");
    assert_eq!(
        seen.query_pairs(),
        vec![
            ("limit".to_owned(), "2".to_owned()),
            ("cursor".to_owned(), "c1".to_owned())
        ]
    );
}
