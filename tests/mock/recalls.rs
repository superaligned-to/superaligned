use bfm::{Client, ErrorKind, Feedback, Recall, RecallQuery, Surface, Verdict};
use serde_json::json;

use crate::support::{Mock, Reply, client};

fn result_body() -> serde_json::Value {
    json!({
        "context": "## Relevant memories\n\n- Use PostgreSQL for the project datastore.",
        "truncated": false,
        "includedMemories": [{"id": "mem-c54d", "locator": "memories/a.md"}],
        "omitted": [],
        "degraded": false,
        "seedCount": 1,
        "expandedCount": 0,
        "settings": {"budgetTokens": 4000, "limit": 0, "maxHops": 3, "beamWidth": 16, "minScore": 0.08, "hopDecay": 0.75, "mmrLambda": 0.7, "observeEvents": ["context.resolve"]},
        "memories": [{"id": "mem-c54d", "content": "Use PostgreSQL for the project datastore."}]
    })
}

#[tokio::test]
async fn run_posts_the_prompt_and_decodes_the_packed_context() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    let c = Client::builder(&mock.url)
        .namespace("team")
        .build()
        .unwrap();
    let res = c
        .recalls()
        .run(
            &Recall::new("Which datastore do we use?")
                .trace(true)
                .with_memories(true),
        )
        .await
        .unwrap();
    assert!(res.context.contains("PostgreSQL"));
    assert!(!res.truncated);
    assert!(!res.degraded);
    assert_eq!(res.included_memories[0].id, "mem-c54d");
    assert_eq!(
        res.memories.as_ref().unwrap()[0].content,
        "Use PostgreSQL for the project datastore."
    );
    assert_eq!(res.settings.budget_tokens, Some(4000));
    assert_eq!(res.settings.hop_decay, Some(0.75));
    assert!(res.trace.is_none());
    let seen = mock.only();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, "/v1/recalls");
    assert_eq!(
        seen.query_pairs(),
        vec![("namespace".to_owned(), "team".to_owned())]
    );
    assert_eq!(
        seen.json(),
        json!({"prompt": "Which datastore do we use?", "trace": true, "withMemories": true})
    );
}

#[tokio::test]
async fn every_option_reaches_the_wire_in_camel_case() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    client(&mock)
        .recalls()
        .run(
            &Recall::new("p")
                .session_key("s1")
                .as_of("2026-11-01T00:00:00.000Z")
                .limit(5)
                .budget_tokens(2000)
                .max_hops(2)
                .beam_width(8)
                .max_nodes(100)
                .min_score(0.1)
                .hop_decay(0.5)
                .mmr_lambda(0.6)
                .semantic_budget_ms(800)
                .trace(false)
                .bind(true)
                .include_derived(true)
                .include_source(true)
                .with_memories(false)
                .surface(Surface::Hook),
        )
        .await
        .unwrap();
    assert_eq!(
        mock.only().json(),
        json!({
            "prompt": "p", "sessionKey": "s1", "asOf": "2026-11-01T00:00:00.000Z", "limit": 5,
            "budgetTokens": 2000, "maxHops": 2, "beamWidth": 8, "maxNodes": 100, "minScore": 0.1,
            "hopDecay": 0.5, "mmrLambda": 0.6, "semanticBudgetMs": 800, "trace": false, "bind": true,
            "includeDerived": true, "includeSource": true, "withMemories": false, "surface": "hook"
        })
    );
}

#[tokio::test]
async fn a_trace_decodes_every_stage() {
    let mut body = result_body();
    body["trace"] = json!({
        "lexical": [{"id": "mem-1", "score": 0.9}],
        "vector": [],
        "merged": [{"id": "mem-1", "score": 0.9}],
        "walk": [{"id": "mem-2", "score": 0.5, "hops": 1}],
        "dropped": [{"id": "mem-3", "why": "floor"}],
        "ranked": [{"id": "mem-1", "score": 0.9}],
        "selected": [{"id": "mem-1", "score": 0.9}]
    });
    let mock = Mock::start(vec![Reply::json(200, &body)]).await;
    let res = client(&mock)
        .recalls()
        .run(&Recall::new("p").trace(true))
        .await
        .unwrap();
    let trace = res.trace.unwrap();
    assert_eq!(trace.walk[0].hops, Some(1));
    assert_eq!(trace.selected[0].id, "mem-1");
    assert_eq!(trace.dropped.len(), 1);
}

#[tokio::test]
async fn an_empty_recall_is_a_normal_result() {
    let mut body = result_body();
    body["context"] = json!("");
    body["includedMemories"] = json!([]);
    body.as_object_mut().unwrap().remove("memories");
    let mock = Mock::start(vec![Reply::json(200, &body)]).await;
    let res = client(&mock)
        .recalls()
        .run(&Recall::new("p"))
        .await
        .unwrap();
    assert!(res.context.is_empty());
    assert!(res.included_memories.is_empty());
    assert!(res.memories.is_none());
}

#[tokio::test]
async fn a_prompt_over_the_limit_is_refused_before_sending() {
    let mock = Mock::start(vec![Reply::json(200, &result_body())]).await;
    let err = client(&mock)
        .recalls()
        .run(&Recall::new("x".repeat(1_000_001)))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TooLarge);
    assert!(!err.request_sent());
    assert!(mock.seen().is_empty());
}

#[tokio::test]
async fn a_refused_recall_keeps_the_prompt_out_of_the_message() {
    let mock = Mock::start(vec![Reply::error(
        400,
        "invalid_request",
        "bad prompt: my-private-prompt",
    )])
    .await;
    let err = client(&mock)
        .recalls()
        .run(&Recall::new("my-private-prompt"))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidRequest);
    assert!(!err.to_string().contains("my-private-prompt"));
    assert!(!format!("{err:?}").contains("my-private-prompt"));
}

#[tokio::test]
async fn a_unavailable_recall_is_unavailable() {
    let mock = Mock::start(vec![Reply::error(503, "unavailable", "warming up")]).await;
    let err = client(&mock)
        .recalls()
        .run(&Recall::new("p"))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Unavailable);
}

#[tokio::test]
async fn list_sends_its_filters_and_decodes_the_log() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"namespace": "team", "items": [{"at": "2026-11-12T10:00:00.000Z", "seq": 7, "prompt": "p", "selectedIds": ["mem-1"], "packedTokens": 120, "truncated": false, "latencyMs": 42}], "nextCursor": "n", "limit": 20, "clamped": false}),
    )])
    .await;
    let page = client(&mock)
        .recalls()
        .list(
            &RecallQuery::new()
                .limit(20)
                .cursor("c")
                .since("2026-11-01T00:00:00.000Z")
                .until("2026-11-12T00:00:00.000Z")
                .summary(),
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].selected_ids, vec!["mem-1"]);
    assert_eq!(page.items[0].latency_ms, Some(42));
    assert_eq!(page.next_cursor.as_deref(), Some("n"));
    let pairs = mock.only().query_pairs();
    assert_eq!(
        pairs,
        vec![
            ("limit".to_owned(), "20".to_owned()),
            ("cursor".to_owned(), "c".to_owned()),
            ("since".to_owned(), "2026-11-01T00:00:00.000Z".to_owned()),
            ("until".to_owned(), "2026-11-12T00:00:00.000Z".to_owned()),
            ("view".to_owned(), "summary".to_owned()),
        ]
    );
}

#[tokio::test]
async fn feedback_posts_the_verdict() {
    let mock = Mock::start(vec![Reply::json(
        200,
        &json!({"accepted": ["mem-1"], "dropped": []}),
    )])
    .await;
    let res = client(&mock)
        .recalls()
        .feedback(&Feedback::new(["mem-1", "mem-2"], Verdict::Irrelevant).session_key("s1"))
        .await
        .unwrap();
    assert_eq!(res.accepted, vec!["mem-1"]);
    let seen = mock.only();
    assert_eq!(seen.path, "/v1/recalls/feedback");
    assert_eq!(
        seen.json(),
        json!({"memoryIds": ["mem-1", "mem-2"], "verdict": "irrelevant", "sessionKey": "s1"})
    );
}
