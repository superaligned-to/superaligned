use bfm::{
    AttributesPatch, Client, ErrorKind, Link, LinkKind, MemoryQuery, Search, SearchOrder, Source,
    Write,
};
use serde_json::json;

use crate::support::{Mock, Reply, client};

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[tokio::test]
async fn write_posts_camel_case_json() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"id": "mem-1a", "duplicate": false}),
    )])
    .await;
    let c = Client::builder(&mock.url).build().unwrap();
    let written = c
        .memories()
        .write(
            &Write::new("Use PostgreSQL.", "decision")
                .subject("agent")
                .session_key("s1")
                .entity_ref("project-db")
                .attribute("engine", "postgres")
                .idempotency_key("k1"),
        )
        .await
        .unwrap();
    assert_eq!(written.id.as_deref(), Some("mem-1a"));
    assert!(!written.duplicate);
    let seen = mock.only();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/v1/memories");
    assert!(seen.query_pairs().is_empty());
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(
        seen.json(),
        json!({
            "content": "Use PostgreSQL.",
            "category": "decision",
            "subject": "agent",
            "sessionKey": "s1",
            "entityRef": "project-db",
            "structuredAttributes": {"engine": "postgres"},
            "idempotencyKey": "k1"
        })
    );
}

#[tokio::test]
async fn write_sends_sources_and_links() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"id": "mem-2a", "duplicate": false}),
    )])
    .await;
    client(&mock)
        .memories()
        .write(
            &Write::new("Use PostgreSQL 18.", "decision")
                .source(
                    Source::new()
                        .kind("slack")
                        .id("C1/p1")
                        .url("https://chat.example/C1/p1")
                        .title("db thread")
                        .author("ana")
                        .channel("#platform")
                        .observed_at("2026-11-12T10:00:00.000Z")
                        .quote("go with 18")
                        .turn_id("t1"),
                )
                .link(Link::new(LinkKind::Corrects, "mem-1a"))
                .link(Link::relation("rests_on", "mem-0a").weight(0.5)),
        )
        .await
        .unwrap();
    assert_eq!(
        mock.only().json(),
        json!({
            "content": "Use PostgreSQL 18.",
            "category": "decision",
            "sources": [{
                "kind": "slack",
                "id": "C1/p1",
                "url": "https://chat.example/C1/p1",
                "title": "db thread",
                "author": "ana",
                "channel": "#platform",
                "observedAt": "2026-11-12T10:00:00.000Z",
                "quote": "go with 18",
                "turnId": "t1"
            }],
            "links": [
                {"kind": "corrects", "targetId": "mem-1a"},
                {"kind": "relation", "targetId": "mem-0a", "label": "rests_on", "weight": 0.5}
            ]
        })
    );
}

#[tokio::test]
async fn update_patches_the_attributes_and_decodes_the_file() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "id": "mem-3",
            "frontmatter": {
                "id": "mem-3",
                "status": "superseded",
                "supersededBy": "mem-4",
                "structuredAttributes": {"owner": "platform"},
                "sources": [{"kind": "slack", "quote": "q", "sessionKey": "s1"}],
                "links": [{"kind": "relation", "targetId": "mem-0", "label": "rests_on"}],
                "attributeEdits": [{
                    "at": "2026-11-17T10:00:00.000Z",
                    "set": {"owner": "platform"},
                    "removed": ["draft"],
                    "previous": {"draft": "yes"}
                }]
            },
            "content": "c"
        }),
    )])
    .await;
    let file = client(&mock)
        .memories()
        .update(
            "mem/3 a",
            &AttributesPatch::new()
                .set("owner", "platform")
                .remove("draft"),
        )
        .await
        .unwrap();
    assert_eq!(file.frontmatter.status.as_deref(), Some("superseded"));
    assert_eq!(file.frontmatter.superseded_by.as_deref(), Some("mem-4"));
    assert_eq!(
        file.frontmatter.structured_attributes.get("owner"),
        Some(&json!("platform"))
    );
    assert_eq!(file.frontmatter.sources[0].quote.as_deref(), Some("q"));
    assert_eq!(file.frontmatter.links[0].kind, "relation");
    assert_eq!(file.frontmatter.links[0].label.as_deref(), Some("rests_on"));
    assert_eq!(file.frontmatter.attribute_edits[0].removed, vec!["draft"]);
    let seen = mock.only();
    assert_eq!(seen.method, "PATCH");
    assert_eq!(seen.path, "/v1/memories/mem%2F3%20a");
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(
        seen.json(),
        json!({"structuredAttributes": {"owner": "platform", "draft": null}})
    );
}

#[tokio::test]
async fn link_posts_the_links_and_decodes_the_file() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "frontmatter": {"id": "mem-3", "links": [{"kind": "supports", "targetId": "mem-4"}]},
            "content": "c"
        }),
    )])
    .await;
    let file = client(&mock)
        .memories()
        .link(
            "mem/3 a",
            &[
                Link::new(LinkKind::Supports, "mem-4"),
                Link::relation("rests_on", "mem-5").weight(0.5),
            ],
        )
        .await
        .unwrap();
    assert_eq!(file.frontmatter.links[0].target_id, "mem-4");
    let seen = mock.only();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/v1/memories/mem%2F3%20a/links");
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(
        seen.json(),
        json!({"links": [
            {"kind": "supports", "targetId": "mem-4"},
            {"kind": "relation", "targetId": "mem-5", "label": "rests_on", "weight": 0.5}
        ]})
    );
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused_before_sending() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"id": null, "duplicate": false}),
    )])
    .await;
    let err = client(&mock)
        .memories()
        .write(&Write::new("x".repeat(1_000_001), "fact"))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooLarge);
    assert!(!err.request_sent());
    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn list_sends_its_filters() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"items": [{"id": "mem-1", "content": "a", "importance": 0.4, "extra": true}], "total": 1, "nextCursor": null}),
    )])
    .await;
    let page = client(&mock)
        .memories()
        .list(
            &MemoryQuery::new()
                .limit(5)
                .cursor("c")
                .contains("db")
                .entity_ref("project-db"),
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].id, "mem-1");
    assert_eq!(page.items[0].importance, Some(json!(0.4)));
    assert_eq!(page.next_cursor, None);
    assert_eq!(
        mock.only().query_pairs(),
        pairs(&[
            ("limit", "5"),
            ("cursor", "c"),
            ("search", "db"),
            ("entityRef", "project-db")
        ])
    );
}

#[tokio::test]
async fn search_sends_the_text_and_filters_on_the_list_route() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"items": [{"id": "mem-2", "content": "b", "tags": ["x"], "importance": {"score": 0.8, "level": "high", "reasons": ["r"]}}], "total": 1, "limit": 10, "nextCursor": "n"}),
    )])
    .await;
    let page = client(&mock)
        .memories()
        .search(
            &Search::new("which db & why?")
                .limit(10)
                .category("decision")
                .subject("agent")
                .thread_id("t1")
                .entity_ref("project-db")
                .since("2026-11-01T00:00:00.000Z")
                .until("2026-11-12T00:00:00.000Z")
                .order(SearchOrder::Recent),
        )
        .await
        .unwrap();
    assert_eq!(
        page.items[0].importance.as_ref().map(|i| i.level.as_str()),
        Some("high")
    );
    assert_eq!(page.next_cursor.as_deref(), Some("n"));
    let seen = mock.only();
    assert_eq!(seen.path, "/v1/memories");
    assert_eq!(
        seen.query_pairs(),
        pairs(&[
            ("q", "which db & why?"),
            ("limit", "10"),
            ("category", "decision"),
            ("subject", "agent"),
            ("threadId", "t1"),
            ("entityRef", "project-db"),
            ("since", "2026-11-01T00:00:00.000Z"),
            ("until", "2026-11-12T00:00:00.000Z"),
            ("sort", "recent"),
        ])
    );
}

#[tokio::test]
async fn get_encodes_the_id_and_decodes_the_file() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"locator": "memories/x.md", "id": "mem-3", "frontmatter": {"id": "mem-3", "category": "fact", "observedAt": "2026-11-12T10:00:00.000Z"}, "content": "c"}),
    )])
    .await;
    let file = client(&mock).memories().get("mem/3 a").await.unwrap();
    assert_eq!(
        file.frontmatter.observed_at.as_deref(),
        Some("2026-11-12T10:00:00.000Z")
    );
    assert_eq!(file.content, "c");
    assert_eq!(mock.only().path, "/v1/memories/mem%2F3%20a");
}

#[tokio::test]
async fn get_decodes_stored_sources_and_links_wider_than_a_write_accepts() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({
            "frontmatter": {
                "sources": [{
                    "sessionKey": "s1",
                    "observedAt": "2026-11-17T10:00:00.000Z",
                    "quote": "q".repeat(5000),
                    "charStart": 4,
                    "charEnd": 5004,
                    "later": true
                }],
                "links": [{"kind": "derived_from", "targetId": "mem-0", "label": "l".repeat(100), "weight": 3}]
            },
            "content": "c"
        }),
    )])
    .await;
    let file = client(&mock).memories().get("mem-1").await.unwrap();
    let source = &file.frontmatter.sources[0];
    assert_eq!(source.quote.as_ref().map(String::len), Some(5000));
    assert_eq!(source.session_key.as_deref(), Some("s1"));
    assert_eq!(source.char_start, Some(4.0));
    assert_eq!(source.char_end, Some(5004.0));
    assert_eq!(file.frontmatter.links[0].kind, "derived_from");
}

#[tokio::test]
async fn a_missing_memory_is_not_found() {
    let mock = Mock::start(vec![Reply::error(404, "not_found", "no such memory")]).await;
    let err = client(&mock).memories().get("mem-nope").await.unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
}

#[tokio::test]
async fn forget_deletes_with_a_json_content_type() {
    let mock = Mock::start(vec![Reply::json(200, &json!({"forgotten": true}))]).await;
    assert!(client(&mock).memories().forget("mem-4").await.unwrap());
    let seen = mock.only();
    assert_eq!(seen.method, "DELETE");
    assert_eq!(seen.path, "/v1/memories/mem-4");
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert!(seen.body.is_empty());
}

#[tokio::test]
async fn a_forbidden_write_is_forbidden() {
    let mock = Mock::start(vec![Reply::error(403, "forbidden", "read only")]).await;
    let err = client(&mock)
        .memories()
        .write(&Write::new("a", "fact"))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Forbidden);
}
#[tokio::test]
async fn the_search_text_never_reaches_an_error_message() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let c = Client::builder(format!("http://{addr}")).build().unwrap();
    let err = c
        .memories()
        .search(&Search::new("my-private-query"))
        .await
        .unwrap_err();
    let mut text = format!("{err} {err:?}");
    let mut source = std::error::Error::source(&err);
    while let Some(s) = source {
        text.push_str(&format!("{s} {s:?}"));
        source = s.source();
    }
    assert!(!text.contains("my-private-query"), "{text}");
}
